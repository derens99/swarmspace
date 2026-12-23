//! What the run loop records when landings interact: a train landing, a
//! worker that lands outside the gate lanes, riders of one gate train that
//! conflict or race each other, a hedged task whose rescue fails, and work
//! that full verification removes again. Real temp git repos, `sh` agents.
#![cfg(unix)]

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use swarm_queue::config::SwarmConfig;
use swarm_queue::process::git_command;
use swarm_queue::{control, run_with_context, RunContext, RunOptions};

use super::in_isolated_home;

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        static NONCE: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "swarm-landing-{label}-{}-{}",
            std::process::id(),
            NONCE.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir.canonicalize().unwrap())
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn git_ok(repo: &Path, args: &[&str]) -> String {
    let out = git_command(repo).args(args).output().expect("spawn git");
    assert!(
        out.status.success(),
        "git {args:?} failed in {}: {}",
        repo.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn init_repo(root: &Path) -> PathBuf {
    let repo = root.join("repo");
    fs::create_dir_all(&repo).unwrap();
    git_ok(&repo, &["init", "--quiet", "-b", "main"]);
    git_ok(&repo, &["config", "user.name", "Swarm Test"]);
    git_ok(&repo, &["config", "user.email", "test@localhost"]);
    git_ok(&repo, &["config", "commit.gpgsign", "false"]);
    fs::write(repo.join("base.txt"), "ok\n").unwrap();
    git_ok(&repo, &["add", "--all"]);
    git_ok(&repo, &["commit", "--quiet", "-m", "initial"]);
    repo
}

fn task(root: &Path, name: &str, body: &str) -> String {
    let path = root.join(name);
    fs::write(&path, body).unwrap();
    path.display().to_string()
}

fn sh_runner() -> Vec<String> {
    vec!["sh".to_owned()]
}

/// `agent -> outcome` from `results.tsv`.
fn outcomes(run_dir: &Path) -> BTreeMap<String, String> {
    fs::read_to_string(run_dir.join("results.tsv"))
        .unwrap()
        .lines()
        .skip(1)
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| {
            let mut fields = line.split('\t');
            Some((fields.next()?.to_owned(), fields.next()?.to_owned()))
        })
        .collect()
}

fn branch_files(repo: &Path, branch: &str) -> String {
    git_ok(repo, &["ls-tree", "-r", "--name-only", branch])
}

/// A gate time that makes a finished submission wait for co-riders while
/// another worker is still running: about `0.05 * warm_s` seconds.
fn slow_gate_config(warm_s: f64) -> SwarmConfig {
    let mut config = SwarmConfig::default();
    config.calibration.warm_s = warm_s;
    config.profile.train_max_batch = 8;
    config
}

fn wait_for_worker(run_dir: &Path, agent: &str) {
    let started = Instant::now();
    while control::read_worker_pid(&run_dir.join(agent)).is_none() {
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "{agent} never started"
        );
        thread::sleep(Duration::from_millis(20));
    }
}

/// Each train submission must be recorded with its own changed files.
#[test]
fn every_submission_a_train_lands_is_recorded_as_landed() {
    if !in_isolated_home() {
        return;
    }
    let root = TempDir::new("train-record");
    let repo = init_repo(root.path());
    let tasks = vec![
        task(root.path(), "one.sh", "echo one > one.txt\n"),
        task(root.path(), "two.sh", "echo two > two.txt\n"),
    ];
    let run_dir = root.path().join("run");
    let runner = sh_runner();
    let ok = run_with_context(
        RunOptions {
            repo: &repo,
            branch: "integration/train-record",
            directory: &run_dir,
            test: "test -f base.txt",
            train: true,
            tasks: &tasks,
            runner: &runner,
            ..RunOptions::default()
        },
        &RunContext::isolated(true),
    )
    .expect("train run");
    let rows = outcomes(&run_dir);
    assert!(ok, "{rows:?}");

    let events = fs::read_to_string(run_dir.join("events.jsonl")).unwrap();
    for (agent, file) in [("agent-1", "one.txt"), ("agent-2", "two.txt")] {
        let landed: Vec<&str> = events
            .lines()
            .filter(|line| {
                line.contains("\"event\":\"block_landed\"")
                    && line.contains(&format!("\"agent\":\"{agent}\""))
            })
            .collect();
        assert_eq!(landed.len(), 1, "one block_landed for {agent}:\n{events}");
        assert!(landed[0].contains(file), "{}", landed[0]);
        let other = if file == "one.txt" {
            "two.txt"
        } else {
            "one.txt"
        };
        assert!(!landed[0].contains(other), "{}", landed[0]);
    }
}

