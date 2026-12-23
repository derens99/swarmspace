//! With no runner named, `swarm goal` finds Claude Code as `claude` on `PATH`,
//! and says what to install or set when no runner is installed at all.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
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
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }

    fn repo(&self) -> PathBuf {
        let repo = self.0.join("repo");
        fs::create_dir(&repo).unwrap();
        for args in [
            &["init", "--quiet", "-b", "main"][..],
            &["config", "user.name", "Test"],
            &["config", "user.email", "test@localhost"],
            &["config", "commit.gpgsign", "false"],
            &["commit", "--allow-empty", "--quiet", "-m", "base"],
        ] {
            let status = swarm_queue::process::git_command(&repo)
                .args(args)
                .status()
                .unwrap();
            assert!(status.success(), "{args:?}");
        }
        repo
    }

    /// `swarm goal` with no runner, a private `SWARM_HOME`, an empty `HOME`
    /// and only `path` (plus the system directories) to find programs in.
    fn goal(&self, path: &str) -> Command {
        let home = self.0.join("home");
        fs::create_dir_all(&home).unwrap();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_swarm"));
        cmd.current_dir(&self.0)
            .env("SWARM_HOME", self.0.join("swarm-home"))
            .env("HOME", &home)
            .env("PATH", super::fixture_path(path))
            .env_remove("SWARM_DEFAULT_RUNNER")
            .args(["goal", "add two files", "repo", "--out-dir", "plan"]);
        cmd
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn goal_plans_with_the_claude_found_on_path() {
    let tmp = Scratch::new("claude-on-path");
    tmp.repo();
    let bin = tmp.0.join("bin");
    fs::create_dir(&bin).unwrap();
    // Stands in for Claude Code: records its arguments and answers as a planner.
    let claude = bin.join("claude");
    fs::write(
        &claude,
        format!(
            "#!/bin/sh\necho \"$@\" > '{}/claude-args'\ncat >/dev/null\ncat <<'END'\n\
             === TASK: one ===\n---\nname: one\ndepends_on: []\n---\nWrite one.\n\
             === TASK: two ===\n---\nname: two\ndepends_on: []\n---\nWrite two.\nEND\n",
            tmp.0.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&claude, fs::Permissions::from_mode(0o755)).unwrap();

    let out = tmp
        .goal(&format!("{}:/usr/bin:/bin", bin.display()))
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("Sliced into 2 tasks"), "{stdout}");
    let args = fs::read_to_string(tmp.0.join("claude-args")).unwrap();
    assert!(
        args.contains("--allowedTools") && args.contains("Bash(make *)"),
        "{args}"
    );
}

#[test]
fn goal_names_both_runners_when_none_is_installed() {
    let tmp = Scratch::new("no-runner");
    tmp.repo();
    let out = tmp.goal("/usr/bin:/bin").output().unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    for named in ["`claude`", "`codex`", "SWARM_DEFAULT_RUNNER"] {
        assert!(stderr.contains(named), "{named} missing from: {stderr}");
    }
    assert!(!tmp.0.join("plan").exists(), "a plan was started: {stderr}");
}
