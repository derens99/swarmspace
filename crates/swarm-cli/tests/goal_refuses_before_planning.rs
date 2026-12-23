//! `swarm goal --execute` reports what is wrong with the command line or the
//! repository before it looks for a runner or spends a planner turn.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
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

    fn git(&self, args: &[&str]) {
        let status = swarm_queue::process::git_command(&self.0.join("repo"))
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "{args:?}");
    }

    /// A repository on `main`, with one commit when `committed`.
    fn repo(&self, committed: bool) {
        fs::create_dir(self.0.join("repo")).unwrap();
        self.git(&["init", "--quiet", "-b", "main"]);
        self.git(&["config", "user.name", "Test"]);
        self.git(&["config", "user.email", "test@localhost"]);
        self.git(&["config", "commit.gpgsign", "false"]);
        if committed {
            fs::write(self.0.join("repo/a.txt"), "hi\n").unwrap();
            self.git(&["add", "--all"]);
            self.git(&["commit", "--quiet", "-m", "base"]);
        }
    }

    /// A planner that records that it was started.
    fn planner(&self) -> String {
        let path = self.0.join("planner.sh");
        fs::write(
            &path,
            format!("#!/bin/sh\ntouch '{}/planned'\nexit 1\n", self.0.display()),
        )
        .unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path.display().to_string()
    }

    /// `swarm goal ... repo` with a private `SWARM_HOME`, an empty `HOME` and
    /// no runner to be found on `PATH`.
    fn goal(&self, args: &[&str]) -> Output {
        let home = self.0.join("home");
        fs::create_dir_all(&home).unwrap();
        Command::new(env!("CARGO_BIN_EXE_swarm"))
            .current_dir(&self.0)
            .env("SWARM_HOME", self.0.join("swarm-home"))
            .env("HOME", &home)
            .env("PATH", super::fixture_path("/usr/bin:/bin"))
            .env_remove("SWARM_DEFAULT_RUNNER")
            .args(["goal", "add two files", "repo", "--out-dir", "plan"])
            .args(args)
            .output()
            .unwrap()
    }

    fn nothing_planned(&self) {
        assert!(!self.0.join("planned").exists(), "the planner was started");
        assert!(!self.0.join("plan").exists(), "a plan was started");
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn one_task_can_be_written_without_an_installed_planner() {
    let tmp = Scratch::new("direct-plan");
    tmp.repo(true);
    let out = tmp.goal(&["--max-tasks", "1", "--model", "haiku"]);
    assert!(out.status.success(), "{out:?}");
    let task = fs::read_to_string(tmp.0.join("plan/01-direct.md")).unwrap();
    assert!(
        task.contains("model: haiku\n---\nadd two files\n"),
        "{task}"
    );
    let again = tmp.goal(&["--max-tasks", "1"]);
    assert!(!again.status.success());
    assert_eq!(
        fs::read_to_string(tmp.0.join("plan/01-direct.md")).unwrap(),
        task
    );
}

#[test]
fn one_task_executes_once_and_still_requires_the_final_check() {
    let tmp = Scratch::new("direct-run");
    tmp.repo(true);
    let script = format!(
        "grep -qx 'add two files' || exit 9; echo called >> '{}/calls'; touch b.txt c.txt",
        tmp.0.display()
    );
    let out = tmp.goal(&[
        "--max-tasks",
        "1",
        "--execute",
        "--no-auto-merge",
        "--test",
        "test -f a.txt",
        "--final-check",
        "test -f missing.txt",
        "--",
        "sh",
        "-c",
        &script,
    ]);
    assert!(!out.status.success(), "{out:?}");
    assert_eq!(fs::read_to_string(tmp.0.join("calls")).unwrap(), "called\n");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("final"),
        "{out:?}"
    );
    assert!(!tmp.0.join("repo/b.txt").exists());
}

#[test]
fn a_usage_error_is_reported_even_with_no_runner_installed() {
    let tmp = Scratch::new("usage-first");
    tmp.repo(true);
    let out = tmp.goal(&["--execute"]);
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.starts_with("swarm goal: --execute needs --test <cmd> or [gate] full_cmd"),
        "{stderr}"
    );
}

#[test]
fn a_repository_without_a_commit_is_refused_before_planning() {
    let tmp = Scratch::new("no-commit");
    tmp.repo(false);
    let planner = tmp.planner();
    let out = tmp.goal(&["--execute", "--test", "true", "--", &planner]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("repo") && stderr.contains("commit"),
        "{stderr}"
    );
    tmp.nothing_planned();
}

#[test]
fn missing_independent_check_refuses_auto_merge_before_planning() {
    let tmp = Scratch::new("missing-check");
    tmp.repo(true);
    let planner = tmp.planner();
    let out = tmp.goal(&[
        "--execute",
        "--test",
        "true",
        "--auto-merge",
        "--",
        &planner,
    ]);
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("final-check"),
        "{out:?}"
    );
    tmp.nothing_planned();
}

#[test]
fn uncommitted_changes_refuse_an_auto_merging_goal_before_planning() {
    let tmp = Scratch::new("dirty");
    tmp.repo(true);
    fs::write(tmp.0.join("repo/a.txt"), "edited\n").unwrap();
    let planner = tmp.planner();

    let out = tmp.goal(&[
        "--execute",
        "--test",
        "true",
        "--auto-merge",
        "--",
        &planner,
    ]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("auto-merge requires a clean working tree"),
        "{stderr}"
    );
    tmp.nothing_planned();

    // The repository's own setting counts as asking for the merge.
    tmp.git(&["config", "swarm.autoMergeMain", "true"]);
    let out = tmp.goal(&["--execute", "--test", "true", "--", &planner]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    tmp.nothing_planned();

    // Without a merge the work tree is not touched, so planning goes ahead.
    let out = tmp.goal(&[
        "--execute",
        "--test",
        "true",
        "--no-auto-merge",
        "--",
        &planner,
    ]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(tmp.0.join("planned").exists(), "{out:?}");
}
