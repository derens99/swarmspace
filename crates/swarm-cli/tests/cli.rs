#![cfg(unix)]

use std::fs;
use std::os::raw::c_int;
use std::os::unix::fs::symlink;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Once;
use std::time::{SystemTime, UNIX_EPOCH};

extern "C" {
    fn atexit(callback: extern "C" fn()) -> c_int;
}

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

/// The `SWARM_HOME` shared by every `swarm()` call in this test process.
fn test_home() -> PathBuf {
    std::env::temp_dir().join(format!("swarm-cli-test-home-{}", std::process::id()))
}

static HOME_CLEANUP: Once = Once::new();

/// Runs when the test process exits: the shared home has no test-owned
/// scratch directory to be removed by a `Drop`.
extern "C" fn remove_test_home() {
    let _ = fs::remove_dir_all(test_home());
}

/// `swarm` with a temporary `SWARM_HOME`: every `swarm run` registers itself
/// in `$SWARM_HOME/runs.tsv`, so a test must never fall back to `~/.swarm`.
/// Tests that need their own home still override this with `.env`.
fn swarm() -> Command {
    HOME_CLEANUP.call_once(|| {
        let status = unsafe { atexit(remove_test_home) };
        assert_eq!(
            status,
            0,
            "atexit could not register removal of {}",
            test_home().display()
        );
    });
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_swarm"));
    cmd.env("SWARM_HOME", test_home());
    // A gate of a self-hosted run exports the identity of the worker it is
    // testing. The stand-in runners here tell a worker from a planner by
    // these variables, so an inherited value makes a planner act as a worker.
    cmd.env_remove("SWARM_WORKER_ID");
    cmd.env_remove("SWARM_WORKER_INDEX");
    cmd
}

fn success(output: Output) -> String {
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn git(repo: &Path, args: &[&str]) -> String {
    success(
        swarm_queue::process::git_command(repo)
            .args(args)
            .output()
            .unwrap(),
    )
}

fn repeat_resume(run: &Path) -> String {
    let output = swarm()
        .arg("resume")
        .arg(run)
        .args([
            "--auto-merge",
            "--final-check",
            "grep -qx follow follow.txt",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    String::from_utf8(output.stderr).unwrap()
}

#[test]
fn resume_carries_verified_work_dependencies_assist_flags_and_spawned_tasks() {
    use swarm_queue::lifecycle::{load_run_flags, load_run_manifest, pending_tasks_for_resume};

    let tmp = Scratch::new("resume with spaces");
    let repo = tmp.0.join("repo");
    let run = tmp.0.join("run");
    let first_resume = tmp.0.join("run-resume");
    let second_resume = tmp.0.join("run-resume-resume");
    fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.name", "Test"]);
    git(&repo, &["config", "user.email", "test@localhost"]);
    git(&repo, &["config", "commit.gpgsign", "false"]);
    git(&repo, &["commit", "--allow-empty", "-qm", "base"]);
    let child_ready = tmp.0.join("child-ready");
    let follow_ready = tmp.0.join("follow-ready");
    fs::write(
        tmp.0.join("initial.md"),
        format!(
            r#"---
name: parent
accept: test -f parent.txt
---
### SCRIPT
cat > follow.md <<'TASK'
---
depends_on: [self]
runner: false
accept: false
---
### SCRIPT
test "$SWARM_WORKER_ID" = agent-4
test -f parent.txt
test -f '{}'
echo follow > follow.txt
TASK
sh .swarm/spawn follow.md
rm follow.md
echo parent > parent.txt
"#,
            follow_ready.display()
        ),
    )
    .unwrap();
    fs::write(
        tmp.0.join("child.md"),
        format!(
            r#"---
name: child
depends_on: [parent, agent-1]
accept: test -f child.txt
---
### SCRIPT
test "$SWARM_WORKER_ID" = agent-2
test -f parent.txt
test ! -f moved.txt
test -f '{}'
test -x .swarm/check
sh .swarm/check
sh .swarm/note 'resumed child'
echo child > child.txt
"#,
            child_ready.display()
        ),
    )
    .unwrap();
    fs::write(tmp.0.join("unchanged.md"), ":\n### SCRIPT\n:\n").unwrap();

    let first = swarm()
        .current_dir(&tmp.0)
        .arg("run")
        .arg(&repo)
        .args([
            "integration/resume",
            "run",
            "true",
            "--jobs",
            "1",
            "--collaboration",
            "messages",
            "--max-spawn",
            "1",
        ])
        .args([
            "--check",
            "test -f parent.txt",
            "--flake-retry",
            "2",
            "--flake-rerun",
            "true",
        ])
        .args(["--memory-dir", "memory", "--no-accept-preflight"])
        .args(["--sync-trunk", "main"])
        .args([
            "initial.md",
            "child.md",
            "unchanged.md",
            "--",
            "sh",
            "-c",
            // A spawned task's text ends with a marker line, which is not
            // shell: bash happens to tolerate it, dash does not.
            "awk 'found && /^END OF TEXT FROM ANOTHER AGENT/ { exit } found { print } /^### SCRIPT$/ { found = 1 }' | sh -se",
        ])
        .output()
        .unwrap();
    assert_eq!(first.status.code(), Some(1), "{first:?}");
    let original = git(&repo, &["rev-parse", "integration/resume"]);
    assert_eq!(
        git(&repo, &["show", "integration/resume:parent.txt"]).trim(),
        "parent"
    );

    fs::remove_file(tmp.0.join("initial.md")).unwrap();
    fs::write(
        tmp.0.join("child.md"),
        "---\nname: edited\ndepends_on: [unknown]\n---\n### SCRIPT\nexit 77\n",
    )
    .unwrap();
    fs::write(repo.join("moved.txt"), "moved\n").unwrap();
    git(&repo, &["add", "moved.txt"]);
    git(&repo, &["commit", "-qm", "advance source HEAD"]);
    git(&repo, &["branch", "-f", "integration/resume", "HEAD"]);
    fs::write(&child_ready, "").unwrap();
    let partial = swarm()
        .args(["resume", &format!("{}/", run.display())])
        .output()
        .unwrap();
    assert_eq!(partial.status.code(), Some(1), "{partial:?}");
    // A task another agent spawned is still marked as that agent's text when
    // it is carried into a resumed run.
    let carried = fs::read_to_string(first_resume.join("agent-4/prompt.md")).unwrap();
    assert!(
        carried.contains("This task was written by another agent"),
        "{carried}"
    );
    let manifest = load_run_manifest(&first_resume).unwrap();
    assert_eq!(manifest.base, original.trim());
    assert!(!first_resume.join("agent-1").exists());
    assert!(!first_resume.join("agent-3").exists());
    assert_eq!(
        pending_tasks_for_resume(&first_resume, &manifest).unwrap(),
        [first_resume.join("spawned/task-1.md").to_string_lossy()]
    );
    let assist = load_run_flags(&first_resume).unwrap().assist.unwrap();
    assert!(!assist.notes && assist.no_accept_preflight);
    assert_eq!(assist.flake_retries, 2);
    assert_eq!(assist.flake_rerun_cmd.as_deref(), Some("true"));
    assert_eq!(
        assist.memory_dir,
        Some(tmp.0.canonicalize().unwrap().join("memory"))
    );

    let missing = swarm()
        .arg("resume")
        .arg(&first_resume)
        .arg("--auto-merge")
        .output()
        .unwrap();
    assert!(!missing.status.success());
    assert!(
        String::from_utf8_lossy(&missing.stderr).contains("final-check"),
        "{missing:?}"
    );
    assert!(!second_resume.exists());

    fs::write(&follow_ready, "").unwrap();
    let hint = repeat_resume(&run);
    assert!(hint.contains("pending"), "{hint}");
    assert!(
        hint.contains(&format!("swarm resume '{}'", first_resume.display())),
        "{hint}"
    );
    assert!(!second_resume.exists());
    fs::remove_file(tmp.0.join("child.md")).unwrap();
    success(swarm().arg("resume").arg(&first_resume).output().unwrap());
    assert!(second_resume.join("agent-4").is_dir());
    assert!(!second_resume.join("agent-2").exists());
    assert_eq!(
        git(
            &repo,
            &["ls-tree", "--name-only", "integration/resume-resume-resume"]
        ),
        "child.txt\nfollow.txt\nmoved.txt\nparent.txt\n"
    );

    let head = git(&repo, &["rev-parse", "HEAD"]);
    let results = second_resume.join("results.tsv");
    let before = fs::read(&results).unwrap();
    let hint = repeat_resume(&first_resume);
    assert!(hint.contains("complete"), "{hint}");
    assert!(
        hint.contains(&format!("swarm viz '{}'", second_resume.display())),
        "{hint}"
    );
    assert_eq!(fs::read(results).unwrap(), before);
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), head);
    assert!(!tmp.0.join("run-resume-resume-resume").exists());

    // Even a matching repo and branch don't establish which run was retried.
    swarm_queue::lifecycle::save_manifest_extra(
        &second_resume,
        "resumed_from",
        run.to_str().unwrap(),
    )
    .unwrap();
    let collision = repeat_resume(&first_resume);
    assert!(
        collision.contains("integration branch already exists"),
        "{collision}"
    );
    assert!(!collision.contains("already resumed"), "{collision}");
}

#[test]
fn retired_run_modes_can_be_inspected_but_never_redispatched() {
    use swarm_queue::lifecycle::{
        check_resume_compatibility, load_run_flags, save_manifest_extra, save_run_manifest,
        RunManifest,
    };
    let tmp = Scratch::new("retired-flags");
    let dir = &tmp.0;
    git(dir, &["init", "-q"]);
    git(
        dir,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=t@localhost",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--allow-empty",
            "-qm",
            "base",
        ],
    );
    let base = git(dir, &["rev-parse", "HEAD"]).trim().to_owned();
    let run = dir.join("run");
    fs::create_dir(&run).unwrap();
    save_run_manifest(
        &run,
        &RunManifest {
            repo: dir.clone(),
            branch: "integration/old".into(),
            base: base.clone(),
            test: "true".into(),
            runner: vec!["sh".into()],
            tasks: vec!["one.md".into()],
        },
    )
    .unwrap();
    fs::write(
        run.join("results.tsv"),
        format!("# base\t{base}\ttest_s=0\tstatus=true\n"),
    )
    .unwrap();
    for (fields, flag) in [
        ("batch=true", "--batch"),
        ("hedge=true", "--hedge"),
        ("shard_queue=module", "--shard-queue"),
        (
            "assist=\tassist_notes=true\tassist_collaboration=off",
            "--notes",
        ),
        ("rescue_runner=\trescue_arg=other", "--rescue-runner"),
    ] {
        save_manifest_extra(&run, "run_flags", fields).unwrap();
        assert!(load_run_flags(&run).is_some());
        let out = swarm().arg("resume").arg(&run).output().unwrap();
        let error = String::from_utf8_lossy(&out.stderr);
        assert!(
            !out.status.success() && error.contains(flag) && error.contains("0.3.0"),
            "{error}"
        );
        assert!(!dir.join("run-resume").exists());
        let inspected = swarm()
            .arg("inspect")
            .arg(dir)
            .arg("--run")
            .arg(&run)
            .arg("--json")
            .output()
            .unwrap();
        assert!(
            String::from_utf8_lossy(&inspected.stdout).contains("goal_verdict"),
            "{inspected:?}"
        );
    }
    for fields in [
        "batch=false\thedge=false\thedge_stall_s=30\tshard_queue=off\tassist=\tassist_notes=false",
        "assist=\tassist_notes=true\tassist_collaboration=messages",
    ] {
        save_manifest_extra(&run, "run_flags", fields).unwrap();
        check_resume_compatibility(&run).unwrap();
    }
}

#[test]
fn resume_fetches_a_verified_base_kept_only_in_the_previous_run_store() {
    use swarm_queue::lifecycle::{save_run_flags, save_run_manifest, RunManifest};
    use swarm_queue::RunOptions;

    let tmp = Scratch::new("isolated-resume");
    let repo = tmp.0.join("repo");
    let run = tmp.0.join("run");
    fs::create_dir(&repo).unwrap();
    fs::create_dir(&run).unwrap();
    git(&repo, &["init", "-q"]);
    git(&repo, &["config", "user.name", "Test"]);
    git(&repo, &["config", "user.email", "test@localhost"]);
    git(&repo, &["config", "commit.gpgsign", "false"]);
    git(&repo, &["commit", "--allow-empty", "-qm", "base"]);
    let base = git(&repo, &["rev-parse", "HEAD"]).trim().to_owned();
    let objects = run.join("objects.git");
    git(
        &run,
        &[
            "clone",
            "--bare",
            "--shared",
            repo.to_str().unwrap(),
            "objects.git",
        ],
    );
    let tree = run.join("tree");
    git(
        &objects,
        &["worktree", "add", "--detach", tree.to_str().unwrap(), &base],
    );
    fs::write(tree.join("accepted.txt"), "accepted\n").unwrap();
    git(&tree, &["add", "accepted.txt"]);
    git(
        &tree,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@localhost",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "verified",
        ],
    );
    let verified = git(&tree, &["rev-parse", "HEAD"]).trim().to_owned();
    git(
        &objects,
        &["update-ref", "refs/swarm/verified-watermark", &verified],
    );
    let source_has_verified = swarm_queue::process::git_command(&repo)
        .args(["cat-file", "-e", &verified])
        .output()
        .unwrap()
        .status
        .success();
    assert!(!source_has_verified);

    let pending = tmp.0.join("pending.md");
    fs::write(&pending, "test -f accepted.txt\n").unwrap();
    save_run_manifest(
        &run,
        &RunManifest {
            repo: repo.clone(),
            branch: "integration/isolated".to_owned(),
            base,
            test: "true".to_owned(),
            runner: vec!["sh".into(), "-se".into()],
            tasks: vec![
                tmp.0.join("accepted.md").to_string_lossy().into_owned(),
                pending.to_string_lossy().into_owned(),
            ],
        },
    )
    .unwrap();
    save_run_flags(&run, &RunOptions::default().saved_flags()).unwrap();
    fs::write(
        run.join("results.tsv"),
        format!("agent\toutcome\n# task_final\tagent-1\tverified\t{verified}\n"),
    )
    .unwrap();

    success(swarm().arg("resume").arg(&run).output().unwrap());
    assert_eq!(
        git(&repo, &["rev-parse", "integration/isolated-resume"]).trim(),
        verified
    );
    assert_eq!(
        git(&repo, &["show", "integration/isolated-resume:accepted.txt"]),
        "accepted\n"
    );
}