/// With more than one gate lane, a worker that finished without running
/// `.swarm/land` was integrated without giving the new tip a ledger version.
/// Every later `.swarm/land` was then answered "moved" until it gave up.
#[test]
fn a_worker_can_land_itself_after_another_landed_without_a_gate_lane() {
    if !in_isolated_home() {
        return;
    }
    let root = TempDir::new("lane-version");
    let repo = init_repo(root.path());
    let tasks = vec![
        // Exits without landing: the queue integrates it.
        task(root.path(), "one.sh", "echo one > one.txt\n"),
        // Lands itself once the first is on the tip.
        task(
            root.path(),
            "two.sh",
            "sleep 2\necho two > two.txt\nsh .swarm/land\n",
        ),
    ];
    let run_dir = root.path().join("run");
    let runner = sh_runner();
    let ok = run_with_context(
        RunOptions {
            repo: &repo,
            branch: "integration/lane-version",
            directory: &run_dir,
            test: "test -f base.txt",
            land: true,
            gate_lanes: 2,
            timeout: Some(Duration::from_secs(120)),
            tasks: &tasks,
            runner: &runner,
            ..RunOptions::default()
        },
        &RunContext::isolated(true),
    )
    .expect("land run with two gate lanes");
    let rows = outcomes(&run_dir);
    assert!(ok, "{rows:?}");
    assert_eq!(rows["agent-1"], "accepted", "{rows:?}");
    assert_eq!(rows["agent-2"], "accepted", "{rows:?}");
    let summary = fs::read_to_string(run_dir.join("summary.json")).unwrap();
    assert!(summary.contains("\"self_landed\": 1,"), "{summary}");
    let files = branch_files(&repo, "integration/lane-version");
    assert!(
        files.contains("one.txt") && files.contains("two.txt"),
        "{files}"
    );
}

/// A rider that could not be applied on top of the rider ahead of it was
/// rejected as a conflict before the gate ran, even when that rider then
/// failed the gate and never landed.
#[test]
fn a_rider_that_conflicts_with_a_co_rider_that_never_lands_still_lands() {
    if !in_isolated_home() {
        return;
    }
    let root = TempDir::new("train-conflict");
    let repo = init_repo(root.path());
    let tasks = vec![
        // First on the train: breaks the gate.
        task(
            root.path(),
            "a.sh",
            "echo from-a > base.txt\necho bad > bad.txt\n",
        ),
        // Second: the same line of the same file.
        task(root.path(), "b.sh", "sleep 0.6\necho from-b > base.txt\n"),
        // Still running while the other two wait for their train.
        task(root.path(), "c.sh", "sleep 4\necho c > c.txt\n"),
    ];
    let run_dir = root.path().join("run");
    let runner = sh_runner();
    let ok = run_with_context(
        RunOptions {
            repo: &repo,
            branch: "integration/train-conflict",
            directory: &run_dir,
            test: "test -f base.txt && test ! -f bad.txt",
            train: true,
            tasks: &tasks,
            runner: &runner,
            // A ready submission waits about two seconds for co-riders.
            swarm_config: Some(slow_gate_config(40.0)),
            ..RunOptions::default()
        },
        &RunContext::isolated(true),
    )
    .expect("train run");
    let rows = outcomes(&run_dir);
    assert!(!ok, "the first task fails the gate: {rows:?}");
    assert_eq!(rows["agent-1"], "tests_failed", "{rows:?}");
    assert_eq!(rows["agent-2"], "accepted", "{rows:?}");
    assert_eq!(rows["agent-3"], "accepted", "{rows:?}");

    // The two did share a train, or the test proves nothing.
    let events = fs::read_to_string(run_dir.join("events.jsonl")).unwrap();
    assert!(
        events
            .lines()
            .any(|line| line.contains("\"phase\":\"depart\"")
                && line.contains("agent-1-s")
                && line.contains("agent-2-s")),
        "agent-1 and agent-2 were to ride one train:\n{events}"
    );
    assert_eq!(
        git_ok(&repo, &["show", "integration/train-conflict:base.txt"]),
        "from-b"
    );
    let files = branch_files(&repo, "integration/train-conflict");
    assert!(!files.contains("bad.txt"), "{files}");
}

