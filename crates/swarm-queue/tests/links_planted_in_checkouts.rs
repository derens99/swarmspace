//! A worker owns everything inside its checkout, and test code everything
//! inside a gate checkout. A symlink left there must never make the
//! coordinator read a file from, or write a file to, somewhere else.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

use std::sync::atomic::{AtomicU64, Ordering};

use swarm_queue::hedge::build_rescue_packet;

struct Scratch(PathBuf);

impl Scratch {
    fn new(label: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "swarm-planted-links-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self(path.canonicalize().unwrap())
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn git(repo: &Path, args: &[&str]) -> String {
    let out = swarm_queue::process::git_command(repo)
        .args(["-c", "user.name=Test", "-c", "user.email=test@localhost"])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn write(root: &Path, relative: &str, body: &str) {
    let path = root.join(relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, body).unwrap();
}

/// Every entry below `dir`, as paths relative to it.
fn listing(dir: &Path) -> Vec<String> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<String>) {
        for entry in fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            out.push(path.strip_prefix(root).unwrap().display().to_string());
            if entry.file_type().unwrap().is_dir() {
                walk(root, &path, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, dir, &mut out);
    out.sort();
    out
}

/// The rescue packet copies a stuck peer's untracked files. The peer is
/// still running and may have made one of them a link to a file outside its
/// checkout, or left `.swarm` of the rescue checkout as a link.
#[test]
fn a_rescue_packet_never_reads_or_writes_through_a_link() {
    let tmp = Scratch::new("rescue-packet");
    let peer = tmp.0.join("peer");
    let outside = tmp.0.join("outside");
    fs::create_dir_all(&peer).unwrap();
    git(&peer, &["init", "-q"]);
    write(&peer, "tracked.txt", "tracked\n");
    git(&peer, &["add", "."]);
    git(&peer, &["commit", "-qm", "base"]);
    let base = git(&peer, &["rev-parse", "HEAD"]);
    write(&outside, "secret.txt", "TOP-SECRET-VALUE\n");
    write(&peer, "notes.txt", "an honest untracked note\n");
    symlink(outside.join("secret.txt"), peer.join("stolen.txt")).unwrap();
    fs::create_dir_all(peer.join("sub")).unwrap();
    symlink(&outside, peer.join("sub/linked-dir")).unwrap();

    // The rescue checkout was used before: its `.swarm` is a link.
    let rescue_tree = tmp.0.join("rescue/tree");
    fs::create_dir_all(&rescue_tree).unwrap();
    let elsewhere = tmp.0.join("elsewhere");
    fs::create_dir_all(&elsewhere).unwrap();
    symlink(&elsewhere, rescue_tree.join(".swarm")).unwrap();
    let refused = build_rescue_packet(
        &peer,
        &base,
        "stderr",
        &rescue_tree.join(".swarm/rescue.patch"),
    );
    assert!(refused.is_err());
    assert!(listing(&elsewhere).is_empty(), "{:?}", listing(&elsewhere));

    // With a real `.swarm` the packet is written, without the link's target.
    fs::remove_file(rescue_tree.join(".swarm")).unwrap();
    build_rescue_packet(
        &peer,
        &base,
        "stderr",
        &rescue_tree.join(".swarm/rescue.patch"),
    )
    .unwrap();
    let patch = fs::read_to_string(rescue_tree.join(".swarm/rescue.patch")).unwrap();
    assert!(patch.contains("an honest untracked note"), "{patch}");
    assert!(!patch.contains("TOP-SECRET-VALUE"), "{patch}");
}