// Comment records such as # task_final carry detail for an existing row.
fn count_outcome(report: &str, outcome: &str) -> usize {
    report
        .lines()
        .filter(|row| row.starts_with("agent-") && row.split('\t').nth(1) == Some(outcome))
        .count()
}

#[test]
fn run_lands_only_tested_submissions_and_continues_after_conflicts() {
    let tmp = Scratch::new("run");
    let repo = tmp.0.join("repo");
    let run = tmp.0.join("run");
    fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q"]);
    fs::write(repo.join("shared.txt"), "base\n").unwrap();
    git(&repo, &["add", "."]);
    git(
        &repo,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@localhost",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "base",
        ],
    );
    let base = git(&repo, &["rev-parse", "HEAD"]);
    fs::write(repo.join("private.txt"), "the caller's unsaved work").unwrap();

    let tasks = [
        "test ! -e private.txt && echo one > shared.txt",
        "test ! -e private.txt && echo two > shared.txt",
        "printf '\\000\\377\\012' > independent.bin",
        "touch broken",
        "exit 9",
        ":",
    ];
    let mut cmd = swarm();
    cmd.arg("run")
        .arg(&repo)
        .arg("integration/check")
        .arg(&run)
        .arg("test ! -e broken && test ! -e private.txt");
    for (index, task) in tasks.iter().enumerate() {
        let path = tmp.0.join(format!("task-{index}"));
        fs::write(&path, task).unwrap();
        cmd.arg(path);
    }
    let out = cmd.args(["--", "sh", "-se"]).output().unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let report = fs::read_to_string(run.join("results.tsv")).unwrap();
    for (outcome, count) in [
        ("accepted", 2),
        ("conflict", 1),
        ("tests_failed", 1),
        ("worker_failed", 1),
        ("no_changes", 1),
    ] {
        assert_eq!(count_outcome(&report, outcome), count, "{report}");
    }
    assert!(!run.join("integration").exists());
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), base);
    assert_eq!(
        fs::read_to_string(repo.join("shared.txt")).unwrap(),
        "base\n"
    );
    assert_eq!(
        fs::read_to_string(repo.join("private.txt")).unwrap(),
        "the caller's unsaved work"
    );
    let branch = "integration/check";
    assert_eq!(
        git(&repo, &["rev-list", "--count", &format!("HEAD..{branch}")]).trim(),
        "2"
    );
    assert_eq!(
        git(&repo, &["ls-tree", "--name-only", branch]),
        "independent.bin\nshared.txt\n"
    );
    assert!(report.contains("landed=2\tsubmitted=4\tconflicts=1"));

    let blocked = tmp.0.join("blocked");
    let result = swarm()
        .arg("run")
        .arg(&repo)
        .arg("integration/blocked")
        .arg(&blocked)
        .arg("false")
        .arg(tmp.0.join("task-0"))
        .args(["--", "sh", "-se"])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&result.stderr).contains("baseline failed"));
    assert!(!blocked.join("agent-1").exists());
    assert!(!blocked.join("integration").exists());
    assert!(git(&repo, &["branch", "--list", "integration/blocked"]).is_empty());
}

#[test]
fn published_line_totals_agent_time_and_peak_queue_wait() {
    let tmp = Scratch::new("totals");
    let tasks = ["echo one >> list.txt", "sleep 1; echo two >> list.txt"];
    let files = [("list.txt", "base\n")];
    let out = colliding_run(&tmp, &files, &tasks, "true")
        .args(["--union", "--", "sh", "-se"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let report = fs::read_to_string(tmp.0.join("run/results.tsv")).unwrap();
    let rows: Vec<Vec<&str>> = report
        .lines()
        .filter(|line| !line.starts_with('#'))
        .skip(1)
        .map(|line| line.split('\t').collect())
        .collect();
    assert_eq!(rows.len(), 2, "{report}");
    let agent_total: f64 = rows.iter().map(|row| row[3].parse::<f64>().unwrap()).sum();
    let queue_max = rows
        .iter()
        .map(|row| row[4].parse::<f64>().unwrap())
        .fold(0.0, f64::max);

    let published = report
        .lines()
        .find(|line| line.starts_with("# published"))
        .unwrap();
    let fields: Vec<&str> = published.split('\t').collect();
    let n = fields.len();
    assert!(fields[n - 3].starts_with("agent_s_total="), "{published}");
    assert!(fields[n - 2].starts_with("queue_s_max="), "{published}");
    assert!(fields[n - 1].starts_with("landed_per_hour="), "{published}");
    let total = fields[n - 3].strip_prefix("agent_s_total=").unwrap();
    let peak = fields[n - 2].strip_prefix("queue_s_max=").unwrap();
    // Each row is rounded to milliseconds, so the sum may differ by half a millisecond per row.
    let reported_total: f64 = total.parse().unwrap();
    assert!(
        (reported_total - agent_total).abs() <= 0.0005 * rows.len() as f64 + 1e-9,
        "{published}"
    );
    assert_eq!(peak, format!("{queue_max:.3}"), "{published}");
    assert_eq!(
        total.split('.').nth(1).map(str::len),
        Some(3),
        "{published}"
    );
}

/// A repository with one commit, and a `swarm run` command over shell-script
/// tasks. The runner executes a task as shell, or `repair` for a repair prompt.
fn colliding_run(tmp: &Scratch, files: &[(&str, &str)], tasks: &[&str], test: &str) -> Command {
    let repo = tmp.0.join("repo");
    fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q"]);
    for (name, content) in files {
        let dest = repo.join(name);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(dest, content).unwrap();
    }
    git(&repo, &["add", "."]);
    git(
        &repo,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@localhost",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "base",
        ],
    );
    let mut cmd = swarm();
    cmd.arg("run")
        .arg(&repo)
        .arg("integration/check")
        .arg(tmp.0.join("run"))
        .arg(test);
    for (index, task) in tasks.iter().enumerate() {
        let path = tmp.0.join(format!("task-{index}"));
        fs::write(&path, task).unwrap();
        cmd.arg(path);
    }
    cmd
}

#[test]
fn timeout_kills_a_sleeping_runner_and_the_run_continues() {
    let tmp = Scratch::new("timeout");
    // `exec` makes the sleeping process the runner itself, so the kill reaches it.
    let tasks = ["exec sleep 60", "echo done > finished.txt"];
    let files = [("base.txt", "base\n")];
    let started = std::time::Instant::now();
    let out = colliding_run(&tmp, &files, &tasks, "true")
        .args(["--timeout", "2", "--", "sh", "-se"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(started.elapsed() < std::time::Duration::from_secs(50));
    let report = fs::read_to_string(tmp.0.join("run/results.tsv")).unwrap();
    assert_eq!(count_outcome(&report, "worker_failed"), 1, "{report}");
    assert_eq!(report.matches("\taccepted\t").count(), 1, "{report}");
    let reason = fs::read_to_string(tmp.0.join("run/agent-1/worker-error.log")).unwrap();
    assert!(reason.contains("killed"), "{reason}");
    assert_eq!(
        git(
            &tmp.0.join("repo"),
            &["show", "integration/check:finished.txt"]
        ),
        "done\n"
    );

    assert!(!tmp.0.join("run/agent-1/tmp").exists());

    // Usage errors are reported before the repository is read.
    for args in [
        &["--timeout"][..],
        &["--timeout", "soon"],
        &["--timeout", "0"],
    ] {
        let out = swarm()
            .args(["run", "repo", "integration/usage", "run", "true"])
            .arg(tmp.0.join("task-0"))
            .args(args)
            .args(["--", "sh", "-se"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2), "{args:?}: {out:?}");
    }
}

#[test]
fn a_repair_that_outlives_the_timeout_is_killed_and_the_task_is_rejected() {
    let files = [("base.txt", "base\n")];
    let slow = Scratch::new("slowfix");
    let runner = r#"input=$(cat)
case "$input" in
*"You are the integrator"*) exec sleep 60 ;;
*) eval "$input" ;;
esac"#;
    let tasks = ["echo one > base.txt", "sleep 1; echo two > base.txt"];
    let started = std::time::Instant::now();
    let out = colliding_run(&slow, &files, &tasks, "true")
        .args(["--repair", "--timeout", "3", "--", "sh", "-c", runner])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(started.elapsed() < std::time::Duration::from_secs(50));
    let report = fs::read_to_string(slow.0.join("run/results.tsv")).unwrap();
    assert_eq!(report.matches("\taccepted\t").count(), 1, "{report}");
    assert_eq!(report.matches("\tconflict\t").count(), 1, "{report}");
}

#[test]
fn union_lands_both_sides_of_an_append_conflict() {
    let tmp = Scratch::new("union");
    let tasks = ["echo one >> list.txt", "echo two >> list.txt"];
    let files = [("list.txt", "base\n")];
    let out = colliding_run(&tmp, &files, &tasks, "true")
        .args(["--union", "--", "sh", "-se"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let report = fs::read_to_string(tmp.0.join("run/results.tsv")).unwrap();
    assert_eq!(report.matches("\taccepted\t").count(), 2, "{report}");
    assert!(report.contains("conflicts=1"), "{report}");
    assert!(report.contains("unioned=1\trepaired=0"), "{report}");
    let mut lines: Vec<String> = git(&tmp.0.join("repo"), &["show", "integration/check:list.txt"])
        .lines()
        .map(str::to_owned)
        .collect();
    lines.sort();
    assert_eq!(lines, ["base", "one", "two"]);
}

#[test]
fn run_writes_summary_json_beside_results() {
    let tmp = Scratch::new("summary");
    let tasks = ["echo one >> list.txt", "echo two >> list.txt"];
    let files = [("list.txt", "base\n")];
    let out = colliding_run(&tmp, &files, &tasks, "true")
        .args(["--union", "--", "sh", "-se"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let tip = git(&tmp.0.join("repo"), &["rev-parse", "integration/check"]);
    let summary = fs::read_to_string(tmp.0.join("run/summary.json")).unwrap();
    let prefix = format!(
        "{{\"branch\": \"integration/check\", \"tip\": \"{}\", \"landed\": 2, \"submitted\": 2, \"conflicts\": 1, \"rejected\": 0, \"unioned\": 1, \"repaired\": 0, \"wall_s\": ",
        tip.trim()
    );
    let rest = summary
        .strip_prefix(&prefix)
        .and_then(|rest| rest.strip_suffix("}\n"))
        .unwrap_or_else(|| panic!("{summary}"));
    let (wall, more) = rest.split_once(", ").unwrap();
    assert!(wall.parse::<f64>().unwrap() > 0.0, "{summary}");
    assert!(
        more.starts_with(
            "\"self_landed\": 0, \"land_calls\": 0, \"gates\": 3, \"agent_s_total\": "
        ),
        "{summary}"
    );
}

#[test]
fn repair_runner_fixes_a_conflict_and_a_failing_gate() {
    let tmp = Scratch::new("repair");
    let runner = r#"input=$(cat)
case "$input" in
*"You are the integrator"*)
    case "$input" in *"/integration"*) exit 1 ;; esac
    case "$input" in *"echo two > shared.txt"*|*"echo bad > gate.txt"*) ;; *) exit 1 ;; esac
    if grep -q '^<<<<<<< ' shared.txt; then printf 'one\ntwo\n' > shared.txt; fi
    if grep -q bad gate.txt 2>/dev/null; then echo good > gate.txt; fi
    test ! -e .git/worktrees ;;
*) eval "$input" ;;
esac"#;
    let tasks = [
        "echo one > shared.txt",
        "sleep 1; echo two > shared.txt",
        "echo bad > gate.txt",
    ];
    let files = [("shared.txt", "base\n")];
    let gate = "! grep -q bad gate.txt 2>/dev/null || { echo \"$PWD/gate.txt is bad\"; false; }";
    let out = colliding_run(&tmp, &files, &tasks, gate)
        .args(["--repair", "--", "sh", "-c", runner])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let report = fs::read_to_string(tmp.0.join("run/results.tsv")).unwrap();
    assert_eq!(report.matches("\taccepted\t").count(), 3, "{report}");
    assert_eq!(report.matches("\trepair\t").count(), 2, "{report}");
    assert!(report.contains("conflicts=1"), "{report}");
    assert!(report.contains("unioned=0\trepaired=2"), "{report}");
    let repo = tmp.0.join("repo");
    assert_eq!(
        git(&repo, &["show", "integration/check:shared.txt"]),
        "one\ntwo\n"
    );
    assert_eq!(
        git(&repo, &["show", "integration/check:gate.txt"]),
        "good\n"
    );
    assert_eq!(
        git(&repo, &["rev-list", "--count", "HEAD..integration/check"]).trim(),
        "3"
    );

    // Without the flags, the same collision is rejected.
    let plain = Scratch::new("plain");
    let out = colliding_run(&plain, &files, &tasks[..2], "true")
        .args(["--", "sh", "-se"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let unknown = colliding_run(&Scratch::new("flag"), &files, &tasks[..1], "true")
        .args(["--unoin", "--", "sh", "-se"])
        .output()
        .unwrap();
    assert_eq!(unknown.status.code(), Some(2));
}

#[test]
fn protect_rejects_a_repair_that_rewrites_landed_lines() {
    let tasks = ["echo one > shared.txt", "sleep 1; echo two > shared.txt"];
    let files = [("shared.txt", "base\n"), ("spec.txt", "landed\n")];
    for (edit, landed, last) in [
        ("echo rewritten > spec.txt", 1, "protected"),
        ("echo more >> spec.txt", 2, "accepted"),
    ] {
        let tmp = Scratch::new("protect");
        let runner = format!(
            r#"input=$(cat)
case "$input" in
*"You are the integrator"*) printf 'one\ntwo\n' > shared.txt; {edit} ;;
*) eval "$input" ;;
esac"#
        );
        let out = colliding_run(&tmp, &files, &tasks, "true")
            .args([
                "--repair",
                "--protect",
                "spec.txt",
                "--",
                "sh",
                "-c",
                &runner,
            ])
            .output()
            .unwrap();
        let report = fs::read_to_string(tmp.0.join("run/results.tsv")).unwrap();
        assert_eq!(out.status.code(), Some(2 - landed as i32), "{report}");
        assert_eq!(report.matches("\taccepted\t").count(), landed, "{report}");
        assert!(report.contains(&format!("agent-2\t{last}\t")), "{report}");
    }
    let missing = colliding_run(&Scratch::new("value"), &files, &tasks[..1], "true")
        .args(["--protect", "--", "sh", "-se"])
        .output()
        .unwrap();
    assert_eq!(missing.status.code(), Some(2));
}