/// The primary and the rescue of one hedged task could ride the same gate
/// train. Both were applied to the branch, and only one was recorded.
#[test]
fn the_two_submissions_of_a_hedged_task_never_land_together() {
    if !in_isolated_home() {
        return;
    }
    let root = TempDir::new("train-racers");
    let repo = init_repo(root.path());
    let tasks = vec![
        task(
            root.path(),
            "raced.sh",
            "case \"$PWD\" in\n\
             *-rescue/tree) echo rescue > rescue.txt ;;\n\
             *) sleep 1; echo primary > primary.txt ;;\n\
             esac\n",
        ),
        // Still running while both submissions wait for their train.
        task(root.path(), "slow.sh", "sleep 6\necho slow > slow.txt\n"),
    ];
    let run_dir = root.path().join("run");
    let runner = sh_runner();
    let ok = thread::scope(|scope| {
        let run = scope.spawn(|| {
            run_with_context(
                RunOptions {
                    repo: &repo,
                    branch: "integration/train-racers",
                    directory: &run_dir,
                    test: "test -f base.txt",
                    train: true,
                    tasks: &tasks,
                    runner: &runner,
                    // A ready submission waits about three seconds.
                    swarm_config: Some(slow_gate_config(60.0)),
                    ..RunOptions::default()
                },
                &RunContext::isolated(true),
            )
        });
        wait_for_worker(&run_dir, "agent-1");
        control::request_rescue(&run_dir, "agent-1", None).unwrap();
        run.join().unwrap().expect("hedged train run")
    });
    let rows = outcomes(&run_dir);
    assert!(ok, "{rows:?}");

    let events = fs::read_to_string(run_dir.join("events.jsonl")).unwrap();
    assert!(
        events
            .lines()
            .any(|line| line.contains("\"phase\":\"depart\"")
                && line.matches("\"agent-1-s").count() == 2),
        "both submissions of agent-1 were to be staged for one train:\n{events}"
    );
    let files = branch_files(&repo, "integration/train-racers");
    assert!(
        files.contains("rescue.txt") != files.contains("primary.txt"),
        "exactly one submission of the task is on the branch:\n{files}"
    );
    assert!(files.contains("slow.txt"), "{files}");
    let accepted = rows
        .iter()
        .filter(|(agent, outcome)| agent.starts_with("agent-1") && *outcome == "accepted")
        .count();
    assert_eq!(accepted, 1, "{rows:?}");
    let summary = fs::read_to_string(run_dir.join("summary.json")).unwrap();
    assert!(summary.contains("\"rejected\": 0,"), "{summary}");
}

/// A rescue that failed counted as a rejection and made the run exit 1, even
/// when the primary went on to land the task.
#[test]
fn a_failed_rescue_does_not_fail_a_run_whose_primary_lands_the_task() {
    if !in_isolated_home() {
        return;
    }
    for train in [false, true] {
        let root = TempDir::new("failed-rescue");
        let repo = init_repo(root.path());
        let tasks = vec![task(
            root.path(),
            "raced.sh",
            "case \"$PWD\" in\n\
             *-rescue/tree) exit 3 ;;\n\
             *) sleep 3; echo primary > primary.txt ;;\n\
             esac\n",
        )];
        let run_dir = root.path().join("run");
        let runner = sh_runner();
        let ok = thread::scope(|scope| {
            let run = scope.spawn(|| {
                run_with_context(
                    RunOptions {
                        repo: &repo,
                        branch: "integration/failed-rescue",
                        directory: &run_dir,
                        test: "test -f base.txt",
                        train,
                        tasks: &tasks,
                        runner: &runner,
                        ..RunOptions::default()
                    },
                    &RunContext::isolated(true),
                )
            });
            wait_for_worker(&run_dir, "agent-1");
            control::request_rescue(&run_dir, "agent-1", None).unwrap();
            run.join().unwrap().expect("hedged run")
        });
        let rows = outcomes(&run_dir);
        let summary = fs::read_to_string(run_dir.join("summary.json")).unwrap();
        assert!(ok, "train={train}: {rows:?}\n{summary}");
        assert_eq!(rows["agent-1"], "accepted", "train={train}: {rows:?}");
        assert!(
            !rows.contains_key("agent-1-rescue"),
            "train={train}: {rows:?}"
        );
        assert!(
            summary.contains("\"hedges\": 1,"),
            "train={train}: {summary}"
        );
        assert!(
            summary.contains("\"rejected\": 0,"),
            "train={train}: {summary}"
        );
        assert!(
            run_dir.join("agent-1-rescue/worker-error.log").is_file(),
            "train={train}: the rescue did run and fail"
        );
    }
}

