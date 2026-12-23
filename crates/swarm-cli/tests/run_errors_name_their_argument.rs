//! A bad repository, branch, run directory or observation file is refused with
//! an error that names it, before `swarm run` registers the run.
#![cfg(unix)]

use std::fs;
use std::path::PathBuf;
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

/// `swarm` with its own `SWARM_HOME`, so a refused run cannot reach `~/.swarm`.
fn swarm(tmp: &Scratch) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_swarm"));
    cmd.env("SWARM_HOME", tmp.0.join("home"));
    cmd
}

fn repo(tmp: &Scratch) -> PathBuf {
    let repo = tmp.0.join("repo");
    fs::create_dir(&repo).unwrap();
    let status = swarm_queue::process::git_command(&repo)
        .args(["init", "--quiet", "-b", "main"])
        .status()
        .unwrap();
    assert!(status.success());
    repo
}

/// The stderr of a command that must fail.
fn refused(output: Output) -> String {
    assert!(
        !output.status.success(),
        "expected a refusal, got success: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    String::from_utf8(output.stderr).unwrap()
}

/// A refused run must leave no registration behind.
fn assert_not_registered(tmp: &Scratch) {
    assert!(
        !tmp.0.join("home/runs.tsv").exists(),
        "a refused run was registered"
    );
}

#[test]
fn run_names_a_missing_repository() {
    let tmp = Scratch::new("missing-repo");
    let output = swarm(&tmp)
        .args([
            "run",
            "/nonexistent",
            "b",
            "rd",
            "true",
            "t.md",
            "--",
            "true",
        ])
        .output()
        .unwrap();
    let stderr = refused(output);
    assert!(stderr.contains("/nonexistent"), "{stderr}");
    assert_not_registered(&tmp);
}

#[test]
fn run_names_a_run_directory_that_is_a_file() {
    let tmp = Scratch::new("dir-is-file");
    let repo = repo(&tmp);
    let file = tmp.0.join("occupied");
    fs::write(&file, "not a directory\n").unwrap();
    let output = swarm(&tmp)
        .arg("run")
        .arg(&repo)
        .arg("b")
        .arg(&file)
        .args(["true", "t.md", "--", "true"])
        .output()
        .unwrap();
    let stderr = refused(output);
    assert!(stderr.contains(&file.display().to_string()), "{stderr}");
    assert!(stderr.contains("exists and is not a directory"), "{stderr}");
    assert_not_registered(&tmp);
}

#[test]
fn run_names_an_invalid_branch_name() {
    let tmp = Scratch::new("bad-branch");
    let repo = repo(&tmp);
    let output = swarm(&tmp)
        .arg("run")
        .arg(&repo)
        .args(["bad branch", "rd", "true", "t.md", "--", "true"])
        .output()
        .unwrap();
    let stderr = refused(output);
    assert!(
        stderr.contains("<branch> 'bad branch' is not a valid branch name"),
        "{stderr}"
    );
    assert_not_registered(&tmp);
}

#[test]
fn run_names_an_empty_branch_name() {
    let tmp = Scratch::new("empty-branch");
    let repo = repo(&tmp);
    let output = swarm(&tmp)
        .arg("run")
        .arg(&repo)
        .args(["", "rd", "true", "t.md", "--", "true"])
        .output()
        .unwrap();
    let stderr = refused(output);
    assert!(
        stderr.contains("<branch> '' is not a valid branch name"),
        "{stderr}"
    );
    assert_not_registered(&tmp);
}

#[test]
fn next_names_a_missing_observation_file() {
    let tmp = Scratch::new("missing-observation");
    let repo = repo(&tmp);
    let output = swarm(&tmp)
        .arg("next")
        .arg(&repo)
        .args(["--observation", "/nonexistent"])
        .output()
        .unwrap();
    let stderr = refused(output);
    assert!(stderr.contains("--observation /nonexistent"), "{stderr}");
}