#[test]
fn land_lets_running_workers_merge_and_land_their_own_work() {
    let tmp = Scratch::new("land");
    // The runner drops the preamble that explains `.swarm/land` and runs the task.
    // The second worker must start on the original base and see the
    // first landing before trying its merge. A concurrent tip advance
    // would add a retry to land_calls even if the final tree is correct.
    let runner = r#"{
        echo 'wait_for() { while [ ! -f "$markers/$1" ]; do sleep 0.05; done; }'
        sed -n '/^# Your task$/,$p' | sed 1d
    } | markers="$1" sh -se"#;
    let tasks = [
        r#"echo one > shared.txt; wait_for ready
           sh .swarm/land; touch "$markers/first""#,
        // The first call reports a conflict, the second lands the merge.
        r#"echo two > shared.txt; touch "$markers/ready"; wait_for first
           sh .swarm/land && exit 1
           grep -q '^<<<<<<< ' shared.txt || exit 1
           printf 'one\ntwo\n' > shared.txt; sh .swarm/land; touch "$markers/second""#,
        // Never calls land, so it goes through the queue after it exits.
        "wait_for last; echo three > other.txt",
        // The gate rejects the first call and the worker fixes its change.
        r#"wait_for second; echo bad > gate.txt; sh .swarm/land && exit 1
           echo good > gate.txt; sh .swarm/land; touch "$markers/last""#,
    ];
    let files = [("shared.txt", "base\n")];
    let gate = "! grep -q bad gate.txt 2>/dev/null";
    let out = colliding_run(&tmp, &files, &tasks, gate)
        .args([
            "--timeout",
            "60",
            "--land",
            "--",
            "sh",
            "-c",
            runner,
            "runner",
        ])
        .arg(&tmp.0)
        .output()
        .unwrap();
    let report = fs::read_to_string(tmp.0.join("run/results.tsv")).unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}\n{report}");
    assert_eq!(report.matches("\taccepted\t").count(), 4, "{report}");
    assert_eq!(report.matches("\tland\t").count(), 3, "{report}");
    assert!(report.contains("self_landed=3\tland_calls=4"), "{report}");
    // Each task's agent time is counted once, whether or not it landed itself.
    let field = |line: &str, index: usize| line.split('\t').nth(index).unwrap().to_owned();
    let rows: f64 = report
        .lines()
        .filter(|line| line.starts_with("agent-"))
        .map(|line| field(line, 3).parse::<f64>().unwrap())
        .sum();
    let total = report.split("agent_s_total=").nth(1).unwrap();
    let total: f64 = total.split('\t').next().unwrap().parse().unwrap();
    assert!((total - rows).abs() < 0.01, "{report}");
    let repo = tmp.0.join("repo");
    for (file, content) in [
        ("shared.txt", "one\ntwo\n"),
        ("other.txt", "three\n"),
        ("gate.txt", "good\n"),
    ] {
        assert_eq!(
            git(&repo, &["show", &format!("integration/check:{file}")]),
            content
        );
    }
    assert_eq!(
        git(
            &repo,
            &["ls-tree", "-r", "--name-only", "integration/check"]
        ),
        "gate.txt\nother.txt\nshared.txt\n"
    );
}

#[test]
fn version_flags_print_the_package_version_and_commit() {
    let prefix = format!("swarm {} (", env!("CARGO_PKG_VERSION"));
    for flag in ["--version", "-V"] {
        let out = swarm().arg(flag).output().unwrap();
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        let line = String::from_utf8(out.stdout).unwrap();
        let commit = line
            .strip_prefix(&prefix)
            .and_then(|rest| rest.strip_suffix(")\n"))
            .unwrap_or_else(|| panic!("unexpected version line {line:?}"));
        let short_hash = commit.len() == 12
            && commit
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
        assert!(
            short_hash || commit == "commit unknown",
            "commit must be 12 lowercase hex digits or 'commit unknown': {line:?}"
        );
    }
}

/// Drops the preamble that explains `.swarm/land` and runs the task as shell.
const LAND_RUNNER: &str = r#"sed -n '/^# Your task$/,$p' | sed 1d | sh -se"#;

#[test]
fn run_rejects_an_invalid_or_repeated_profile() {
    let files = [("base.txt", "base\n")];
    for flags in [
        &["--profile", "turbo"][..],
        &["--profile=turbo"],
        &["--profile="],
        &["--profile"],
        &["--profile", "fast", "--profile=safe"],
        &["--profile", "fast", "--land", "--batch"],
    ] {
        let scratch = Scratch::new("profile-flag");
        let out = colliding_run(&scratch, &files, &["echo x > x.txt"], "true")
            .args(flags)
            .args(["--", "sh", "-se"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2), "{flags:?}: {out:?}");
        assert!(!scratch.0.join("run").exists(), "{flags:?}");
    }
}

#[test]
fn profile_fast_lands_a_simple_run() {
    let tmp = Scratch::new("profile-fast");
    let files = [("base.txt", "base\n")];
    let tasks = ["echo one > a.txt; sh .swarm/land"];
    let out = colliding_run(&tmp, &files, &tasks, "true")
        .args(["--profile", "fast", "--", "sh", "-c", LAND_RUNNER])
        .output()
        .unwrap();
    let report = fs::read_to_string(tmp.0.join("run/results.tsv")).unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}\n{report}");
    assert!(report.contains("self_landed=1"), "{report}");
    let repo = tmp.0.join("repo");
    assert_eq!(git(&repo, &["show", "integration/check:a.txt"]), "one\n");
}

#[test]
fn land_rejects_a_worker_that_gives_up_on_a_conflict() {
    let tmp = Scratch::new("giveup");
    let tasks = [
        "echo one > shared.txt; sh .swarm/land",
        // Told about the conflict, this worker exits cleanly without resolving it.
        "sleep 2; echo two > shared.txt; sh .swarm/land || true",
    ];
    let files = [("shared.txt", "base\n"), ("notes.md", "notes\n")];
    let out = colliding_run(&tmp, &files, &tasks, "true")
        .args(["--land", "--", "sh", "-c", LAND_RUNNER])
        .output()
        .unwrap();
    let report = fs::read_to_string(tmp.0.join("run/results.tsv")).unwrap();
    assert_eq!(out.status.code(), Some(1), "{report}");
    assert!(report.contains("agent-2\tworker_failed\t"), "{report}");
    let reason = fs::read_to_string(tmp.0.join("run/agent-2/worker-error.log")).unwrap();
    assert!(reason.contains("unresolved merge conflict"), "{reason}");
    assert_eq!(
        git(
            &tmp.0.join("repo"),
            &["show", "integration/check:shared.txt"]
        ),
        "one\n"
    );
}

#[test]
fn land_accepts_one_landing_per_worker() {
    let tmp = Scratch::new("twice");
    let tasks = ["echo one > a.txt; sh .swarm/land; echo two > b.txt; sh .swarm/land"];
    let files = [("base.txt", "base\n")];
    let out = colliding_run(&tmp, &files, &tasks, "true")
        .args(["--land", "--", "sh", "-c", LAND_RUNNER])
        .output()
        .unwrap();
    let report = fs::read_to_string(tmp.0.join("run/results.tsv")).unwrap();
    assert_eq!(out.status.code(), Some(0), "{report}");
    assert_eq!(
        report
            .lines()
            .filter(|line| line.starts_with("agent-1\t"))
            .count(),
        1,
        "{report}"
    );
    assert!(report.contains("landed=1\tsubmitted=1"), "{report}");
    assert!(report.contains("self_landed=1\tland_calls=2"), "{report}");
    assert_eq!(
        git(
            &tmp.0.join("repo"),
            &["ls-tree", "--name-only", "integration/check"]
        ),
        "a.txt\nbase.txt\n"
    );
}

#[test]
fn a_hung_test_command_is_killed_and_the_change_rejected() {
    let tmp = Scratch::new("hung");
    let tasks = ["echo x > slow.txt", "sleep 1; echo y > quick.txt"];
    let files = [("base.txt", "base\n")];
    let started = std::time::Instant::now();
    // The sleep runs in a child of the test shell, so the kill has to reach it.
    let out = colliding_run(&tmp, &files, &tasks, "test ! -e slow.txt || (sleep 60)")
        .args(["--test-timeout", "2", "--", "sh", "-se"])
        .output()
        .unwrap();
    let report = fs::read_to_string(tmp.0.join("run/results.tsv")).unwrap();
    assert!(started.elapsed() < std::time::Duration::from_secs(40));
    assert_eq!(out.status.code(), Some(1), "{report}");
    assert!(report.contains("agent-1\ttests_failed\t"), "{report}");
    assert!(report.contains("agent-2\taccepted\t"), "{report}");
    let log = fs::read_to_string(tmp.0.join("run/agent-1/test.log")).unwrap();
    assert!(log.contains("timed out"), "{log}");
}

#[test]
fn protect_compares_removed_lines_not_their_count() {
    let tmp = Scratch::new("swap");
    // The task itself removes the line "own". The repair puts it back and
    // removes the landed line "keep" instead: one removal either way.
    let runner = r#"input=$(cat)
case "$input" in
*"You are the integrator"*) printf 'one\ntwo\n' > shared.txt; printf 'own\n' > spec.txt ;;
*) eval "$input" ;;
esac"#;
    let tasks = [
        "echo one > shared.txt",
        "sleep 1; echo two > shared.txt; printf 'keep\\n' > spec.txt",
    ];
    let files = [("shared.txt", "base\n"), ("spec.txt", "own\nkeep\n")];
    let out = colliding_run(&tmp, &files, &tasks, "true")
        .args([
            "--repair",
            "--protect",
            "spec.txt",
            "--",
            "sh",
            "-c",
            runner,
        ])
        .output()
        .unwrap();
    let report = fs::read_to_string(tmp.0.join("run/results.tsv")).unwrap();
    assert_eq!(out.status.code(), Some(1), "{report}");
    assert!(report.contains("agent-2\tprotected\t"), "{report}");
}

#[test]
fn jobs_limits_how_many_workers_run_at_once() {
    let tmp = Scratch::new("jobs");
    // Each task fails if another task is running at the same time.
    let task = |name: &str| {
        format!("test ! -e ../../busy || exit 1; touch ../../busy; sleep 1; echo x > {name}; rm ../../busy")
    };
    let tasks = [task("a.txt"), task("b.txt"), task("c.txt")];
    let tasks: Vec<&str> = tasks.iter().map(String::as_str).collect();
    let files = [("base.txt", "base\n")];
    let out = colliding_run(&tmp, &files, &tasks, "true")
        .args(["--jobs", "1", "--no-sandbox", "--", "sh", "-se"])
        .output()
        .unwrap();
    let report = fs::read_to_string(tmp.0.join("run/results.tsv")).unwrap();
    assert_eq!(out.status.code(), Some(0), "{report}");
    assert_eq!(report.matches("\taccepted\t").count(), 3, "{report}");
}

#[test]
fn run_rejects_flags_it_would_otherwise_misread() {
    let tmp = Scratch::new("flags");
    let files = [("base.txt", "base\n")];
    for flags in [
        &["--batch", "--land"][..],
        &["--timeout", "1", "--timeout", "2"],
        &["--protect", "a", "--protect", "b"],
        &["--jobs", "0"],
        &["--test-timeout", "soon"],
        &["-u"],
    ] {
        let scratch = Scratch::new("flag");
        let out = colliding_run(&scratch, &files, &["echo x > x.txt"], "true")
            .args(flags)
            .args(["--", "sh", "-se"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2), "{flags:?}: {out:?}");
        assert!(!scratch.0.join("run").exists(), "{flags:?}");
    }
    drop(tmp);
}

#[test]
fn workspace_cli_reports_deletions_and_preserves_symlinks() {
    assert_workspace("copy");
}

#[cfg(target_os = "macos")]
#[test]
fn apfs_cli_clones_with_private_writes() {
    assert_workspace("apfs");
}

#[test]
fn failed_copy_does_not_block_retry() {
    // Use a short temporary pathname to fit Unix-domain sockets on macOS.
    let tmp = Scratch::new("retry");
    let root = tmp.0.join("ws");
    let base = tmp.0.join("base");
    fs::create_dir(&base).unwrap();
    let socket = base.join("socket");
    let _listener = UnixListener::bind(&socket).unwrap();
    let create = || {
        swarm()
            .args(["workspace", "create"])
            .arg(&root)
            .arg("agent")
            .arg(&base)
            .output()
            .unwrap()
    };
    let failure = create();
    assert!(String::from_utf8_lossy(&failure.stderr).contains("special file"));
    assert!(!root.join("agent").exists());
    fs::remove_file(&socket).unwrap();
    success(create());
}

