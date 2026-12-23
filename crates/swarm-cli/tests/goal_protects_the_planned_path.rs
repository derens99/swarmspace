//! `swarm goal --execute` protects the path its plan says it protects, not a
//! `tests` directory the repository does not have.
#![cfg(unix)]

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use swarm_queue::lifecycle::load_run_flags;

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
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn goal_execute_protects_the_test_directory_the_plan_names() {
    let tmp = Scratch::new("goal-protect");
    let repo = tmp.0.join("repo");
    fs::create_dir_all(repo.join("test")).unwrap();
    fs::write(repo.join("lib.txt"), "lib\n").unwrap();
    fs::write(
        repo.join("test/test_lib.py"),
        "def test_lib():\n    assert True\n",
    )
    .unwrap();
    for args in [
        &["init", "--quiet", "-b", "main"][..],
        &["config", "user.name", "Test"],
        &["config", "user.email", "test@localhost"],
        &["config", "commit.gpgsign", "false"],
        &["add", "--all"],
        &["commit", "--quiet", "-m", "base"],
    ] {
        let status = swarm_queue::process::git_command(&repo)
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "{args:?}");
    }
    // As the planner it answers with two tasks that share files, so the plan
    // recommends protecting the tests; as a worker it writes its own file.
    let mut runner = "cat >/dev/null\n\
        if test -n \"$SWARM_WORKER_ID\"; then echo ok > \"$SWARM_WORKER_ID\"; exit; fi\n\
        cat <<'END'\n"
        .to_owned();
    for name in ["one", "two"] {
        runner.push_str(&format!(
            "=== TASK: {name} ===\n---\nname: {name}\ndepends_on: []\n---\n\
             Edit lib.txt and test/test_lib.py for {name}.\n"
        ));
    }
    runner.push_str("END\n");

    let out = Command::new(env!("CARGO_BIN_EXE_swarm"))
        .current_dir(&tmp.0)
        .env("SWARM_HOME", tmp.0.join("home"))
        .env_remove("SWARM_WORKER_ID")
        .args([
            "goal",
            "change the library",
            "repo",
            "--execute",
            "--no-auto-merge",
            "--out-dir",
            "plan",
            "--test",
            "true",
            "--",
            "sh",
            "-c",
            &runner,
        ])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stdout.contains("Protect `test`"), "{stdout}\n{stderr}");
    let flags = load_run_flags(&tmp.0.join("plan-run"))
        .unwrap_or_else(|| panic!("no saved run flags\n{stdout}\n{stderr}"));
    assert_eq!(flags.protect.as_deref(), Some("test"), "{stdout}\n{stderr}");
    assert!(
        !stderr.contains("matches no tracked file"),
        "the default pathspec was used: {stderr}"
    );
}

#[test]
fn goal_execute_preserves_pinned_swarm_toml_identity_and_union_settings() {
    let tmp = Scratch::new("goal-pinned-toml");
    let repo = tmp.0.join("repo");
    fs::create_dir_all(repo.join("Tests")).unwrap();
    fs::write(repo.join("Club.swift"), "struct Club {}\n").unwrap();
    fs::write(
        repo.join("Tests/ClubTests.swift"),
        "import Testing\n@Test func clubExists() { #expect(true) }\n",
    )
    .unwrap();
    fs::write(
        repo.join("swarm.toml"),
        "schema_version = 1\n\
         [gate]\n\
         full_cmd = \"true\"\n\
         [profile]\n\
         pinned = true\n\
         landing_mode = \"train\"\n\
         union_mode = \"structural\"\n\
         max_concurrent_agents = 2\n\
         [slots]\n\
         disk_floor_gb = 0.0\n\
         [protect]\n\
         mode = \"identity\"\n",
    )
    .unwrap();
    for args in [
        &["init", "--quiet", "-b", "main"][..],
        &["config", "user.name", "Test"],
        &["config", "user.email", "test@localhost"],
        &["config", "commit.gpgsign", "false"],
        &["add", "--all"],
        &["commit", "--quiet", "-m", "base"],
    ] {
        let status = swarm_queue::process::git_command(&repo)
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "{args:?}");
    }
    let mut runner = "cat >/dev/null\n\
        if test -n \"$SWARM_WORKER_ID\"; then echo ok > \"$SWARM_WORKER_ID\"; exit; fi\n\
        cat <<'END'\n"
        .to_owned();
    for name in ["one", "two"] {
        runner.push_str(&format!(
            "=== TASK: {name} ===\n---\nname: {name}\ndepends_on: []\n---\n\
             Edit Club.swift and Tests/ClubTests.swift for {name}.\n"
        ));
    }
    runner.push_str("END\n");

    let out = Command::new(env!("CARGO_BIN_EXE_swarm"))
        .current_dir(&tmp.0)
        .env("SWARM_HOME", tmp.0.join("home"))
        .env_remove("SWARM_WORKER_ID")
        .args([
            "goal",
            "update club rules",
            "repo",
            "--execute",
            "--no-auto-merge",
            "--out-dir",
            "plan",
            "--",
            "sh",
            "-c",
            &runner,
        ])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stdout}\n{stderr}");
    let flags = load_run_flags(&tmp.0.join("plan-run"))
        .unwrap_or_else(|| panic!("no saved run flags\n{stdout}\n{stderr}"));
    assert_eq!(
        flags.protect_mode, "identity",
        "pinned swarm.toml identity mode was clobbered\n{stdout}\n{stderr}"
    );
    assert_eq!(
        flags.union_mode, "structural",
        "pinned swarm.toml structural union was clobbered\n{stdout}\n{stderr}"
    );
}
