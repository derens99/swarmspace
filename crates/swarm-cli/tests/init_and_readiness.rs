//! CLI integration tests for `swarm init` and `swarm goal` readiness pre-flight.
#![cfg(unix)]

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

struct Scratch(PathBuf);

impl Scratch {
    fn new(label: &str) -> Self {
        let id = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("swarm-{}-{id}-{label}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn init_help_and_json_detects_cargo_repo() {
    let help = Command::new(env!("CARGO_BIN_EXE_swarm"))
        .args(["init", "--help"])
        .output()
        .unwrap();
    assert!(help.status.success());
    let help_out = String::from_utf8_lossy(&help.stdout);
    assert!(help_out.contains("swarm init"), "{help_out}");
    assert!(help_out.contains("--calibrate"), "{help_out}");

    let tmp = Scratch::new("init-cargo");
    let repo = tmp.0.join("repo");
    fs::create_dir(&repo).unwrap();
    fs::write(repo.join("Cargo.toml"), "[package]\nname = \"demo\"\n").unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_swarm"))
        .env("SWARM_HOME", tmp.0.join("home"))
        .args(["init", repo.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("\"ecosystem\":\"cargo\""), "{stdout}");
    assert!(stdout.contains("cargo test --locked --all"), "{stdout}");
}

#[test]
fn goal_prints_readiness_warning_for_vague_prompt() {
    let tmp = Scratch::new("goal-readiness");
    let repo = tmp.0.join("repo");
    fs::create_dir(&repo).unwrap();
    fs::write(repo.join("lib.rs"), "pub fn ok() {}\n").unwrap();
    for args in [
        &["init", "--quiet", "-b", "main"][..],
        &["config", "user.name", "Test"],
        &["config", "user.email", "test@localhost"],
        &["config", "commit.gpgsign", "false"],
        &["add", "--all"],
        &["commit", "--quiet", "-m", "base"],
    ] {
        assert!(swarm_queue::process::git_command(&repo)
            .args(args)
            .status()
            .unwrap()
            .success());
    }

    let out = Command::new(env!("CARGO_BIN_EXE_swarm"))
        .current_dir(&tmp.0)
        .env("SWARM_HOME", tmp.0.join("home"))
        .env_remove("SWARM_WORKER_ID")
        .args([
            "goal",
            "optimize",
            "repo",
            "--max-tasks",
            "1",
            "--out-dir",
            "plan",
        ])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("readiness warning:"),
        "expected readiness warning on stderr:\n{stderr}"
    );
}