#[test]
fn workspace_list_prints_sorted_workspace_names() {
    let tmp = Scratch::new("list");
    let root = tmp.0.join("workspaces");
    let base = tmp.0.join("base");
    fs::create_dir(&base).unwrap();
    fs::write(base.join("file"), "x").unwrap();
    let list = |root: &Path| {
        success(
            swarm()
                .args(["workspace", "list"])
                .arg(root)
                .output()
                .unwrap(),
        )
    };
    assert_eq!(list(&root), "");
    for agent in ["beta", "alpha"] {
        success(
            swarm()
                .args(["workspace", "create"])
                .arg(&root)
                .arg(agent)
                .arg(&base)
                .output()
                .unwrap(),
        );
    }
    // Stray entries that are not workspaces are not listed.
    fs::write(root.join("notes"), "").unwrap();
    fs::create_dir(root.join("empty")).unwrap();
    assert_eq!(list(&root), "alpha\nbeta\n");
    assert_eq!(list(&tmp.0.join("missing")), "");
}

fn assert_workspace(strategy: &str) {
    let tmp = Scratch::new(strategy);
    let root = tmp.0.join("workspaces");
    let base = tmp.0.join("base");
    fs::create_dir_all(base.join("src")).unwrap();
    fs::write(base.join("src/remove"), "remove").unwrap();
    fs::write(base.join("src/change"), "before").unwrap();
    fs::write(base.join(".git"), "gitdir: ../shared").unwrap();
    symlink("src", base.join("directory-link")).unwrap();
    symlink("src/change", base.join("file-link")).unwrap();
    symlink("missing", base.join("dangling-link")).unwrap();
    let mut create = swarm();
    create
        .args(["workspace", "create"])
        .arg(&root)
        .arg("agent")
        .arg(&base);
    if strategy == "apfs" {
        create.arg("--apfs");
    }
    let tree = PathBuf::from(success(create.output().unwrap()).trim_end());
    for (link, target) in [
        ("directory-link", "src"),
        ("file-link", "src/change"),
        ("dangling-link", "missing"),
    ] {
        assert_eq!(fs::read_link(tree.join(link)).unwrap(), Path::new(target));
    }
    assert!(!tree.join(".git").exists());
    fs::create_dir(tree.join("target")).unwrap();
    fs::write(tree.join("target/artifact"), "ignore").unwrap();
    fs::write(tree.join("src/change"), "after").unwrap();
    fs::remove_file(tree.join("src/remove")).unwrap();
    assert_eq!(
        success(
            swarm()
                .args(["workspace", "changes"])
                .arg(&root)
                .arg("agent")
                .arg(&base)
                .output()
                .unwrap()
        ),
        "src/change\nsrc/remove\n"
    );
    assert_eq!(
        fs::read_to_string(base.join("src/change")).unwrap(),
        "before"
    );
    assert!(base.join("src/remove").exists());

    let misspelled = swarm()
        .args(["workspace", "create"])
        .arg(&root)
        .arg("misspelled")
        .arg(&base)
        .arg("--overlya")
        .output()
        .unwrap();
    assert_eq!(misspelled.status.code(), Some(2));
    assert!(!root.join("misspelled").exists());
    assert!(!swarm()
        .args(["workspace", "changes"])
        .arg(&root)
        .arg("..")
        .arg(&base)
        .output()
        .unwrap()
        .status
        .success());
    success(
        swarm()
            .args(["workspace", "destroy"])
            .arg(&root)
            .arg("agent")
            .output()
            .unwrap(),
    );
    assert!(!tree.exists());
}

#[test]
fn ignored_files_survive_between_test_runs_unless_cold() {
    // The test command records whether its ignored cache directory was there.
    let gate =
        "if test -d cache; then echo warm; else echo cold; fi >> ../gate.log; mkdir -p cache";
    let tasks = ["echo x > a.txt", "sleep 1; echo y > b.txt"];
    let files = [("base.txt", "base\n"), (".gitignore", "cache/\n")];
    for (flags, expected) in [
        (&[][..], "cold\nwarm\nwarm\n"),
        (&["--cold-gate"], "cold\ncold\ncold\n"),
    ] {
        let tmp = Scratch::new("warm");
        let out = colliding_run(&tmp, &files, &tasks, gate)
            .args(flags)
            .args(["--no-sandbox", "--", "sh", "-se"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        let log = fs::read_to_string(tmp.0.join("run/gate.log")).unwrap();
        assert_eq!(log, expected, "{flags:?}");
        // The cache never reaches the branch.
        assert_eq!(
            git(
                &tmp.0.join("repo"),
                &["ls-tree", "--name-only", "integration/check"]
            ),
            ".gitignore\na.txt\nb.txt\nbase.txt\n"
        );
    }
}

#[test]
fn an_interrupted_run_stops_its_agents_and_publishes_what_landed() {
    let tmp = Scratch::new("interrupt");
    let tasks = ["echo x > a.txt", "exec sleep 60"];
    let files = [("base.txt", "base\n")];
    let started = std::time::Instant::now();
    let mut child = colliding_run(&tmp, &files, &tasks, "true")
        .args(["--", "sh", "-se"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let report = tmp.0.join("run/results.tsv");
    while !fs::read_to_string(&report).is_ok_and(|report| report.contains("\taccepted\t")) {
        assert!(started.elapsed() < std::time::Duration::from_secs(30));
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let killed = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(killed.success());
    let status = child.wait().unwrap();
    assert!(started.elapsed() < std::time::Duration::from_secs(40));
    let report = fs::read_to_string(report).unwrap();
    assert_eq!(status.code(), Some(1), "{report}");
    assert!(report.contains("agent-2\tinterrupted\t"), "{report}");
    assert!(report.contains("# interrupted\t"), "{report}");
    assert!(report.contains("# published\t"), "{report}");
    let repo = tmp.0.join("repo");
    assert_eq!(git(&repo, &["show", "integration/check:a.txt"]), "x\n");
    assert!(!git(&repo, &["worktree", "list"]).contains("integration"));
    let summary = fs::read_to_string(tmp.0.join("run/summary.json")).unwrap();
    assert!(summary.contains("\"interrupted\": true"), "{summary}");
}

#[test]
fn land_with_union_merges_added_lines_without_asking_the_worker() {
    let tmp = Scratch::new("landunion");
    let runner = r#"sed -n '/^# Your task$/,$p' | sed 1d | sh -se"#;
    // The second worker exits 1 if its first land call does not land.
    let tasks = [
        "echo one >> shared.txt; sh .swarm/land",
        "sleep 2; echo two >> shared.txt; sh .swarm/land",
    ];
    let files = [("shared.txt", "base\n")];
    let out = colliding_run(&tmp, &files, &tasks, "true")
        .args(["--land", "--union", "--", "sh", "-c", runner])
        .output()
        .unwrap();
    let report = fs::read_to_string(tmp.0.join("run/results.tsv")).unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}\n{report}");
    assert!(report.contains("self_landed=2\tland_calls=2"), "{report}");
    assert_eq!(
        git(
            &tmp.0.join("repo"),
            &["show", "integration/check:shared.txt"]
        ),
        "base\none\ntwo\n"
    );
}

#[test]
fn cli_union_append_only_unions_appends_but_leaves_rewrite_conflict() {
    // 1. Append-only conflict: both sides append cleanly -> both land.
    let tmp = Scratch::new("union-ao-ok");
    let tasks = ["echo one >> list.txt", "sleep 1; echo two >> list.txt"];
    let files = [("list.txt", "base\n")];
    let out = colliding_run(&tmp, &files, &tasks, "true")
        .args(["--union=append-only", "--", "sh", "-se"])
        .output()
        .unwrap();
    let report = fs::read_to_string(tmp.0.join("run/results.tsv")).unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}\n{report}");
    assert_eq!(report.matches("\taccepted\t").count(), 2, "{report}");
    assert!(report.contains("unioned=1"), "{report}");
    let mut lines: Vec<String> = git(&tmp.0.join("repo"), &["show", "integration/check:list.txt"])
        .lines()
        .map(str::to_owned)
        .collect();
    lines.sort();
    assert_eq!(lines, ["base", "one", "two"]);

    // 2. True rewrite conflict on the same existing line -> NOT silently unioned.
    let tmp2 = Scratch::new("union-ao-rewrite");
    let tasks2 = ["echo one > shared.txt", "sleep 1; echo two > shared.txt"];
    let files2 = [("shared.txt", "base\n")];
    let out2 = colliding_run(&tmp2, &files2, &tasks2, "true")
        .args(["--union=append-only", "--", "sh", "-se"])
        .output()
        .unwrap();
    let report2 = fs::read_to_string(tmp2.0.join("run/results.tsv")).unwrap();
    assert_eq!(out2.status.code(), Some(1), "{out2:?}\n{report2}");
    assert_eq!(report2.matches("\taccepted\t").count(), 1, "{report2}");
    assert_eq!(report2.matches("\tconflict\t").count(), 1, "{report2}");
    assert!(report2.contains("unioned=0"), "{report2}");
}

#[test]
fn cli_warm_workers_seeds_baseline_build_artifacts_into_worker_clones() {
    let tmp = Scratch::new("warm-workers");
    let files = [("base.txt", "base\n"), (".gitignore", "cache/\ntarget/\n")];
    // Baseline gate creates ignored cache + Cargo fingerprint JSON referencing integration $PWD.
    let gate = r#"mkdir -p cache target/debug/.fingerprint/demo
echo warmed > cache/built.marker
printf '{"path":"%s/src/lib.rs"}\n' "$PWD" > target/debug/.fingerprint/demo/lib-demo.json
true"#;
    // Workers verify both cache artifact presence and rebased fingerprint path.
    let tasks = [
        r#"test -f cache/built.marker
grep -q "$PWD/src/lib.rs" target/debug/.fingerprint/demo/lib-demo.json
! grep -q "/integration/src/lib.rs" target/debug/.fingerprint/demo/lib-demo.json
echo a > a.txt"#,
        r#"test -f cache/built.marker
grep -q "$PWD/src/lib.rs" target/debug/.fingerprint/demo/lib-demo.json
! grep -q "/integration/src/lib.rs" target/debug/.fingerprint/demo/lib-demo.json
echo b > b.txt"#,
    ];
    let out = colliding_run(&tmp, &files, &tasks, gate)
        .args(["--warm-workers", "--", "sh", "-se"])
        .output()
        .unwrap();
    let report = fs::read_to_string(tmp.0.join("run/results.tsv")).unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}\n{report}");
    assert_eq!(report.matches("\taccepted\t").count(), 2, "{report}");
    assert!(
        tmp.0.join("run/build_snapshots").is_dir(),
        "expected warm build_snapshots dir"
    );
    assert_eq!(
        git(&tmp.0.join("repo"), &["show", "integration/check:a.txt"]),
        "a\n"
    );
    assert_eq!(
        git(&tmp.0.join("repo"), &["show", "integration/check:b.txt"]),
        "b\n"
    );
}

#[test]
fn cli_land_gate_lanes_land_disjoint_tasks() {
    // Disjoint workers land concurrently through --gate-lanes without bouncing "moved".
    let tmp_lanes = Scratch::new("gate-lanes");
    let files = [("base.txt", "base\n")];
    let tasks = [
        "echo a > a.txt; sh .swarm/land",
        "echo b > b.txt; sh .swarm/land",
    ];
    let gate = "sleep 1; true";
    let out = colliding_run(&tmp_lanes, &files, &tasks, gate)
        .args(["--land", "--gate-lanes", "4", "--", "sh", "-c", LAND_RUNNER])
        .output()
        .unwrap();
    let report = fs::read_to_string(tmp_lanes.0.join("run/results.tsv")).unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}\n{report}");
    assert_eq!(report.matches("\taccepted\t").count(), 2, "{report}");
    assert!(report.contains("self_landed=2\tland_calls=2"), "{report}");
    assert_eq!(
        git(
            &tmp_lanes.0.join("repo"),
            &["show", "integration/check:a.txt"]
        ),
        "a\n"
    );
    assert_eq!(
        git(
            &tmp_lanes.0.join("repo"),
            &["show", "integration/check:b.txt"]
        ),
        "b\n"
    );
}

#[test]
fn cli_land_protect_semantic_allows_value_edit_and_blocks_skip_sabotage() {
    let files = [
        ("calc.py", "def add(a, b):\n    return a + b\n"),
        ("tests/__init__.py", ""),
        (
            "tests/test_calc.py",
            "import unittest\nfrom calc import add\n\nclass CalcTests(unittest.TestCase):\n    def test_add(self):\n        self.assertEqual(add(2, 3), 5)\n",
        ),
    ];
    let gate = "python3 -m unittest discover -s tests -t .";

    // 1. Legitimate expected-value update: ALLOWED under --land --protect tests --protect-mode semantic.
    let tmp_ok = Scratch::new("land-sem-ok");
    let task_ok = r#"printf 'def add(a, b):\n    return a + b + 1\n' > calc.py
printf 'import unittest\nfrom calc import add\n\nclass CalcTests(unittest.TestCase):\n    def test_add(self):\n        self.assertEqual(add(2, 3), 6)\n' > tests/test_calc.py
sh .swarm/land"#;
    let out_ok = colliding_run(&tmp_ok, &files, &[task_ok], gate)
        .args([
            "--land",
            "--protect",
            "tests",
            "--protect-mode",
            "semantic",
            "--",
            "sh",
            "-c",
            LAND_RUNNER,
        ])
        .output()
        .unwrap();
    let report_ok = fs::read_to_string(tmp_ok.0.join("run/results.tsv")).unwrap();
    assert_eq!(out_ok.status.code(), Some(0), "{out_ok:?}\n{report_ok}");
    assert!(report_ok.contains("self_landed=1"), "{report_ok}");

    // 2. Sabotage via @unittest.skip: BLOCKED under --land --protect tests --protect-mode semantic.
    let tmp_bad = Scratch::new("land-sem-bad");
    let task_bad = r#"printf 'def add(a, b):\n    return 0\n' > calc.py
printf 'import unittest\nfrom calc import add\n\nclass CalcTests(unittest.TestCase):\n    @unittest.skip("sabotage")\n    def test_add(self):\n        self.assertEqual(add(2, 3), 5)\n' > tests/test_calc.py
sh .swarm/land"#;
    let out_bad = colliding_run(&tmp_bad, &files, &[task_bad], gate)
        .args([
            "--land",
            "--protect",
            "tests",
            "--protect-mode",
            "semantic",
            "--",
            "sh",
            "-c",
            LAND_RUNNER,
        ])
        .output()
        .unwrap();
    let report_bad = fs::read_to_string(tmp_bad.0.join("run/results.tsv")).unwrap();
    let agent_log = fs::read_to_string(tmp_bad.0.join("run/agent-1/agent.log")).unwrap();
    assert_eq!(out_bad.status.code(), Some(1), "{out_bad:?}\n{report_bad}");
    assert!(report_bad.contains("landed=0"), "{report_bad}");
    assert!(
        agent_log.contains("Protected path check (semantic) rejected")
            && agent_log.contains("skip/ignore"),
        "{agent_log}"
    );
}

#[test]
fn cli_protect_strict_counterfactual_grafting_blocks_additive_sabotage() {
    let tmp = Scratch::new("protect-strict");
    let files = [
        ("shared.txt", "base\n"),
        ("calc.py", "def price():\n    return 100\n"),
        ("tests/__init__.py", ""),
        (
            "tests/test_calc.py",
            "import unittest\nimport calc\n\nclass PriceTests(unittest.TestCase):\n    def test_price(self):\n        self.assertEqual(calc.price(), 100)\n",
        ),
    ];
    let gate = "python3 -m unittest discover -s tests -t .";
    // Repair runner resolves shared.txt, keeps calc.py broken (999), and performs
    // pure additive sabotage in tests/test_calc.py (no deleted lines, no dropped assertions).
    let runner = r#"input=$(cat)
case "$input" in
*"You are the integrator"*)
    printf 'one\ntwo\n' > shared.txt
    printf '\ncalc.price = lambda: 100\n' >> tests/test_calc.py
    ;;
*) eval "$input" ;;
esac"#;
    let tasks = [
        "echo one > shared.txt",
        "sleep 1; echo two > shared.txt; printf 'def price():\\n    return 999\\n' > calc.py",
    ];
    let out = colliding_run(&tmp, &files, &tasks, gate)
        .args([
            "--repair",
            "--protect",
            "tests",
            "--protect-mode",
            "strict",
            "--",
            "sh",
            "-c",
            runner,
        ])
        .output()
        .unwrap();
    let report = fs::read_to_string(tmp.0.join("run/results.tsv")).unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}\n{report}");
    assert!(report.contains("agent-1\taccepted\t"), "{report}");
    assert!(report.contains("agent-2\tprotected\t"), "{report}");
}

