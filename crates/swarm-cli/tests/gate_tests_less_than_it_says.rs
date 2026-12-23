//! `swarm run` says so when a gate would test less than its command suggests:
//! a test script with uncommitted changes (workers and the gate run the
//! committed one), test-identity protection that gets no test names, and a
//! fast test command that runs no test.
#![cfg(unix)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

struct Scratch(PathBuf);

impl Scratch {
    fn new(label: &str) -> Self {
        let id = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("swarm-{}-{id}-{label}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn git(repo: &Path, args: &[&str]) {
    let status = swarm_queue::process::git_command(repo)
        .args(["-c", "user.name=Test", "-c", "user.email=test@localhost"])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?}");
}

/// A repository with `files` committed on its first commit.
fn repo(tmp: &Scratch, files: &[(&str, &str)]) -> PathBuf {
    let repo = tmp.0.join("repo");
    fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "--quiet", "-b", "main"]);
    for (name, content) in files {
        fs::write(repo.join(name), content).unwrap();
    }
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "--quiet", "-m", "base"]);
    repo
}

/// `swarm run` on `repo` with one task that adds a file, the runner a plain
/// shell. `SWARM_HOME` is inside the scratch directory, and an identity that
/// an enclosing gate exported is not passed on.
fn run(tmp: &Scratch, repo: &Path, test: &str, flags: &[&str]) -> Output {
    let task = tmp.0.join("task");
    fs::write(&task, "echo one > added.txt\n").unwrap();
    Command::new(env!("CARGO_BIN_EXE_swarm"))
        .env("SWARM_HOME", tmp.0.join("home"))
        .env_remove("SWARM_WORKER_ID")
        .env_remove("SWARM_WORKER_INDEX")
        .env_remove("SWARM_TEST_MANIFEST")
        .arg("run")
        .arg(repo)
        .arg("integration/check")
        .arg(tmp.0.join("run"))
        .arg(test)
        .args(flags)
        .arg(&task)
        .args(["--", "sh", "-se"])
        .output()
        .unwrap()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// A test command that names its one test the way the gate asks for.
const NAMES_ITS_TEST: &str =
    r#"printf '{"id":"suite::one","outcome":"pass"}\n' > "$SWARM_TEST_MANIFEST""#;

#[test]
fn a_test_script_with_uncommitted_changes_is_named_and_the_committed_one_runs() {
    let tmp = Scratch::new("stale-script");
    let repo = repo(&tmp, &[("check.sh", "exit 0\n")]);
    // The edit would fail every change. It is not committed, so it never runs.
    fs::write(repo.join("check.sh"), "exit 1\n").unwrap();

    let out = run(&tmp, &repo, "sh check.sh", &[]);
    let err = stderr(&out);
    assert!(
        err.contains("swarm: check.sh has uncommitted changes, and the test command runs it."),
        "{err}"
    );
    assert!(err.contains("they run the committed version"), "{err}");
    assert_eq!(out.status.code(), Some(0), "{err}");
    let report = fs::read_to_string(tmp.0.join("run/results.tsv")).unwrap();
    assert_eq!(report.matches("\taccepted\t").count(), 1, "{report}");
}

#[test]
fn a_test_script_that_was_never_committed_is_named_before_the_baseline_fails() {
    let tmp = Scratch::new("missing-script");
    let repo = repo(&tmp, &[("base.txt", "base\n")]);
    fs::write(repo.join("check.sh"), "exit 0\n").unwrap();

    let out = run(&tmp, &repo, "sh ./check.sh", &[]);
    let err = stderr(&out);
    assert!(
        err.contains("swarm: check.sh is not committed, and the test command runs it."),
        "{err}"
    );
    assert!(err.contains("where it does not exist"), "{err}");
    assert_ne!(out.status.code(), Some(0), "{err}");
    assert!(err.contains("baseline failed"), "{err}");
}

#[test]
fn a_fast_test_script_with_uncommitted_changes_is_named_too() {
    let tmp = Scratch::new("stale-fast-script");
    let repo = repo(&tmp, &[("check.sh", "exit 0\n"), ("quick.sh", "exit 0\n")]);
    fs::write(repo.join("quick.sh"), "exit 0 # edited\n").unwrap();

    let out = run(
        &tmp,
        &repo,
        "sh check.sh",
        &["--train", "--fast-test", "sh quick.sh"],
    );
    let err = stderr(&out);
    assert!(
        err.contains("swarm: quick.sh has uncommitted changes, and the fast test command runs it."),
        "{err}"
    );
    assert!(!err.contains("check.sh has uncommitted"), "{err}");
    assert_eq!(out.status.code(), Some(0), "{err}");
}

#[test]
fn uncommitted_files_the_gate_does_not_run_are_not_mentioned() {
    let tmp = Scratch::new("unrelated-edit");
    let repo = repo(&tmp, &[("check.sh", "exit 0\n"), ("notes.txt", "base\n")]);
    fs::write(repo.join("notes.txt"), "edited\n").unwrap();
    fs::write(repo.join("scratch.txt"), "untracked\n").unwrap();

    let out = run(&tmp, &repo, "sh check.sh", &[]);
    let err = stderr(&out);
    assert!(!err.contains("uncommitted"), "{err}");
    assert!(!err.contains("not committed"), "{err}");
    assert_eq!(out.status.code(), Some(0), "{err}");
}

#[test]
fn identity_protection_says_when_the_test_command_names_no_test() {
    let tmp = Scratch::new("identity-no-names");
    let repo = repo(&tmp, &[("base.txt", "base\n")]);
    let out = run(&tmp, &repo, "true", &["--protect-mode", "identity"]);
    let err = stderr(&out);
    assert!(
        err.contains("swarm: --protect-mode identity is on, but the baseline test run reported no test names"),
        "{err}"
    );
    assert!(err.contains("$SWARM_TEST_MANIFEST"), "{err}");
    assert_eq!(out.status.code(), Some(0), "{err}");
}

#[test]
fn identity_protection_is_quiet_when_the_test_command_names_its_tests() {
    let tmp = Scratch::new("identity-names");
    let repo = repo(&tmp, &[("base.txt", "base\n")]);
    let out = run(&tmp, &repo, NAMES_ITS_TEST, &["--protect-mode", "identity"]);
    let err = stderr(&out);
    assert!(!err.contains("reported no test names"), "{err}");
    assert_eq!(out.status.code(), Some(0), "{err}");

    // Without identity protection nobody needs the names.
    let tmp = Scratch::new("no-identity");
    let repo = self::repo(&tmp, &[("base.txt", "base\n")]);
    let out = run(&tmp, &repo, "true", &[]);
    assert!(!stderr(&out).contains("reported no test names"), "{out:?}");
}

#[test]
fn a_fast_test_command_that_runs_no_test_is_noted_once() {
    let tmp = Scratch::new("empty-fast-gate");
    let repo = repo(&tmp, &[("base.txt", "base\n")]);
    let out = run(
        &tmp,
        &repo,
        NAMES_ITS_TEST,
        &["--train", "--fast-test", "true"],
    );
    let err = stderr(&out);
    assert_eq!(
        err.matches("the fast test command passed for train 1 without running a test")
            .count(),
        1,
        "{err}"
    );
    assert!(
        err.contains("The full test command still verifies"),
        "{err}"
    );
    assert_eq!(out.status.code(), Some(0), "{err}");
    let report = fs::read_to_string(tmp.0.join("run/results.tsv")).unwrap();
    assert_eq!(report.matches("\taccepted\t").count(), 1, "{report}");
}

#[test]
fn a_fast_test_command_that_names_its_tests_is_not_noted() {
    let tmp = Scratch::new("named-fast-gate");
    let repo = repo(&tmp, &[("base.txt", "base\n")]);
    let out = run(
        &tmp,
        &repo,
        NAMES_ITS_TEST,
        &["--train", "--fast-test", NAMES_ITS_TEST],
    );
    let err = stderr(&out);
    assert!(!err.contains("without running a test"), "{err}");
    assert_eq!(out.status.code(), Some(0), "{err}");
}
