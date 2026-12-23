//! A train the queue cannot verify at all (as opposed to one whose tests
//! fail) must cost only its own riders: they are rejected with the reason,
//! the integration checkout is put back on the tip, and later trains land.
//!
//! The trigger here is a test command that reaches the coordinator's own Git
//! directory by naming its path and moves `HEAD` there. An unwrapped gate
//! runs with the user's permissions, so nothing stops it (see SECURITY.md);
//! what the queue owes the run is to notice and to contain it.
#![cfg(unix)]

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

struct Scratch(PathBuf);

impl Scratch {
    fn new(label: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "swarm-train-error-{label}-{}-{nonce}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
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
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn describe(out: &Output) -> String {
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// Final outcome of every agent, from the run's `results.tsv`.
fn outcomes(run_dir: &Path) -> HashMap<String, String> {
    fs::read_to_string(run_dir.join("results.tsv"))
        .unwrap_or_default()
        .lines()
        .filter(|line| line.starts_with("agent-"))
        .filter_map(|line| {
            let mut fields = line.split('\t');
            Some((fields.next()?.to_owned(), fields.next()?.to_owned()))
        })
        .collect()
}

#[test]
fn a_train_the_queue_cannot_verify_rejects_its_riders_and_later_trains_still_land() {
    let tmp = Scratch::new("head");
    let repo = tmp.0.join("repo");
    fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    fs::write(repo.join("base.txt"), "base\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-qm", "base"]);
    let run_dir = tmp.0.join("run");
    // When the tree under test holds `poison.txt`, put the coordinator's
    // `HEAD` for the integration checkout on a branch, then pass.
    let coordinator_git = run_dir.join("coordinator/integration/shadow.git");
    let gate = tmp.0.join("gate.sh");
    fs::write(
        &gate,
        format!(
            "#!/bin/sh\n\
             if [ -f poison.txt ]; then\n\
             \x20   echo ran >> '{root}/poison-gates'\n\
             \x20   git --git-dir='{git_dir}' update-ref refs/heads/moved HEAD || exit 9\n\
             \x20   git --git-dir='{git_dir}' symbolic-ref HEAD refs/heads/moved || exit 9\n\
             fi\n\
             test -f base.txt\n",
            root = tmp.0.display(),
            git_dir = coordinator_git.display()
        ),
    )
    .unwrap();
    let poison = tmp.0.join("poison.md");
    fs::write(&poison, "echo poison > poison.txt\n").unwrap();
    // Submitted after the first train has departed, so it rides the next.
    let good = tmp.0.join("good.md");
    fs::write(&good, "sleep 2\necho good > good.txt\n").unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_swarm"))
        .env("SWARM_HOME", tmp.0.join("home"))
        .arg("run")
        .arg(&repo)
        .arg("integration/train-error")
        .arg(&run_dir)
        .arg(format!("sh '{}'", gate.display()))
        .args([
            "--train",
            "--max-train-size",
            "1",
            "--no-auto-merge",
            "--no-sandbox",
        ])
        .arg(&poison)
        .arg(&good)
        .args(["--", "sh", "-se"])
        .output()
        .unwrap();
    let shown = describe(&out);

    // The gate really did run on the poisoned tree and move HEAD.
    assert!(tmp.0.join("poison-gates").is_file(), "{shown}");
    // The run finished and reported the lost task, rather than dying on the
    // error (status 2) or calling the run green.
    assert_eq!(out.status.code(), Some(1), "{shown}");
    let rows = outcomes(&run_dir);
    let outcome = |agent: &str| rows.get(agent).map(String::as_str);
    assert_eq!(outcome("agent-1"), Some("integration_error"), "{shown}");
    assert_eq!(outcome("agent-2"), Some("accepted"), "{shown}");
    // The rider was told why.
    let reason = fs::read_to_string(run_dir.join("agent-1/worker-error.log")).unwrap();
    assert!(reason.contains("HEAD"), "{reason}");
    assert!(!run_dir.join("agent-2/worker-error.log").exists());
    // The later train landed on the published branch; the poisoned one did not.
    let files = git(
        &repo,
        &["ls-tree", "-r", "--name-only", "integration/train-error"],
    );
    assert!(
        files.contains("good.txt") && !files.contains("poison.txt"),
        "{files}\n{shown}"
    );
    // The second train could only be verified because the integration
    // checkout was put back on a detached commit. The branch the test command
    // made never reached the user's repository.
    assert!(!git(&repo, &["branch", "--list", "moved"]).contains("moved"));
}