/// When both racers of a hedged task fail, the task is rejected once.
#[test]
fn a_hedged_task_whose_racers_both_fail_is_rejected_once() {
    if !in_isolated_home() {
        return;
    }
    let root = TempDir::new("both-fail");
    let repo = init_repo(root.path());
    let tasks = vec![task(
        root.path(),
        "raced.sh",
        "case \"$PWD\" in\n\
         *-rescue/tree) exit 3 ;;\n\
         *) sleep 3; exit 4 ;;\n\
         esac\n",
    )];
    let run_dir = root.path().join("run");
    let runner = sh_runner();
    let ok = thread::scope(|scope| {
        let run = scope.spawn(|| {
            run_with_context(
                RunOptions {
                    repo: &repo,
                    branch: "integration/both-fail",
                    directory: &run_dir,
                    test: "test -f base.txt",
                    tasks: &tasks,
                    runner: &runner,
                    sandbox_mode: Some(swarm_queue::SandboxMode::Off),
                    ..RunOptions::default()
                },
                &RunContext::isolated(true),
            )
        });
        wait_for_worker(&run_dir, "agent-1");
        control::request_rescue(&run_dir, "agent-1", None).unwrap();
        run.join().unwrap().expect("hedged run")
    });
    let rows = outcomes(&run_dir);
    let summary = fs::read_to_string(run_dir.join("summary.json")).unwrap();
    assert!(!ok, "{rows:?}");
    assert_eq!(rows["agent-1"], "worker_failed", "{rows:?}");
    assert!(summary.contains("\"rejected\": 1,"), "{summary}");
}

/// A task that passed the fast gate counted as landed for the tasks that
/// depend on it, and stayed so after full verification took its work off the
/// branch: a dependent that had not started yet was started without it.
#[test]
fn a_task_removed_by_full_verification_fails_the_dependents_that_have_not_started() {
    if !in_isolated_home() {
        return;
    }
    let root = TempDir::new("quarantine-deps");
    let repo = init_repo(root.path());
    let tasks = vec![
        // Passes the fast gate, fails the full one.
        task(
            root.path(),
            "a.md",
            "---\nname: first\n---\necho a > a_bad.txt\n",
        ),
        // Two more fast landings make full verification due at once.
        task(root.path(), "x.md", "---\nname: x\n---\necho x > x.txt\n"),
        task(root.path(), "y.md", "---\nname: y\n---\necho y > y.txt\n"),
        // Neither dependent may start on the fast-only tip.
        task(
            root.path(),
            "b.md",
            "---\nname: second\ndepends_on: [first]\n---\necho b > b.txt\n",
        ),
        // Has not started when `first` is removed.
        task(
            root.path(),
            "c.md",
            "---\nname: third\ndepends_on: [first, second]\n---\necho c > c.txt\n",
        ),
    ];
    let run_dir = root.path().join("run");
    let runner = sh_runner();
    let ok = run_with_context(
        RunOptions {
            repo: &repo,
            branch: "integration/quarantine-deps",
            directory: &run_dir,
            test: "test -f base.txt && test ! -f a_bad.txt",
            fast_test: Some("test -f base.txt"),
            train: true,
            tasks: &tasks,
            runner: &runner,
            ..RunOptions::default()
        },
        &RunContext::isolated(true),
    )
    .expect("tiered run with dependencies");
    let rows = outcomes(&run_dir);
    let results = fs::read_to_string(run_dir.join("results.tsv")).unwrap();
    assert!(!ok, "{rows:?}");
    assert!(
        results.contains("# quarantined\tagent-1\t"),
        "full verification was to remove agent-1:\n{results}"
    );
    assert_eq!(rows["agent-2"], "accepted", "{rows:?}");
    assert_eq!(rows["agent-3"], "accepted", "{rows:?}");
    assert_eq!(rows["agent-4"], "dependency_failed", "{rows:?}");
    assert!(!run_dir.join("agent-4/tree").exists());
    assert_eq!(rows["agent-5"], "dependency_failed", "{rows:?}");
    assert!(
        !run_dir.join("agent-5/tree").exists(),
        "the third task must not have been started"
    );
    let files = branch_files(&repo, "integration/quarantine-deps");
    assert!(
        files.contains("x.txt") && files.contains("y.txt"),
        "{files}"
    );
    assert!(
        !files.contains("a_bad.txt") && !files.contains("c.txt"),
        "{files}"
    );
}
