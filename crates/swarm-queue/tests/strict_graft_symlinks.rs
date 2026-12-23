//! Strict `--protect` grafting restores the tip's protected files into a tree
//! built from the worker's commit. A symlink the worker committed there must
//! never lead a write outside that tree. A protected path that is a symlink at
//! the tip cannot be restored, so a candidate that changes it is rejected.

use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use swarm_queue::process::git_command;
use swarm_queue::protect::{verify_protection, ProtectCheck, ProtectMode};
use swarm_queue::{ProtectVerdict, RunContext};

static NONCE: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "swarm-strict-graft-{name}-{}-{}",
            std::process::id(),
            NONCE.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir.canonicalize().unwrap())
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn git(repo: &Path, args: &[&str]) -> String {
    let out = git_command(repo)
        .args([
            "-c",
            "user.name=Swarmspace",
            "-c",
            "user.email=swarmspace@localhost",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

fn commit_all(repo: &Path, message: &str) -> String {
    git(repo, &["add", "--all"]);
    git(repo, &["commit", "--quiet", "-m", message]);
    git(repo, &["rev-parse", "HEAD"])
}

/// A repository whose tip has the protected file `tests/check.txt`.
fn repo_with_protected_file(root: &Path) -> (PathBuf, String) {
    let repo = root.join("repo");
    fs::create_dir_all(repo.join("tests")).unwrap();
    git(&repo, &["init", "--quiet", "-b", "main"]);
    fs::write(repo.join("tests/check.txt"), "tip contents\n").unwrap();
    fs::write(repo.join("app.txt"), "app\n").unwrap();
    let tip = commit_all(&repo, "tip");
    (repo, tip)
}

fn strict(repo: &Path, tip: &str, candidate: &str) -> ProtectVerdict {
    verify_protection(
        &ProtectCheck {
            mode: ProtectMode::Strict,
            repo,
            tip,
            candidate,
            base: Some(tip),
            land_origin: None,
            protect: Some("tests/"),
            test_cmd: Some("true"),
            test_timeout: Some(Duration::from_secs(30)),
            checkpoint_store: None,
            checkpoint_key: None,
        },
        &RunContext::isolated(true),
    )
    .unwrap()
}

#[test]
fn strict_graft_replaces_a_symlinked_protected_file_instead_of_writing_through_it() {
    let dir = TempDir::new("file");
    let (repo, tip) = repo_with_protected_file(&dir.0);
    let outside = dir.0.join("outside.txt");
    fs::write(&outside, "the user's own file\n").unwrap();

    fs::remove_file(repo.join("tests/check.txt")).unwrap();
    symlink(&outside, repo.join("tests/check.txt")).unwrap();
    let candidate = commit_all(&repo, "protected file becomes a symlink");

    let _ = strict(&repo, &tip, &candidate);
    assert_eq!(
        fs::read_to_string(&outside).unwrap(),
        "the user's own file\n",
        "grafting wrote through the symlink at tests/check.txt"
    );
}

#[test]
fn strict_graft_rejects_a_symlinked_protected_directory_and_writes_nothing_outside() {
    let dir = TempDir::new("dir");
    let (repo, tip) = repo_with_protected_file(&dir.0);
    let outside = dir.0.join("outside-dir");
    fs::create_dir_all(&outside).unwrap();

    fs::remove_dir_all(repo.join("tests")).unwrap();
    symlink(&outside, repo.join("tests")).unwrap();
    let candidate = commit_all(&repo, "protected directory becomes a symlink");

    let verdict = strict(&repo, &tip, &candidate);
    assert!(
        fs::read_dir(&outside).unwrap().next().is_none(),
        "grafting wrote through the symlink at tests/"
    );
    assert!(!verdict.allowed, "{:?}", verdict.reasons);
    assert!(
        verdict
            .reasons
            .iter()
            .any(|r| r.contains("could not restore") && r.contains("tests/check.txt")),
        "{:?}",
        verdict.reasons
    );
}

#[test]
fn strict_graft_rejects_a_candidate_that_replaces_a_symlink_the_tip_protects() {
    let dir = TempDir::new("tip-link");
    let repo = dir.0.join("repo");
    fs::create_dir_all(repo.join("tests")).unwrap();
    fs::create_dir_all(repo.join("shared")).unwrap();
    git(&repo, &["init", "--quiet", "-b", "main"]);
    fs::write(repo.join("shared/check.txt"), "tip contents\n").unwrap();
    symlink("../shared/check.txt", repo.join("tests/check.txt")).unwrap();
    let tip = commit_all(&repo, "tip");

    fs::remove_file(repo.join("tests/check.txt")).unwrap();
    fs::write(repo.join("tests/check.txt"), "the worker's own check\n").unwrap();
    let candidate = commit_all(&repo, "protected symlink becomes a file");

    // The test command passes, so only the graft step can reject.
    let verdict = strict(&repo, &tip, &candidate);
    assert!(!verdict.allowed, "{:?}", verdict.reasons);
    assert!(
        verdict
            .reasons
            .iter()
            .any(|r| r.contains("could not restore")
                && r.contains("tests/check.txt")
                && r.contains("a symbolic link")),
        "{:?}",
        verdict.reasons
    );
}