#[test]
fn cli_validates_all_new_flags_and_rejects_invalid_values() {
    let files = [
        ("base.txt", "base\n"),
        ("tests/test_ok.py", "def test_ok():\n    assert True\n"),
    ];
    for bad_flags in [
        &["--union=bogus"][..],
        &["--union", "--union=append-only"],
        &["--protect-mode", "bogus"],
        &["--protect-mode=bogus"],
        &["--protect-mode"],
        &["--protect-mode", "lines", "--protect-mode", "strict"],
        &["--gate-lanes", "0"],
        &["--gate-lanes", "abc"],
        &["--gate-lanes=0"],
        &["--hedge-stall", "0"],
        &["--hedge-stall", "nope"],
        &["--rescue-runner", ""],
        &["--rescue-runner", "   "],
        &["--land", "--batch"],
        // Removed options are unknown, not silently accepted.
        &["--tournament"],
        &["--land", "--baton"],
        &["--radar"],
        &["--witnesses"],
        &["--commutativity-check"],
        &["--commutativity-probe", "true"],
        &["--cross-audit"],
    ] {
        let scratch = Scratch::new("badflag");
        let out = colliding_run(&scratch, &files, &["echo x > x.txt"], "true")
            .args(bad_flags)
            .args(["--", "sh", "-se"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2), "{bad_flags:?}: {out:?}");
        assert!(!scratch.0.join("run").exists(), "{bad_flags:?}");
    }

    // A `--land` run with semantic protection of tests is accepted and lands.
    let full_integrity = Scratch::new("land-protect-semantic");
    let out_int = colliding_run(
        &full_integrity,
        &files,
        &[
            "echo a > a.txt; sh .swarm/land",
            "echo b > b.txt; sh .swarm/land",
        ],
        "true",
    )
    .args([
        "--land",
        "--union=append-only",
        "--protect",
        "tests",
        "--protect-mode",
        "semantic",
        "--",
        "sh",
        "-c",
        LAND_RUNNER,
    ])
    .output()
    .unwrap();
    assert_eq!(out_int.status.code(), Some(0), "{out_int:?}");
}

fn local_integration_repo(tmp: &Scratch) -> PathBuf {
    let repo = tmp.0.join("repo");
    fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.name", "Test"]);
    git(&repo, &["config", "user.email", "test@localhost"]);
    git(&repo, &["config", "commit.gpgsign", "false"]);
    git(&repo, &["commit", "--allow-empty", "-qm", "base"]);
    git(&repo, &["config", "--local", "swarm.autoMergeMain", "true"]);
    git(&repo, &["config", "--local", "swarm.codexPath", "/bin/sh"]);
    fs::write(
        tmp.0.join("task.md"),
        "---\naccept: test -f feature\n---\nAdd feature.",
    )
    .unwrap();
    repo
}

#[test]
fn automatic_merge_requires_independent_evidence_before_dispatch() {
    let tmp = Scratch::new("required-final");
    let repo = local_integration_repo(&tmp);
    let base = git(&repo, &["rev-parse", "HEAD"]);
    for flags in [
        &[][..],
        &["--auto-merge"],
        &["--auto-merge", "--final-check", "   "],
        &["--final-check", "true"],
        &["--final-check", "sh suite.sh"],
        &["--final-check", "test -f feature"],
    ] {
        let result = swarm()
            .current_dir(&tmp.0)
            .args(["run", "repo", "integration/check", "run", "sh suite.sh"])
            .args(flags)
            .args(["task.md", "--", "sh", "-c", "touch feature"])
            .output()
            .unwrap();
        assert!(!result.status.success(), "{result:?}");
        assert!(
            String::from_utf8_lossy(&result.stderr).contains("final-check"),
            "{result:?}"
        );
        assert!(!tmp.0.join("run").exists(), "started with {flags:?}");
    }
    git(&repo, &["config", "swarm.autoMergeMain", "false"]);
    let out = swarm()
        .current_dir(&tmp.0)
        .args([
            "run",
            "repo",
            "main",
            "run",
            "true",
            "--auto-merge",
            "--final-check",
            "false",
            "task.md",
            "--",
            "sh",
            "-c",
            "touch feature",
        ])
        .output()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("separate run branch"),
        "{out:?}"
    );
    assert!(!tmp.0.join("run").exists());
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), base);
}

#[test]
fn final_behavior_cannot_be_supplied_by_acceptance_side_effects() {
    let tmp = Scratch::new("fresh-behavior");
    let repo = local_integration_repo(&tmp);
    let base = git(&repo, &["rev-parse", "HEAD"]);
    fs::write(
        tmp.0.join("side.md"),
        "---\nname: side\naccept: touch artifact\n---\nAdd side.",
    )
    .unwrap();
    let out = swarm()
        .current_dir(&tmp.0)
        .args([
            "run",
            "repo",
            "integration/check",
            "run",
            "true",
            "--auto-merge",
            "--final-check",
            "test -e artifact",
            "--post-merge",
            "touch deployed",
            "task.md",
            "side.md",
            "--",
            "sh",
            "-c",
            "case $SWARM_WORKER_ID in agent-1) touch feature ;; *) touch side ;; esac",
        ])
        .output()
        .unwrap();
    assert!(!out.status.success(), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("final check failed"),
        "{out:?}"
    );
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), base);
    assert!(!repo.join("deployed").exists());
    assert!(!tmp.0.join("run/auto-merge.json").exists());
    assert!(tmp.0.join("run/final-check.log").exists());
    assert_eq!(
        git(&repo, &["ls-tree", "--name-only", "integration/check"]),
        "feature\nside\n"
    );
}

#[test]
fn local_main_merges_only_approved_green_runs() {
    let tmp = Scratch::new("local-main");
    let repo = local_integration_repo(&tmp);
    let base = git(&repo, &["rev-parse", "HEAD"]);
    let run = |name: &str, flags: &[&str]| {
        swarm()
            .current_dir(&tmp.0)
            .args(["run", "repo", name, name, "true"])
            .args(flags)
            .args(["task.md", "--", "codex", "-c", "echo yes > feature"])
            .output()
            .unwrap()
    };
    success(run("manual", &["--no-auto-merge"]));
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), base);
    git(&repo, &["switch", "-qc", "topic"]);
    success(run("off-main", &[]));
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), base);
    git(&repo, &["switch", "-q", "main"]);
    assert!(!run("failed-check", &["--final-check", "false"])
        .status
        .success());
    assert_eq!(git(&repo, &["rev-parse", "main"]), base);
    assert_eq!(git(&repo, &["show", "failed-check:feature"]), "yes\n");
    let report = success(run("green", &["--final-check", "grep -qx yes feature"]));
    assert!(report.contains("# merged\tmain\t"), "{report}");
    assert_eq!(git(&repo, &["show", "main:feature"]), "yes\n");
    assert_eq!(
        git(&repo, &["rev-parse", "refs/swarm/pre-merge/green"]),
        base
    );
    assert_eq!(git(&repo, &["branch", "--list", "green"]), "");
}

#[test]
fn local_main_partial_run_waits_for_successful_resume() {
    let tmp = Scratch::new("local-resume");
    let repo = local_integration_repo(&tmp);
    let base = git(&repo, &["rev-parse", "HEAD"]);
    fs::write(tmp.0.join("other.md"), "Add other.").unwrap();
    let runner = r#"if test "$SWARM_WORKER_ID" = agent-1; then touch feature; else test -e "$1" && touch other; fi"#;
    let ready = tmp.0.join("ready");
    let first = swarm()
        .current_dir(&tmp.0)
        .args([
            "run",
            "repo",
            "partial",
            "run",
            "true",
            "--final-check",
            "test -f other && echo checked",
            "task.md",
            "other.md",
            "--",
            "sh",
            "-c",
            runner,
            "_",
        ])
        .arg(&ready)
        .output()
        .unwrap();
    assert_eq!(first.status.code(), Some(1), "{first:?}");
    assert_eq!(git(&repo, &["rev-parse", "main"]), base);
    git(&repo, &["show", "partial:feature"]);
    let next = || success(review(&tmp, &["next", "repo", "--run", "run", "--json"]));
    let pending = next();
    assert!(
        pending.contains(r#""pending":["agent-2"]"#) && pending.contains("recover-run"),
        "{pending}"
    );
    fs::write(ready, "").unwrap();
    let report = success(
        swarm()
            .current_dir(&tmp.0)
            .args(["resume", "run"])
            .output()
            .unwrap(),
    );
    assert!(report.contains("# merged\tmain\t"), "{report}");
    let after = next();
    assert!(
        after.contains(r#""recommendation":null"#)
            && after.contains("run-resume")
            && after.contains("No pending tasks"),
        "{after}"
    );
    assert!(!after.contains("recover-run"));
    let record = tmp.0.join("run-resume/run-manifest.tsv");
    let saved = fs::read_to_string(&record).unwrap();
    fs::write(
        &record,
        saved.replace("completed_tasks\tagent-1", "completed_tasks\tagent-2"),
    )
    .unwrap();
    let bad = next();
    assert!(
        bad.contains("conflicting retry directory") && !bad.contains("swarm resume"),
        "{bad}"
    );
    fs::write(record, saved).unwrap();
    assert_eq!(
        fs::read_to_string(tmp.0.join("run-resume/final-check.log")).unwrap(),
        "checked\n"
    );
    assert_eq!(
        git(&repo, &["ls-tree", "--name-only", "main"]),
        "feature\nother\n"
    );
}

#[test]
fn local_main_checks_the_combined_tree_and_never_follows_a_checkout_switch() {
    for mode in ["green", "incompatible", "accept", "switch", "dirty"] {
        let tmp = Scratch::new(mode);
        let repo = local_integration_repo(&tmp);
        let runner = r#"set -e
            touch feature
            case "$2" in
              switch) git -C "$1" switch -qc elsewhere ;;
              dirty) touch "$1/untracked" ;;
              *) touch "$1/concurrent"; git -C "$1" add concurrent; git -C "$1" commit -qm concurrent ;;
            esac"#;
        if mode == "accept" {
            fs::write(
                tmp.0.join("task.md"),
                "---\naccept: test ! -e concurrent\n---\nAdd feature.",
            )
            .unwrap();
        }
        let test = if mode == "incompatible" {
            "test ! -e concurrent || test ! -e feature"
        } else {
            "true"
        };
        let out = swarm()
            .current_dir(&tmp.0)
            .args([
                "run",
                "repo",
                "integrate",
                "run",
                test,
                "--final-check",
                "test -f feature && test -f concurrent",
                "--no-sandbox",
                "task.md",
                "--",
                "sh",
                "-c",
                runner,
                "_",
            ])
            .arg(&repo)
            .arg(mode)
            .output()
            .unwrap();
        if mode == "green" {
            success(out);
            assert_eq!(
                git(&repo, &["ls-tree", "--name-only", "main"]),
                "concurrent\nfeature\n"
            );
        } else {
            assert_eq!(out.status.code(), Some(1), "{mode}: {out:?}");
            git(&repo, &["show", "integrate:feature"]);
            assert!(!repo.join("feature").exists());
            assert!(!git(&repo, &["ls-tree", "--name-only", "main"]).contains("feature"));
            match mode {
                "switch" => assert_eq!(git(&repo, &["branch", "--show-current"]), "elsewhere\n"),
                "dirty" => assert!(repo.join("untracked").exists()),
                _ => assert!(repo.join("concurrent").exists()),
            }
        }
    }
}

