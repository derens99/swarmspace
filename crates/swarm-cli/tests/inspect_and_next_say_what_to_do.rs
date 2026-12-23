//! `swarm inspect`, `swarm next` and `swarm pr` on a finished run say in plain
//! words why a goal verdict is not `verified`, which tasks have nothing to
//! show, where a rolled-back run's work went, and which command to run next.
//! Every worker here is a shell one-liner; no model runner is started.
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
        Self(dir.canonicalize().unwrap())
    }

    /// `swarm` run from the scratch directory with its own `SWARM_HOME`.
    fn swarm(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_swarm"))
            .current_dir(&self.0)
            .env("SWARM_HOME", self.0.join("home"))
            .env_remove("SWARM_GATE_WRAPPER")
            .args(args)
            .output()
            .unwrap()
    }

    /// A repository on `main` with one commit, and a task with no `accept:`.
    fn repo(&self) -> PathBuf {
        let repo = self.0.join("repo");
        fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["config", "user.name", "Test"]);
        git(&repo, &["config", "user.email", "test@localhost"]);
        git(&repo, &["config", "commit.gpgsign", "false"]);
        fs::write(repo.join("README"), "base\n").unwrap();
        git(&repo, &["add", "README"]);
        git(&repo, &["commit", "-qm", "base"]);
        fs::write(self.0.join("task.md"), "Add the feature file.\n").unwrap();
        repo
    }

    /// One task on `branch`, recorded in the directory of the same name.
    fn run(&self, branch: &str, options: &[&str], worker: &str) -> Output {
        let mut args = vec!["run", "repo", branch, branch, "true"];
        args.extend(options);
        args.extend(["task.md", "--", "sh", "-c", worker]);
        self.swarm(&args)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn stdout(output: Output) -> String {
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn stderr_of_failure(output: Output) -> String {
    assert!(
        !output.status.success(),
        "expected a failure, got: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    String::from_utf8(output.stderr).unwrap()
}

fn git(repo: &Path, args: &[&str]) -> String {
    let output = swarm_queue::process::git_command(repo)
        .args(args)
        .output()
        .unwrap();
    stdout(output).trim().to_owned()
}

/// The string value of `"key":"..."` in a JSON text.
fn json_string(json: &str, key: &str) -> String {
    let marker = format!("\"{key}\":\"");
    let start = json
        .find(&marker)
        .unwrap_or_else(|| panic!("{key} is not a string in {json}"))
        + marker.len();
    json[start..].split('"').next().unwrap().to_owned()
}

#[test]
fn recovery_advice_agrees_with_resume_for_retired_and_damaged_settings() {
    let f = Scratch::new("resume-compatibility");
    f.repo();
    assert!(!f.run("partial", &[], "exit 1").status.success());
    for (flags, reason) in [
        ("batch=true", "0.3.0"),
        ("jobs=invalid", "invalid run_flags"),
    ] {
        swarm_queue::lifecycle::save_manifest_extra(&f.0.join("partial"), "run_flags", flags)
            .unwrap();
        let error = stderr_of_failure(f.swarm(&["resume", "partial"]));
        assert!(error.contains(reason), "{error}");
        assert!(!f.0.join("partial-resume").exists());
        for cmd in ["inspect", "next"] {
            let text = stdout(f.swarm(&[cmd, "repo", "--run", "partial"]));
            assert!(
                text.contains(reason) && !text.contains("swarm resume"),
                "{text}"
            );
        }
    }
}

#[test]
fn an_unverified_green_run_says_why_and_ends_with_commands() {
    let tmp = Scratch::new("why-unverified");
    tmp.repo();
    stdout(tmp.run("work", &["--no-auto-merge"], "echo feature >feature"));
    let run_dir = tmp.0.join("work").display().to_string();

    let inspect = stdout(tmp.swarm(&["inspect", "repo", "--run", "work"]));
    let next = stdout(tmp.swarm(&["next", "repo", "--run", "work"]));
    for text in [&inspect, &next] {
        assert!(text.contains("Goal verdict · unverified"), "{text}");
        assert!(
            text.contains("Why · agent-1 (task.md) has no acceptance check"),
            "{text}"
        );
        assert!(
            text.contains("Why · no final check was configured"),
            "{text}"
        );
        assert!(
            text.contains("Outcome checks passed on the final commit · 0"),
            "{text}"
        );
        assert!(text.contains("To verify · "), "{text}");
        assert!(text.contains("--final-check"), "{text}");
        assert!(text.contains("`accept: <command>`"), "{text}");
        assert!(!text.contains("run-clarity"), "{text}");
        assert!(!text.contains("Goal satisfied"), "{text}");
        assert!(
            text.contains("Next step · Review the changes: git diff main...work"),
            "{text}"
        );
        assert!(text.contains(" work --run "), "{text}");
        assert!(text.contains(&format!("swarm pr {run_dir}")), "{text}");
    }
    // The last thing `swarm next` prints is a command to run.
    let last = next.lines().last().unwrap();
    assert!(last.starts_with("Next step · "), "{next}");

    let json = stdout(tmp.swarm(&["inspect", "repo", "--run", "work", "--json"]));
    assert!(
        json.contains(r#""goal_verdict_reasons":["agent-1 (task.md) has no acceptance check""#),
        "{json}"
    );
    assert!(
        json.contains(r#""next_steps":["Review the changes"#),
        "{json}"
    );

    // Nothing was merged, so the report offers no revert of a merge.
    let report = stdout(tmp.swarm(&["pr", "work"]));
    assert!(report.contains("Nothing was merged"), "{report}");
    assert!(!report.contains("git branch -D"), "{report}");
    assert!(!report.contains("git revert"), "{report}");
}

#[test]
fn a_task_that_submitted_nothing_is_counted_and_named() {
    let tmp = Scratch::new("no-changes");
    tmp.repo();
    stdout(tmp.run("idle", &["--no-auto-merge"], "true"));

    let inspect = stdout(tmp.swarm(&["inspect", "repo", "--run", "idle"]));
    let next = stdout(tmp.swarm(&["next", "repo", "--run", "idle"]));
    let named = "1 of 1 task(s) submitted no changes and have no acceptance check";
    for text in [&inspect, &next] {
        assert!(text.contains(named), "{text}");
        assert!(text.contains("agent-1 (task)"), "{text}");
        assert!(!text.contains("Goal satisfied"), "{text}");
        assert!(!text.contains("Run finished"), "{text}");
        assert!(text.contains("nothing to review or merge"), "{text}");
    }
    assert!(next.contains("No pending tasks, but"), "{next}");
    let json = stdout(tmp.swarm(&["inspect", "repo", "--run", "idle", "--json"]));
    assert!(
        json.contains(r#""no_change_tasks":["agent-1 (task)"]"#),
        "{json}"
    );
    // `swarm pr` counts the same run as nothing landed.
    let title = stdout(tmp.swarm(&["pr", "idle"]));
    assert!(title.contains("| Landed / Submitted | 0 / "), "{title}");
}

#[test]
fn a_rolled_back_merge_is_reported_with_the_ref_that_holds_the_work() {
    let tmp = Scratch::new("rolled-back-merge");
    let repo = tmp.repo();
    let base = git(&repo, &["rev-parse", "HEAD"]);
    stdout(tmp.run(
        "merged",
        &["--auto-merge", "--final-check", "grep -qx feature feature"],
        "echo feature >feature",
    ));
    let before = stdout(tmp.swarm(&["inspect", "repo", "--run", "merged", "--json"]));
    assert!(before.contains(r#""state":"merged""#), "{before}");
    let rollback = json_string(&before, "rollback_ref");
    assert!(rollback.starts_with("refs/swarm/pre-merge/"), "{before}");
    let merged_tip = git(&repo, &["rev-parse", "HEAD"]);
    // While merged, `swarm next` gives the command that undoes it.
    let next = stdout(tmp.swarm(&["next", "repo", "--run", "merged"]));
    assert!(next.contains("swarm rollback"), "{next}");
    assert!(next.contains(&rollback), "{next}");

    stdout(tmp.swarm(&["rollback", "repo", &rollback]));
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), base);
    // Auto-merge deleted the run's branch: the work is on no branch now.
    assert!(git(&repo, &["branch", "--list", "merged"]).is_empty());

    let json = stdout(tmp.swarm(&["inspect", "repo", "--run", "merged", "--json"]));
    assert!(json.contains(r#""state":"rolled_back""#), "{json}");
    assert!(json.contains(r#""needs_review":false"#), "{json}");
    let saved = json_string(&json, "pre_rollback_ref");
    assert!(saved.starts_with("refs/swarm/pre-rollback/"), "{json}");
    assert_eq!(git(&repo, &["rev-parse", &saved]), merged_tip);

    let inspect = stdout(tmp.swarm(&["inspect", "repo", "--run", "merged"]));
    let next = stdout(tmp.swarm(&["next", "repo", "--run", "merged"]));
    let report = stdout(tmp.swarm(&["pr", "merged"]));
    for text in [&inspect, &next, &report] {
        assert!(text.contains("Rolled back"), "{text}");
        assert!(text.contains(&saved), "{text}");
        assert!(!text.contains("could not be confirmed"), "{text}");
        assert!(!text.contains("Check local main and"), "{text}");
    }
    assert!(!next.contains("Stop for review"), "{next}");
    assert!(report.contains("Already rolled back"), "{report}");
    assert!(!report.contains("git revert"), "{report}");
}

#[test]
fn a_run_published_straight_to_its_branch_names_its_rollback_ref() {
    let tmp = Scratch::new("published-to-main");
    let repo = tmp.repo();
    let base = git(&repo, &["rev-parse", "HEAD"]);
    stdout(tmp.run(
        "main",
        &["--publish-policy", "ff-clean"],
        "echo feature >feature",
    ));
    assert_ne!(git(&repo, &["rev-parse", "main"]), base);

    let json = stdout(tmp.swarm(&["inspect", "repo", "--run", "main", "--json"]));
    assert!(json.contains(r#""state":"reachable""#), "{json}");
    let saved = json_string(&json, "pre_publish_ref");
    assert!(saved.starts_with("refs/swarm/pre-publish/"), "{json}");
    assert_eq!(git(&repo, &["rev-parse", &saved]), base);

    let inspect = stdout(tmp.swarm(&["inspect", "repo", "--run", "main"]));
    let next = stdout(tmp.swarm(&["next", "repo", "--run", "main"]));
    let report = stdout(tmp.swarm(&["pr", "main"]));
    for text in [&inspect, &next, &report] {
        assert!(text.contains(&saved), "{text}");
        assert!(text.contains("swarm rollback"), "{text}");
    }

    // The checkout may lag behind the branch the run moved; bring it level
    // the way a user would before rolling back.
    git(&repo, &["reset", "-q", "--hard", "main"]);
    stdout(tmp.swarm(&["rollback", "repo", &saved]));
    assert_eq!(git(&repo, &["rev-parse", "main"]), base);
    let after = stdout(tmp.swarm(&["inspect", "repo", "--run", "main", "--json"]));
    assert!(after.contains(r#""state":"rolled_back""#), "{after}");
    let kept = json_string(&after, "pre_rollback_ref");
    let next = stdout(tmp.swarm(&["next", "repo", "--run", "main"]));
    assert!(next.contains("Rolled back"), "{next}");
    assert!(next.contains(&kept), "{next}");
    assert!(!next.contains("Cannot locate"), "{next}");
}

#[test]
fn a_run_that_stopped_at_its_baseline_is_named_as_such() {
    let tmp = Scratch::new("baseline-failed");
    tmp.repo();
    let failed = tmp.swarm(&[
        "run",
        "repo",
        "broken",
        "broken",
        "false",
        "--no-auto-merge",
        "task.md",
        "--",
        "sh",
        "-c",
        "true",
    ]);
    assert!(!failed.status.success());
    for command in ["inspect", "next"] {
        let error = stderr_of_failure(tmp.swarm(&[command, "repo", "--run", "broken"]));
        assert!(error.contains("run-manifest.tsv is missing"), "{error}");
        assert!(error.contains("stopped at its baseline"), "{error}");
        assert!(error.contains("broken/base.log"), "{error}");
        assert!(!error.contains("os error 2"), "{error}");
    }
    // A directory that never was a run is told apart.
    fs::create_dir(tmp.0.join("empty")).unwrap();
    let error = stderr_of_failure(tmp.swarm(&["inspect", "repo", "--run", "empty"]));
    assert!(error.contains("run-manifest.tsv is missing"), "{error}");
    assert!(error.contains("not a run directory"), "{error}");
}

#[test]
fn a_repository_with_no_commits_is_not_called_something_else() {
    let tmp = Scratch::new("no-commits");
    let repo = tmp.0.join("fresh");
    fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    for command in ["inspect", "next"] {
        let error = stderr_of_failure(tmp.swarm(&[command, "fresh"]));
        assert!(error.contains("has no commits yet"), "{error}");
        assert!(error.contains("initial commit"), "{error}");
        assert!(!error.contains("not a Git repository"), "{error}");
    }
    // A directory outside any repository keeps its own message.
    fs::create_dir(tmp.0.join("plain")).unwrap();
    let error = stderr_of_failure(
        Command::new(env!("CARGO_BIN_EXE_swarm"))
            .current_dir(&tmp.0)
            .env("SWARM_HOME", tmp.0.join("home"))
            .env("GIT_CEILING_DIRECTORIES", &tmp.0)
            .args(["inspect", "plain"])
            .output()
            .unwrap(),
    );
    assert!(
        error.contains("is not a Git repository checkout"),
        "{error}"
    );
}

#[test]
fn the_report_says_why_a_worker_failed() {
    let tmp = Scratch::new("worker-failed");
    tmp.repo();
    let run = tmp.run("failing", &["--no-auto-merge"], "exit 3");
    assert!(!run.status.success());
    let report = stdout(tmp.swarm(&["pr", "failing"]));
    let row = report
        .lines()
        .find(|line| line.starts_with("| agent-1 | worker_failed |"))
        .unwrap_or_else(|| panic!("no failed row in {report}"));
    assert!(row.contains("exit status: 3"), "{row}");

    // The log sits in a directory the worker can write to: a link planted
    // there is not followed.
    let log = tmp.0.join("failing/agent-1/worker-error.log");
    fs::write(tmp.0.join("secret"), "do not print this\n").unwrap();
    fs::remove_file(&log).unwrap();
    std::os::unix::fs::symlink(tmp.0.join("secret"), &log).unwrap();
    let report = stdout(tmp.swarm(&["pr", "failing"]));
    assert!(!report.contains("do not print this"), "{report}");
}

#[test]
fn a_publish_to_an_existing_side_branch_preserves_its_previous_work() {
    let tmp = Scratch::new("side-publish");
    let repo = tmp.repo();
    git(&repo, &["branch", "release"]);
    stdout(tmp.run(
        "release",
        &["--publish-policy", "ff-clean"],
        "echo feature >feature",
    ));
    for args in [
        vec!["pr", "release"],
        vec!["inspect", "repo", "--run", "release"],
    ] {
        let text = stdout(tmp.swarm(&args));
        assert!(
            text.contains("swarm rollback") && text.contains("refs/swarm/pre-publish/"),
            "{text}"
        );
        assert!(
            !text.contains("git branch -D") && !text.contains("swarm merge "),
            "{text}"
        );
    }
}

#[test]
fn a_failed_hook_still_leaves_a_merge_that_can_be_inspected_and_undone() {
    let tmp = Scratch::new("merge-hook");
    tmp.repo();
    stdout(tmp.run("work", &["--no-auto-merge"], "echo feature >feature"));
    let failed = stderr_of_failure(tmp.swarm(&[
        "merge",
        "repo",
        "work",
        "--run",
        "work",
        "--post-merge",
        "false",
    ]));
    assert!(failed.contains("merge is kept"), "{failed}");
    let inspect = || stdout(tmp.swarm(&["inspect", "repo", "--run", "work"]));
    let merged = inspect();
    assert!(
        merged.contains("Published tip is on local main")
            && merged.contains("Post-merge hook failed"),
        "{merged}"
    );
    stdout(tmp.swarm(&["rollback", "repo", "refs/swarm/pre-merge/work"]));
    assert!(inspect().contains("Rolled back"));
}