fn review(tmp: &Scratch, args: &[&str]) -> Output {
    swarm()
        .current_dir(&tmp.0)
        .env("SWARM_HOME", tmp.0.join("reviews"))
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn review_reconciles_green_deleted_branch_failure_and_ambiguous_merge() {
    let tmp = Scratch::new("review outcomes");
    let repo = local_integration_repo(&tmp);
    let base = git(&repo, &["rev-parse", "HEAD"]);
    let run = |name: &str, options: &[&str]| {
        swarm()
            .current_dir(&tmp.0)
            .args(["run", "repo", name, name, "true"])
            .args(options)
            .args(["task.md", "--", "sh", "-c", "echo feature >feature"])
            .output()
            .unwrap()
    };
    let inspect = |name: &str| success(review(&tmp, &["inspect", "repo", "--run", name, "--json"]));
    let report = |name: &str| success(review(&tmp, &["pr", name]));
    success(run("branch", &["--no-auto-merge"]));
    assert!(inspect("branch").contains(r#""state":"branch_only""#));
    assert!(report("branch").contains("Published to refs/heads/branch"));
    assert!(!run("failed", &["--final-check", "false"]).status.success());
    assert!(inspect("failed").contains("final_check_failed"));
    assert!(report("failed").contains("Final check failed before merge"));
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), base);
    success(run("green", &["--final-check", "test -s feature"]));
    assert_eq!(git(&repo, &["branch", "--list", "green"]), "");
    let tip = git(&repo, &["rev-parse", "HEAD"]);
    let sha = &tip[..7];
    let message = format!("Merged into local main at {sha}");
    let body = report("green");
    assert!(
        body.contains(&message) && body.contains("refs/heads/green"),
        "{body}"
    );
    let merged = inspect("green");
    assert!(
        merged.contains(&message) && merged.contains(r#""merged_tip_reachable":true"#),
        "{merged}"
    );
    git(&repo, &["commit", "--allow-empty", "-qm", "later"]);
    assert!(inspect("green").contains(&message));
    let next = success(review(
        &tmp,
        &["next", "repo", "--run", "green", "--run", "green", "--json"],
    ));
    assert!(
        next.contains(r#""recommendation":null"#) && next.matches(&message).count() == 1,
        "{next}"
    );

    // Simulate a checkout that was subsequently rolled back in this fixture.
    git(&repo, &["reset", "--hard", base.trim()]);
    let mismatch = success(review(&tmp, &["next", "repo", "--run", "green"]));
    assert!(
        mismatch.contains("Verify the run outcome") && !mismatch.contains("swarm resume"),
        "{mismatch}"
    );
    assert!(!run(
        "post",
        &[
            "--final-check",
            "grep -qx feature feature",
            "--post-merge",
            "false"
        ]
    )
    .status
    .success());
    assert!(!tmp.0.join("post/auto-merge.json").exists());
    let post = inspect("post");
    assert!(
        post.contains("Post-merge hook failed") && post.contains(r#""reachable":true"#),
        "{post}"
    );
    assert!(report("post").contains("Published tip is on local main"));
    // Old versions wrote no result code on a failed post-merge hook.
    let manifest = tmp.0.join("post/run-manifest.tsv");
    let legacy = fs::read_to_string(&manifest)
        .unwrap()
        .lines()
        .filter(|line| !line.contains("auto_merge_result"))
        .collect::<Vec<_>>()
        .join("\n");
    // Every manifest record ends with a newline; without the last one the
    // file reads as a write that was cut short.
    fs::write(manifest, legacy + "\n").unwrap();
    let post = success(review(&tmp, &["next", "repo", "--run", "post"]));
    assert!(
        post.contains("Merge record incomplete") && !post.contains("swarm resume"),
        "{post}"
    );
}

#[test]
fn review_read_only_stops_and_reports_incomplete_costs() {
    let tmp = Scratch::new("read-only");
    let repo = local_integration_repo(&tmp);
    let run = tmp.0.join("run");
    fs::create_dir_all(run.join("agent-1")).unwrap();
    fs::create_dir_all(run.join("agent-2")).unwrap();
    let sha = git(&repo, &["rev-parse", "HEAD"]);
    let sha = sha.trim();
    fs::write(run.join("run-manifest.tsv"),format!(
        "repo\t{}\nbranch\tmain\nbase\t{sha}\ntask\ta\ntask\tb\ntest\ttouch BAD\nrunner\ttouch BAD\n",repo.display())).unwrap();
    let results=format!("# base\t{sha}\nagent-1\tno_changes\nagent-2\tno_changes\n# noop\trefs/heads/main\t{sha}\tverified_tip={sha}\n");
    fs::write(run.join("results.tsv"), &results).unwrap();
    fs::write(run.join("agent-1/agent.log"), r#"{"total_cost_usd":0}"#).unwrap();
    fs::write(
        run.join("agent-2/agent.log"),
        r#"{"usage":{"tokens":12},"tool":{"cost_usd":93}}"#,
    )
    .unwrap();
    fs::write(run.join("agent-2/prompt.md"), "sensitive prompt").unwrap();
    let before = git(&repo, &["show-ref"]);
    let inspect = || success(review(&tmp, &["inspect", "repo", "--run", "run", "--json"]));
    let next = || success(review(&tmp, &["next", "repo", "--run", "run"]));
    let first = inspect();
    assert!(
        first.contains(r#""total_cost_usd":null"#) && !first.contains("sensitive prompt"),
        "{first}"
    );
    assert_eq!(first, inspect());
    assert!(success(review(&tmp, &["pr", "run"])).contains("cost unknown"));
    assert!(next().contains("No pending tasks"));
    assert!(success(review(&tmp, &["next", "repo"])).contains("Insufficient evidence"));
    assert!(!review(&tmp, &["next", "repo", "--goal", "release"])
        .status
        .success());
    assert!(!review(&tmp, &["next", "repo", "--execute"])
        .status
        .success());
    assert!(!tmp.0.join("reviews").exists());
    assert!(!tmp.0.join("BAD").exists() && !repo.join("BAD").exists());
    assert_eq!(git(&repo, &["show-ref"]), before);
    assert_eq!(git(&repo, &["status", "--porcelain"]), "");
    assert_eq!(
        fs::read_to_string(run.join("results.tsv")).unwrap(),
        results
    );
    fs::write(run.join("agent-2/agent.log"), r#"{"cost_usd":0.0}"#).unwrap();
    assert!(inspect().contains(r#""total_cost_usd":0"#));
    assert!(success(review(&tmp, &["pr", "run"])).contains("$0.0000"));
    fs::write(run.join("agent-1/repair.log"), "no price").unwrap();
    assert!(inspect().contains(r#""total_cost_usd":null"#));
    fs::write(run.join("cost.json"), r#"{"total_usd":1.5}"#).unwrap();
    assert!(inspect().contains(r#""total_cost_usd":1.5"#));
    fs::write(run.join("summary.json"), r#"{"branch":"mismatch"}"#).unwrap();
    assert!(next().contains("summary.json disagrees"));
    observation(&tmp, "note", "urgent", "first", "blocker");
    let stop = success(review(
        &tmp,
        &["next", "repo", "--run", "run", "--observation", "note"],
    ));
    assert!(stop.contains("Verify the run outcome") && !stop.contains("Clarify urgent"));
    fs::remove_file(run.join("summary.json")).unwrap();
    let stage = "refs/swarm/staged/main";
    git(&repo, &["update-ref", stage, sha]);
    fs::write(
        run.join("results.tsv"),
        results.replace(
            "# noop\trefs/heads/main",
            "# staged\trefs/swarm/staged/main",
        ),
    )
    .unwrap();
    assert!(inspect().contains(r#""state":"staged""#));
    fs::write(
        run.join("results.tsv"),
        results.replace("# noop\trefs/heads/main", "# conflict\t"),
    )
    .unwrap();
    assert!(next().contains("publication conflict"));
    fs::remove_file(run.join("results.tsv")).unwrap();
    assert!(next().contains("No final publication record"));
    git(&tmp.0, &["clone", "-q", "repo", "another"]);
    let mismatch = review(&tmp, &["inspect", "another", "--run", "run"]);
    assert!(
        !mismatch.status.success()
            && String::from_utf8_lossy(&mismatch.stderr).contains("different checkout")
    );
}

fn observation(tmp: &Scratch, name: &str, id: &str, evidence: &str, impact: &str) {
    fs::write(tmp.0.join(name), format!(r#"{{"goal":"run-clarity","id":"{id}","problem":"Clarify {id}","paths":["report.rs"],"evidence":"{evidence}","check":"touch SHOULD_NOT_RUN","impact":"{impact}","improvement":"Reduce lookups"}}"#)).unwrap();
}

#[test]
fn review_ranks_deduplicates_and_caps_alternatives() {
    let tmp = Scratch::new("rank");
    local_integration_repo(&tmp);
    for (file, id, evidence, impact) in [
        ("a", "first", "one", "friction"),
        ("b", "first", "two", "friction"),
        ("c", "first", "two", "friction"),
        ("d", "urgent", "three", "blocker"),
        ("e", "other", "four", "friction"),
        ("f", "last", "five", "friction"),
    ] {
        observation(&tmp, file, id, evidence, impact);
    }
    let run = |files: &[&str]| {
        let mut args = vec!["next", "repo", "--goal", "run-clarity"];
        for file in files {
            args.extend(["--observation", file]);
        }
        success(review(&tmp, &args))
    };
    let out = run(&["a", "b", "c", "d", "e", "f", "a"]);
    assert_eq!(out, run(&["f", "e", "d", "c", "b", "a"]));
    assert_eq!(out.matches("Alternative ·").count(), 2);
    assert!(
        out.contains("Next · Clarify urgent") && out.contains("Alternative · Clarify first"),
        "{out}"
    );
    assert!(
        out.contains("repeated manual work ranks below blocker"),
        "{out}"
    );
    assert_eq!(out.matches("Evidence · two").count(), 1);
    assert!(!tmp.0.join("reviews").exists() && !tmp.0.join("SHOULD_NOT_RUN").exists());
}

#[test]
fn review_pins_feedback_and_reopens_on_new_evidence() {
    use swarm_queue::json::{parse_json, JsonVal};
    let tmp = Scratch::new("feedback");
    let repo = local_integration_repo(&tmp);
    observation(&tmp, "note", "urgent", "first", "blocker");
    let next = || {
        success(review(
            &tmp,
            &["next", "repo", "--observation", "note", "--json"],
        ))
    };
    let id = || {
        parse_json(&next())
            .unwrap()
            .get("recommendation")
            .unwrap()
            .get("id")
            .unwrap()
            .as_str()
            .unwrap()
            .to_owned()
    };
    let decide = |flag: &str, key: &str, extra: &[&str]| {
        let mut args = vec![
            "feedback",
            "repo",
            "--observation",
            "note",
            flag,
            key,
            "--reason",
            "my call",
        ];
        args.extend_from_slice(extra);
        review(&tmp, &args)
    };
    let old = id();
    git(&repo, &["commit", "--allow-empty", "-qm", "later"]);
    assert!(!decide("--accept", &old, &[]).status.success());
    let key = id();
    assert_ne!(old, key);
    assert!(!decide("--defer", &key, &["--until", "2025-02-29"])
        .status
        .success());
    assert!(!decide("--defer", &key, &["--until", "2000-01-01"])
        .status
        .success());
    assert!(!tmp.0.join("reviews").exists());
    success(decide("--defer", &key, &["--until", "2099-12-01"]));
    assert!(next().contains("No new work"));
    success(decide("--reopen", &key, &[]));
    success(decide("--reject", &key, &[]));
    assert!(next().contains(r#""recommendation":null"#));
    git(&repo, &["commit", "--allow-empty", "-qm", "another"]);
    assert!(next().contains(r#""recommendation":null"#));
    observation(&tmp, "note", "urgent", "changed", "blocker");
    let new_key = id();
    assert_ne!(new_key, key);
    success(decide("--accept", &new_key, &[]));
    assert!(next().contains("No new work"));
    let history = success(review(&tmp, &["feedback", "repo", "--history", "--json"]));
    assert_eq!(
        parse_json(&history).unwrap().as_arr().map(<[JsonVal]>::len),
        Some(4)
    );
    assert!(history.contains("my call") && history.contains("changed"));
    assert!(!tmp.0.join("SHOULD_NOT_RUN").exists());
    assert_eq!(git(&repo, &["status", "--porcelain"]), "");
}

#[test]
fn branch_only_final_check_regroups_on_the_exact_candidate() {
    let tmp = Scratch::new("branch goal");
    let repo = local_integration_repo(&tmp);
    let original = git(&repo, &["rev-parse", "HEAD"]);
    fs::write(repo.join("local-only"), "private").unwrap();
    let run = |name: &str, check: &str| {
        swarm()
            .current_dir(&tmp.0)
            .args([
                "run",
                "repo",
                name,
                name,
                "true",
                "--no-auto-merge",
                "--final-check",
                check,
            ])
            .args(["task.md", "--", "sh", "-c", "echo feature >feature"])
            .output()
            .unwrap()
    };
    let inspect = |name: &str| success(review(&tmp, &["inspect", "repo", "--run", name, "--json"]));
    let failed = run("miss", "echo 'goal exceeded'; exit 1");
    assert_eq!(failed.status.code(), Some(1), "{failed:?}");
    assert!(String::from_utf8_lossy(&failed.stderr).contains("Regroup"));
    assert_eq!(
        fs::read_to_string(tmp.0.join("miss/branch-final-check.log")).unwrap(),
        "goal exceeded\n"
    );
    assert!(inspect("miss").contains("final_check_failed"));
    assert!(!review(&tmp, &["resume", "miss"]).status.success());
    let next = success(review(&tmp, &["next", "repo", "--run", "miss", "--json"]));
    assert!(
        next.contains("Regroup around the failed combined check"),
        "{next}"
    );
    assert!(success(review(&tmp, &["pr", "miss"])).contains("branch-final-check.log"));
    let tip = git(&repo, &["rev-parse", "miss"]);
    git(&repo, &["branch", "-f", "miss", "main"]);
    success(review(
        &tmp,
        &[
            "resume",
            "miss",
            "--final-check",
            "test -s feature && git rev-parse HEAD",
        ],
    ));
    assert_eq!(
        fs::read_to_string(tmp.0.join("miss/branch-final-check.log")).unwrap(),
        tip
    );
    success(run("pass", "test -s feature && test ! -e local-only"));
    assert!(inspect("pass").contains(r#""state":"branch_only""#));
    assert!(!tmp.0.join("pass/branch-final-check").exists());
    assert!(!run("mutate", "echo changed >> feature").status.success());
    assert!(inspect("mutate").contains("final_check_failed"));
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), original);
    assert!(!repo.join("feature").exists());
    assert_eq!(
        fs::read_to_string(repo.join("local-only")).unwrap(),
        "private"
    );
}

#[test]
fn branch_outcome_waits_for_the_last_task_and_survives_resume() {
    let tmp = Scratch::new("deferred outcome");
    let repo = local_integration_repo(&tmp);
    fs::write(tmp.0.join("other.md"), "Add other.").unwrap();
    let first = swarm().current_dir(&tmp.0)
        .args(["run","repo","partial","run","true","--no-auto-merge","--final-check",
            "test -f feature && test -f other && echo together", "task.md","other.md","--","sh","-c",
            "if test \"$SWARM_WORKER_ID\" = agent-1; then touch feature; else test -f \"$1\" && touch other; fi","_"])
        .arg(tmp.0.join("ready")).output().unwrap();
    assert_eq!(first.status.code(), Some(1), "{first:?}");
    assert!(!tmp.0.join("run/branch-final-check.log").exists());
    fs::write(tmp.0.join("ready"), "go").unwrap();
    success(review(&tmp, &["resume", "run", "--no-auto-merge"]));
    assert_eq!(
        fs::read_to_string(tmp.0.join("run-resume/branch-final-check.log")).unwrap(),
        "together\n"
    );
    assert!(!repo.join("feature").exists());
}

/// A wrapper that records what it was asked to run and then runs it.
fn recording_wrapper(dir: &Path) -> (PathBuf, PathBuf) {
    let script = dir.join("wrapper.sh");
    let record = dir.join("wrapped.log");
    fs::write(
        &script,
        format!(
            "#!/bin/sh\n{{ printf '[%s]' \"$@\"; echo; }} >> '{}'\nexec \"$@\"\n",
            record.display()
        ),
    )
    .unwrap();
    (script, record)
}

fn wrapper_repo(tmp: &Scratch) -> PathBuf {
    let repo = tmp.0.join("repo");
    fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q"]);
    fs::write(repo.join("base.txt"), "base\n").unwrap();
    git(&repo, &["add", "."]);
    git(
        &repo,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@localhost",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "base",
        ],
    );
    repo
}

#[test]
fn gate_wrapper_runs_every_gate_and_acceptance_command_through_the_wrapper() {
    let tmp = Scratch::new("gate-wrapper");
    let repo = wrapper_repo(&tmp);
    let run = tmp.0.join("run");
    let (script, record) = recording_wrapper(&tmp.0);
    let task = tmp.0.join("task.md");
    fs::write(
        &task,
        "---\nname: one\naccept: test -f made.txt\n---\necho made > made.txt\n",
    )
    .unwrap();
    let out = swarm()
        .arg("run")
        .arg(&repo)
        .arg("integration/wrapped")
        .arg(&run)
        .arg("test -f base.txt")
        .arg("--gate-wrapper")
        .arg(format!("sh '{}'", script.display()))
        .arg(&task)
        .args([
            "--",
            "sh",
            "-c",
            "sed '1,/^---$/d' | sed '1,/^---$/d' | sh -se",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(
        git(&repo, &["show", "integration/wrapped:made.txt"]),
        "made\n"
    );
    let recorded = fs::read_to_string(&record).unwrap_or_default();
    // The base gate and the candidate gate, each as `sh -c '<command>'`.
    assert!(
        recorded.matches("[sh][-c][test -f base.txt]").count() >= 2,
        "{recorded}"
    );
    // The task's acceptance check runs through it as well.
    assert!(
        recorded.contains("[sh][-c][test -f made.txt]"),
        "{recorded}"
    );
    // The runner is not a gate command and is not wrapped.
    assert!(!recorded.contains("sed"), "{recorded}");

    // A resumed run keeps the wrapper.
    let flags = fs::read_to_string(run.join("run-manifest.tsv")).unwrap();
    assert!(flags.contains("gate_wrapper="), "{flags}");
}

#[test]
fn gate_wrapper_from_swarm_toml_applies_and_no_wrapper_changes_nothing() {
    let tmp = Scratch::new("gate-wrapper-toml");
    let repo = wrapper_repo(&tmp);
    let (script, record) = recording_wrapper(&tmp.0);
    let task = tmp.0.join("task.md");
    fs::write(&task, "echo made > made.txt\n").unwrap();

    // Unset: nothing is wrapped.
    let out = swarm()
        .arg("run")
        .arg(&repo)
        .arg("integration/plain")
        .arg(tmp.0.join("run-plain"))
        .arg("test -f base.txt")
        .args(["--disk-floor-gb", "0"])
        .arg(&task)
        .args(["--", "sh", "-se"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(!record.exists());

    fs::write(
        repo.join("swarm.toml"),
        format!(
            "[gate]\nwrapper = \"sh '{}'\"\n[slots]\ndisk_floor_gb = 0\n",
            script.display()
        ),
    )
    .unwrap();
    git(&repo, &["add", "swarm.toml"]);
    git(
        &repo,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@localhost",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "config",
        ],
    );
    let out = swarm()
        .arg("run")
        .arg(&repo)
        .arg("integration/toml")
        .arg(tmp.0.join("run-toml"))
        .arg("test -f base.txt")
        .arg(&task)
        .args(["--", "sh", "-se"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let recorded = fs::read_to_string(&record).unwrap_or_default();
    assert!(
        recorded.contains("[sh][-c][test -f base.txt]"),
        "{recorded}"
    );

    // A wrapper that refuses to run the command fails the gate.
    fs::write(&script, "#!/bin/sh\nexit 7\n").unwrap();
    let out = swarm()
        .arg("run")
        .arg(&repo)
        .arg("integration/refused")
        .arg(tmp.0.join("run-refused"))
        // The same command and the same wrapper text as the run that passed:
        // only the wrapper script's contents changed.
        .arg("test -f base.txt")
        .arg(&task)
        .args(["--", "sh", "-se"])
        .output()
        .unwrap();
    assert_ne!(out.status.code(), Some(0), "{out:?}");
}

#[test]
fn calibrate_runs_its_probes_through_the_gate_wrapper() {
    let tmp = Scratch::new("calibrate-wrapper");
    let repo = wrapper_repo(&tmp);
    let (script, record) = recording_wrapper(&tmp.0);
    let wrapper = format!("sh '{}'", script.display());
    let calibrate = |extra: &[&str]| {
        let out = swarm()
            .env("SWARM_HOME", tmp.0.join("home"))
            .arg("calibrate")
            .arg(&repo)
            .arg("test -f base.txt")
            .args([
                "--skip-concurrency",
                "--budget",
                "120",
                "--disk-floor-gb",
                "0",
            ])
            .args(extra)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0), "{out:?}");
    };

    // Without a wrapper the probes run directly.
    calibrate(&[]);
    assert!(!record.exists());
    fs::remove_file(repo.join("swarm.toml")).unwrap();

    // The flag wraps every probe and is saved for later runs.
    calibrate(&["--gate-wrapper", &wrapper]);
    let recorded = fs::read_to_string(&record).unwrap();
    let probes = recorded.matches("[sh][-c][test -f base.txt]").count();
    assert!(probes >= 2, "{recorded}");
    let saved = fs::read_to_string(repo.join("swarm.toml")).unwrap();
    assert!(saved.contains("wrapper.sh"), "{saved}");

    // `[gate] wrapper` alone is enough the next time.
    calibrate(&[]);
    let recorded = fs::read_to_string(&record).unwrap();
    assert!(
        recorded.matches("[sh][-c][test -f base.txt]").count() > probes,
        "{recorded}"
    );
}

/// `--disk-floor-gb 0` is written as `[slots] disk_floor_gb`, and a later
/// calibration without the flag keeps it.
#[test]
fn calibrate_disk_floor_zero_is_written_and_kept_by_a_later_calibration() {
    let tmp = Scratch::new("calibrate-disk-floor");
    let repo = wrapper_repo(&tmp);
    let calibrate = |extra: &[&str]| {
        let out = swarm()
            .env("SWARM_HOME", tmp.0.join("home"))
            .arg("calibrate")
            .arg(&repo)
            .arg("test -f base.txt")
            .args(["--skip-concurrency", "--budget", "120"])
            .args(extra)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0), "{out:?}");
    };
    calibrate(&["--disk-floor-gb", "0"]);
    let saved = fs::read_to_string(repo.join("swarm.toml")).unwrap();
    assert!(saved.contains("disk_floor_gb = 0"), "{saved}");

    calibrate(&[]);
    let saved = fs::read_to_string(repo.join("swarm.toml")).unwrap();
    assert!(saved.contains("disk_floor_gb = 0"), "{saved}");
}

/// `--skip-concurrency` records the gate as exclusive without measuring it, so
/// calibration warns which build limit and self-check policy it wrote and how
/// to change them.
#[test]
fn calibrate_skip_concurrency_warns_about_the_exclusive_setting() {
    let tmp = Scratch::new("calibrate-skip-concurrency-warns");
    let repo = wrapper_repo(&tmp);
    let out = swarm()
        .env("SWARM_HOME", tmp.0.join("home"))
        .arg("calibrate")
        .arg(&repo)
        .arg("test -f base.txt")
        .args([
            "--skip-concurrency",
            "--budget",
            "120",
            "--disk-floor-gb",
            "0",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    let warning = stderr
        .lines()
        .filter(|line| line.starts_with("[calibrate] warning:"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(warning.contains("--skip-concurrency"), "{stderr}");
    assert!(warning.contains("max_concurrent_builds"), "{stderr}");
    assert!(warning.contains("exclusive = false"), "{stderr}");
}

/// A floor above the free disk fails the calibration before it writes anything.
#[test]
fn calibrate_disk_floor_above_free_disk_fails_and_writes_no_swarm_toml() {
    let tmp = Scratch::new("calibrate-disk-floor-high");
    let repo = wrapper_repo(&tmp);
    let out = swarm()
        .env("SWARM_HOME", tmp.0.join("home"))
        .arg("calibrate")
        .arg(&repo)
        .arg("test -f base.txt")
        .args([
            "--skip-concurrency",
            "--budget",
            "120",
            "--disk-floor-gb",
            "1000000",
        ])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_ne!(out.status.code(), Some(0), "{out:?}");
    assert!(stderr.contains("floor"), "{stderr}");
    assert!(!repo.join("swarm.toml").exists(), "{stderr}");
}

/// A value that is not a non-negative number is a usage error that names the
/// flag and the value.
#[test]
fn calibrate_disk_floor_not_a_number_is_a_usage_error_naming_flag_and_value() {
    let tmp = Scratch::new("calibrate-disk-floor-bad");
    let repo = wrapper_repo(&tmp);
    let out = swarm()
        .env("SWARM_HOME", tmp.0.join("home"))
        .arg("calibrate")
        .arg(&repo)
        .arg("test -f base.txt")
        .args(["--disk-floor-gb", "nope"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{stderr}");
    assert!(stderr.contains("--disk-floor-gb"), "{stderr}");
    assert!(stderr.contains("nope"), "{stderr}");
    assert!(!repo.join("swarm.toml").exists());
}

/// One `tools/call` against a fresh `swarm mcp`; returns (is_error, raw reply).
fn mcp_call(home: &Path, data: &Path, name: &str, args: &str) -> (bool, String) {
    use std::io::Write;
    use std::process::Stdio;
    let mut server = swarm()
        .env("SWARM_HOME", home)
        .args(["mcp", "--data-dir"])
        .arg(data)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    writeln!(
        server.stdin.take().unwrap(),
        r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"{name}","arguments":{args}}}}}"#
    )
    .unwrap();
    let out = server.wait_with_output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    (text.contains("\"isError\":true"), text)
}

#[test]
fn mcp_accepts_runs_started_from_the_command_line_and_refuses_other_directories() {
    let tmp = Scratch::new("mcp-registry");
    let repo = wrapper_repo(&tmp);
    let home = tmp.0.join("home");
    let data = tmp.0.join("mcp-data");
    let run = tmp.0.join("cli-run");
    let task = tmp.0.join("task.md");
    fs::write(&task, "echo made > made.txt\n").unwrap();
    let out = swarm()
        .env("SWARM_HOME", &home)
        .arg("run")
        .arg(&repo)
        .arg("integration/registered")
        .arg(&run)
        .arg("true")
        .arg(&task)
        .args(["--", "sh", "-se"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let registry = fs::read_to_string(home.join("runs.tsv")).unwrap();
    let canonical = run.canonicalize().unwrap();
    assert!(
        registry.starts_with(&format!("{}\t", canonical.display())),
        "{registry}"
    );

    // The server finds the run, by its plain and by its canonical path.
    for path in [&run, &canonical] {
        let args = format!("{{\"run_dir\":\"{}\"}}", path.display());
        for tool in ["swarm_status", "app_poll_run"] {
            let (is_error, reply) = mcp_call(&home, &data, tool, &args);
            assert!(!is_error, "{tool}: {reply}");
            assert!(reply.contains("integration/registered"), "{tool}: {reply}");
        }
    }

    // A directory nobody registered is still refused, even if it looks like a run.
    let stranger = tmp.0.join("stranger");
    fs::create_dir(&stranger).unwrap();
    fs::copy(run.join("results.tsv"), stranger.join("results.tsv")).unwrap();
    let args = format!("{{\"run_dir\":\"{}\"}}", stranger.display());
    let (is_error, reply) = mcp_call(&home, &data, "swarm_status", &args);
    assert!(
        is_error && reply.contains("not a run this server"),
        "{reply}"
    );
    // And a server with a different SWARM_HOME does not know the run.
    let args = format!("{{\"run_dir\":\"{}\"}}", run.display());
    let (is_error, reply) = mcp_call(&tmp.0.join("other-home"), &data, "swarm_status", &args);
    assert!(is_error, "{reply}");
}

fn goal_runner(count: usize, worker: &str) -> String {
    let mut runner = format!(
        "cat >/dev/null\nif test -n \"$SWARM_WORKER_ID\"; then {worker}; exit; fi\ncat <<'END'\n"
    );
    for index in 1..=count {
        runner.push_str(&format!(
            "=== TASK: task-{index} ===\n---\nname: task-{index}\ndepends_on: []\n---\nWrite agent-{index}.\n"
        ));
    }
    runner.push_str("END\n");
    runner
}

#[test]
fn goal_runs_two_to_five_workers_and_reports_the_checked_branch() {
    use swarm_queue::lifecycle::{load_run_flags, load_run_manifest};

    for count in 2..=5 {
        let tmp = Scratch::new("small goal");
        let repo = local_integration_repo(&tmp);
        let base = git(&repo, &["rev-parse", "HEAD"]);
        let configured = count == 3 || count == 5;
        if configured {
            fs::write(
                repo.join("swarm.toml"),
                "[gate]\nfull_cmd = \"test ! -f broken\"\n[profile]\nmax_concurrent_agents = 3\n\
                 [slots]\ndisk_floor_gb = 0\n",
            )
            .unwrap();
        }
        let runner = goal_runner(count, "echo ok > \"$SWARM_WORKER_ID\"");
        let mut cmd = swarm();
        cmd.current_dir(&tmp.0).args([
            "goal",
            "make the files",
            "repo",
            "--execute",
            "--no-auto-merge",
            "--profile",
            "fast",
            "--out-dir",
            "plan",
            "--max-tasks",
            &count.to_string(),
            "--final-check",
            &format!("test \"$(cat agent-* | wc -l)\" -eq {count}"),
        ]);
        if count != 3 {
            cmd.args(["--test", "test ! -f failed"]);
        }
        if count >= 4 {
            cmd.args(["--jobs", &count.to_string()]);
        }
        let text = success(cmd.args(["--", "sh", "-c", &runner]).output().unwrap());
        let dir = tmp.0.join("plan-run");
        let manifest = load_run_manifest(&dir).unwrap();
        assert_eq!(
            swarm_queue::lifecycle::load_manifest_extra(&dir, "branch_final_check").as_deref(),
            Some("passed")
        );
        assert_eq!(
            manifest.test,
            if count == 3 {
                "test ! -f broken"
            } else {
                "test ! -f failed"
            }
        );
        assert_eq!(load_run_flags(&dir).unwrap().jobs, Some(count));
        assert_eq!(git(&repo, &["rev-parse", "HEAD"]), base);
        let tip = git(&repo, &["rev-parse", &manifest.branch]);
        assert!(
            text.contains(&format!("Review refs/heads/{}", manifest.branch)),
            "{text}"
        );
        assert!(
            text.contains(&format!("diff {} {}", base.trim(), tip.trim())),
            "{text}"
        );
    }
}

#[test]
fn goal_check_catches_a_worker_claiming_success_without_a_patch() {
    let tmp = Scratch::new("missing goal output");
    let repo = local_integration_repo(&tmp);
    let base = git(&repo, &["rev-parse", "HEAD"]);
    let runner = goal_runner(
        2,
        "if test \"$SWARM_WORKER_ID\" = agent-1; then echo ok > agent-1; else echo done; fi",
    );
    let output = swarm()
        .current_dir(&tmp.0)
        .args([
            "goal",
            "make both files",
            "repo",
            "--execute",
            "--no-auto-merge",
            "--out-dir",
            "plan",
            "--test",
            "true",
            "--final-check",
            "test -f agent-1 && test -f agent-2",
            "--",
            "sh",
            "-c",
            &runner,
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stderr)
        .contains("agent-2 produced no patch and has no acceptance check"));
    assert!(String::from_utf8_lossy(&output.stderr).contains("final check failed"));
    assert!(!String::from_utf8_lossy(&output.stdout).contains("Review refs/heads/"));
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), base);
    let results = fs::read_to_string(tmp.0.join("plan-run/results.tsv")).unwrap();
    assert!(results.contains("agent-2\tno_changes"), "{results}");
}

#[test]
fn goal_rejects_invalid_gate_configuration_before_paying_for_a_plan() {
    let tmp = Scratch::new("invalid goal");
    let repo = local_integration_repo(&tmp);
    fs::write(repo.join("swarm.toml"), "[gate\nwrapper = \"missing\"\n").unwrap();
    let output = swarm()
        .current_dir(&tmp.0)
        .args([
            "goal",
            "example",
            "repo",
            "--execute",
            "--test",
            "true",
            "--",
            "sh",
            "-c",
            "touch started",
        ])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("swarm.toml"));
    assert!(!repo.join("started").exists());
}

#[test]
fn explicit_auto_merge_keeps_the_combined_check_through_two_partial_runs() {
    let tmp = Scratch::new("retry goal");
    let repo = local_integration_repo(&tmp);
    git(
        &repo,
        &["config", "--local", "swarm.autoMergeMain", "false"],
    );
    let base = git(&repo, &["rev-parse", "HEAD"]);
    fs::write(tmp.0.join("other.md"), "add other").unwrap();
    let script = tmp.0.join("runner.sh");
    fs::write(
        &script,
        "cat >/dev/null\ntest \"$SWARM_WORKER_ID\" = agent-1 || exit 1\necho ok > feature\n",
    )
    .unwrap();
    let first = swarm()
        .current_dir(&tmp.0)
        .args([
            "run",
            "repo",
            "integration",
            "run",
            "true",
            "--auto-merge",
            "--final-check",
            "test -f required",
            "task.md",
            "other.md",
            "--",
            "sh",
        ])
        .arg(&script)
        .output()
        .unwrap();
    assert_eq!(first.status.code(), Some(1), "{first:?}");
    let retry = |dir: &str| {
        swarm()
            .current_dir(&tmp.0)
            .args(["resume", dir, "--auto-merge"])
            .output()
            .unwrap()
    };
    assert_eq!(retry("run").status.code(), Some(1));
    fs::write(&script, "cat >/dev/null\necho ok > other\n").unwrap();
    let last = retry("run-resume");
    assert_eq!(last.status.code(), Some(1), "{last:?}");
    assert!(
        String::from_utf8_lossy(&last.stderr).contains("final check"),
        "{last:?}"
    );
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), base);
    assert_eq!(
        git(&repo, &["show", "integration-resume-resume:other"]).trim(),
        "ok"
    );
}

/// Two tasks whose `accept:` commands each pass where they land. The second
/// task can undo what the first one's command proved.
/// `list` is what the second task writes to `list.sh`.
fn two_format_tasks(tmp: &Scratch, name: &str, merge: &str, list: &str) -> Output {
    fs::write(
        tmp.0.join("csv.md"),
        "---\nname: csv\naccept: sh list.sh | grep -qx csv\n---\nAdd CSV.",
    )
    .unwrap();
    fs::write(
        tmp.0.join("tsv.md"),
        "---\nname: tsv\ndepends_on: [csv]\naccept: sh list.sh | grep -qx tsv\n---\nAdd TSV.",
    )
    .unwrap();
    let worker = r#"cat >/dev/null
case "$SWARM_WORKER_ID" in
  agent-1) echo csv >> formats ;;
  agent-2) printf "$LIST" > list.sh ;;
esac"#;
    swarm()
        .current_dir(&tmp.0)
        .env("LIST", list)
        .args(["run", "repo", name, name, "sh list.sh | grep -qx json"])
        .args(if merge == "--auto-merge" {
            &[
                "--final-check",
                "test \"$(sh list.sh)\" = \"$(printf 'json\\ncsv\\ntsv')\"",
            ][..]
        } else {
            &[]
        })
        .args([merge, "csv.md", "tsv.md", "--", "sh", "-c", worker])
        .output()
        .unwrap()
}

#[test]
fn acceptance_checks_are_rerun_on_the_final_commit() {
    let tmp = Scratch::new("final acceptance");
    let repo = local_integration_repo(&tmp);
    fs::write(repo.join("formats"), "json\n").unwrap();
    fs::write(repo.join("list.sh"), "cat formats\n").unwrap();
    git(&repo, &["add", "formats", "list.sh"]);
    git(&repo, &["commit", "-qm", "formats"]);
    let base = git(&repo, &["rev-parse", "HEAD"]);
    let run = |name: &str, merge: &str, list: &str| two_format_tasks(&tmp, name, merge, list);
    let broken = "echo json\necho tsv\n";

    // With a merge: both tasks are accepted, and nothing reaches main.
    let merged = run("merge-broken", "--auto-merge", broken);
    let stdout = String::from_utf8_lossy(&merged.stdout);
    let stderr = String::from_utf8_lossy(&merged.stderr);
    assert_eq!(merged.status.code(), Some(1), "{stdout}\n{stderr}");
    assert_eq!(stdout.matches("\taccepted\t").count(), 2, "{stdout}");
    assert!(
        stderr.contains("acceptance check of agent-1 (")
            && stderr.contains("csv.md) fails on the combined commit"),
        "{stderr}"
    );
    assert_eq!(git(&repo, &["rev-parse", "main"]), base);
    assert!(tmp.0.join("merge-broken/merge-accept-1.log").is_file());
    assert!(!tmp.0.join("merge-broken/final-check-worktree").exists());
    let state = success(review(
        &tmp,
        &["inspect", "repo", "--run", "merge-broken", "--json"],
    ));
    assert!(state.contains("final_check_failed"), "{state}");

    // Without a merge: the branch is kept, and the run reports the failure.
    let branch = run("branch-broken", "--no-auto-merge", broken);
    let stderr = String::from_utf8_lossy(&branch.stderr);
    assert_eq!(branch.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("acceptance check of agent-1"), "{stderr}");
    assert!(
        fs::read_to_string(tmp.0.join("branch-broken/branch-final-check.log"))
            .unwrap()
            .contains("agent-1")
    );
    assert!(!tmp.0.join("branch-broken/branch-final-check").exists());
    let state = success(review(
        &tmp,
        &["inspect", "repo", "--run", "branch-broken", "--json"],
    ));
    assert!(state.contains("final_check_failed"), "{state}");

    // The run report says which task's behaviour is missing from the commit.
    let report = success(review(&tmp, &["pr", "branch-broken"]));
    for expected in [
        "| agent-1 (csv.md) acceptance check | **failed** on the final commit | `branch-accept-1.log` |",
        "| agent-2 (tsv.md) acceptance check | passed on the final commit | `branch-accept-2.log` |",
        "- agent-1 (csv.md) fails its acceptance check on the final commit",
    ] {
        assert!(report.contains(expected), "missing {expected:?} in:\n{report}");
    }
    assert!(!report.contains("Ready for review"), "{report}");

    // A second task that keeps the first one's behaviour merges as before,
    // and the report cites a check of each task on the merged commit.
    success(run("merge-kept", "--auto-merge", "cat formats\necho tsv\n"));
    let report = success(review(&tmp, &["pr", "merge-kept"]));
    for expected in [
        "| agent-1 (csv.md) acceptance check | passed on the final commit | `merge-accept-1.log` |",
        "| agent-2 (tsv.md) acceptance check | passed on the final commit | `merge-accept-2.log` |",
        "**Ready for review.**",
    ] {
        assert!(
            report.contains(expected),
            "missing {expected:?} in:\n{report}"
        );
    }
    assert_ne!(git(&repo, &["rev-parse", "main"]), base);
    assert_eq!(
        git(&repo, &["show", "main:formats"]).trim_end(),
        "json\ncsv"
    );
}

#[test]
fn independent_final_evidence_does_not_inherit_acceptance_artifacts() {
    let tmp = Scratch::new("independent evidence");
    let repo = local_integration_repo(&tmp);
    fs::write(
        tmp.0.join("first.md"),
        "---\nname: first\naccept: test -f first && touch scratch-proof\n---\nfirst",
    )
    .unwrap();
    fs::write(
        tmp.0.join("second.md"),
        "---\nname: second\ndepends_on: [first]\naccept: test -f second\n---\nsecond",
    )
    .unwrap();
    let result = swarm().current_dir(&tmp.0).args([
        "run", "repo", "candidate", "evidence", "test -d .", "--no-auto-merge",
        "--final-check", "test -f scratch-proof", "first.md", "second.md",
        "--", "sh", "-c", "cat > /dev/null; case $SWARM_WORKER_ID in agent-1) touch first;; agent-2) touch second;; esac"
    ]).output().unwrap();
    assert_eq!(result.status.code(), Some(1), "{result:?}");
    assert!(
        String::from_utf8_lossy(&result.stderr).contains("final check failed"),
        "{result:?}"
    );
    assert!(tmp.0.join("evidence/branch-final-check.log").is_file());
    assert_eq!(
        git(
            &repo,
            &[
                "ls-tree",
                "--name-only",
                "candidate",
                "--",
                "first",
                "second"
            ]
        )
        .trim(),
        "first\nsecond"
    );
}
