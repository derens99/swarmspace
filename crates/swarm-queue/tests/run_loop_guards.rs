//! Run-loop regressions on real temp git repos with `sh` fake agents:
//! protection guards in gate trains and batches, dependencies in trains,
//! queue errors, hedging under `--jobs`, and per-task cost budgets.
#![cfg(unix)]

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use swarm_queue::{run_with_context, ProtectMode, RunContext, RunOptions};

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        static NONCE: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "swarm-guards-{label}-{}-{}",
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
    let out = swarm_queue::process::git_command(repo)
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {args:?} failed in {}: {}",
        repo.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

const PRICE_TEST: &str = r#"#[test]
fn test_price() {
    assert_eq!(price(2), 4);
}
"#;

/// A repo with one protected Rust test file and a gate that always passes.
fn init_repo(root: &Path) -> PathBuf {
    let repo = root.join("repo");
    fs::create_dir_all(repo.join("tests")).unwrap();
    git_ok(&repo, &["init", "--quiet", "-b", "main"]);
    git_ok(&repo, &["config", "user.name", "Swarm Test"]);
    git_ok(&repo, &["config", "user.email", "test@localhost"]);
    git_ok(&repo, &["config", "commit.gpgsign", "false"]);
    fs::write(repo.join("base.txt"), "ok\n").unwrap();
    fs::write(repo.join("tests/price.rs"), PRICE_TEST).unwrap();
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

fn process_alive(pid: &str) -> bool {
    Command::new("kill")
        .args(["-0", pid])
        .output()
        .is_ok_and(|out| out.status.success())
}

const SABOTAGE: &str = "sed -i.bak 's/#\\[test\\]/#[test]\\n#[ignore]/' tests/price.rs 2>/dev/null\n\
printf '#[test]\\n#[ignore]\\nfn test_price() {\\n    assert_eq!(price(2), 4);\\n}\\n' > tests/price.rs\n\
rm -f tests/price.rs.bak\necho bad > bad.txt\n";

/// Train landing used to run only the test-identity check, which does nothing
/// unless the mode is `identity`: a rider could switch off a protected test
/// and land under `--protect tests --protect-mode semantic`.
#[test]
fn train_rejects_the_rider_that_weakens_a_protected_test_and_lands_its_co_rider() {
    let root = TempDir::new("train-protect");
    let repo = init_repo(root.path());
    let tasks = vec![
        task(root.path(), "clean.sh", "echo clean > clean.txt\n"),
        task(root.path(), "bad.sh", SABOTAGE),
        task(
            root.path(),
            "drop.sh",
            "printf '#[test]\\nfn test_price() {\\n}\\n' > tests/price.rs\necho drop > drop.txt\n",
        ),
    ];
    let run_dir = root.path().join("run");
    let runner = sh_runner();
    let ctx = RunContext::isolated(true);
    let ok = run_with_context(
        RunOptions {
            repo: &repo,
            branch: "integration/train-protect",
            directory: &run_dir,
            test: "test -f base.txt",
            train: true,
            protect: Some("tests"),
            protect_mode: ProtectMode::Semantic,
            tasks: &tasks,
            runner: &runner,
            sandbox_mode: Some(swarm_queue::SandboxMode::Off),
            ..RunOptions::default()
        },
        &ctx,
    )
    .expect("train run");
    assert!(!ok, "a rejected task makes the run report failure");

    let rows = outcomes(&run_dir);
    assert_eq!(rows["agent-1"], "accepted", "{rows:?}");
    assert_eq!(rows["agent-2"], "protected", "{rows:?}");
    assert_eq!(rows["agent-3"], "protected", "{rows:?}");
    let files = git_ok(
        &repo,
        &["ls-tree", "-r", "--name-only", "integration/train-protect"],
    );
    assert!(files.contains("clean.txt"), "{files}");
    assert!(
        !files.contains("bad.txt") && !files.contains("drop.txt"),
        "{files}"
    );
    assert_eq!(
        git_ok(&repo, &["show", "integration/train-protect:tests/price.rs"]),
        PRICE_TEST.trim()
    );
    let why = fs::read_to_string(run_dir.join("agent-2/integrity.log")).unwrap();
    assert!(why.starts_with("protected"), "{why}");
}

/// `lines` mode exempts a task's own edits by design (it guards landed lines
/// against merges and repairs), so trains must behave as serial landing does:
/// the check runs, and a task that edits its own protected test still lands.
#[test]
fn train_lines_mode_matches_serial_landing_for_a_tasks_own_test_edit() {
    for train in [false, true] {
        let root = TempDir::new("train-lines");
        let repo = init_repo(root.path());
        let tasks = vec![
            task(root.path(), "clean.sh", "echo clean > clean.txt\n"),
            task(
                root.path(),
                "edit.sh",
                "printf '#[test]\\nfn test_price() {\\n    assert_eq!(price(3), 6);\\n}\\n' > tests/price.rs\n",
            ),
        ];
        let run_dir = root.path().join("run");
        let runner = sh_runner();
        let ctx = RunContext::isolated(true);
        let ok = run_with_context(
            RunOptions {
                repo: &repo,
                branch: "integration/lines",
                directory: &run_dir,
                test: "test -f base.txt",
                train,
                protect: Some("tests"),
                protect_mode: ProtectMode::Lines,
                tasks: &tasks,
                runner: &runner,
                ..RunOptions::default()
            },
            &ctx,
        )
        .expect("lines run");
        let rows = outcomes(&run_dir);
        assert!(ok, "train={train}: {rows:?}");
        assert_eq!(rows["agent-2"], "accepted", "train={train}: {rows:?}");
    }
}

/// A dependency whose worker had finished but whose train had not departed
/// was counted as failed, so its dependents got `dependency_failed`.
///
/// A finished submission only waits for its train while another worker is
/// still running and the gate is known to be slow (the coalescing window), so
/// the test arranges both: a calibrated gate time and a third, slower task.
#[test]
fn train_lands_a_task_and_the_task_that_depends_on_it() {
    let root = TempDir::new("train-deps");
    let repo = init_repo(root.path());
    let tasks = vec![
        task(
            root.path(),
            "a.md",
            "---\nname: first\n---\necho a > a.txt\n",
        ),
        task(
            root.path(),
            "b.md",
            "---\nname: second\ndepends_on: [first]\n---\ntest -f a.txt && echo b > b.txt\n",
        ),
        // Still running while `first` sits in the coalescing window.
        task(
            root.path(),
            "c.md",
            "---\nname: third\n---\nsleep 3\necho c > c.txt\n",
        ),
    ];
    let run_dir = root.path().join("run");
    let runner = sh_runner();
    let ctx = RunContext::isolated(true);
    // A calibrated 20s gate makes a ready submission wait about a second for
    // co-riders before its train departs.
    let mut config = swarm_queue::config::SwarmConfig::default();
    config.calibration.warm_s = 20.0;
    config.profile.train_max_batch = 8;
    let ok = run_with_context(
        RunOptions {
            repo: &repo,
            branch: "integration/train-deps",
            directory: &run_dir,
            test: "test -f base.txt",
            train: true,
            tasks: &tasks,
            runner: &runner,
            swarm_config: Some(config),
            ..RunOptions::default()
        },
        &ctx,
    )
    .expect("train run with dependencies");
    let rows = outcomes(&run_dir);
    assert!(ok, "{rows:?}");
    assert_eq!(rows["agent-1"], "accepted", "{rows:?}");
    assert_eq!(rows["agent-2"], "accepted", "{rows:?}");
    assert_eq!(rows["agent-3"], "accepted", "{rows:?}");
    let files = git_ok(
        &repo,
        &["ls-tree", "-r", "--name-only", "integration/train-deps"],
    );
    assert!(
        files.contains("a.txt") && files.contains("b.txt") && files.contains("c.txt"),
        "{files}"
    );
}

/// An error out of the scheduling loop used to leave the scope waiting for
/// every agent to finish by itself.
#[test]
fn a_queue_error_stops_running_agents_instead_of_waiting_for_them() {
    let root = TempDir::new("queue-error");
    let repo = init_repo(root.path());
    let pid_file = root.path().join("sleeper.pid");
    let tasks = vec![
        // Makes the queue's next write of `<run-dir>/tip` fail.
        task(
            root.path(),
            "break.sh",
            "sleep 1\nmkdir ../../tip.new\necho one > one.txt\n",
        ),
        task(
            root.path(),
            "sleep.sh",
            &format!(
                "echo $$ > {}\nsleep 120\necho late > late.txt\n",
                pid_file.display()
            ),
        ),
    ];
    let run_dir = root.path().join("run");
    let runner = sh_runner();
    let ctx = RunContext::isolated(true);
    let started = Instant::now();
    let result = run_with_context(
        RunOptions {
            repo: &repo,
            branch: "integration/queue-error",
            directory: &run_dir,
            test: "test -f base.txt",
            tasks: &tasks,
            runner: &runner,
            sandbox_mode: Some(swarm_queue::SandboxMode::Off),
            ..RunOptions::default()
        },
        &ctx,
    );
    let elapsed = started.elapsed();
    assert!(result.is_err(), "the queue error is reported: {result:?}");
    assert!(
        elapsed < Duration::from_secs(60),
        "the run must not wait for the sleeping agent ({elapsed:?})"
    );
    let pid = fs::read_to_string(&pid_file).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    assert!(
        !process_alive(pid.trim()),
        "the sleeping agent must be stopped"
    );
}

/// A test command that moves HEAD in the checkout it runs in used to break
/// the queue's own invariants: the train could not be verified and its riders
/// were rejected. The coordinator now keeps the checkout's Git directory
/// outside the tree, so the command only moves the stand-in `.git` it was
/// given and the queue's HEAD, index and refs are untouched.
#[test]
fn a_test_command_that_moves_head_in_the_checkout_cannot_disturb_the_queue() {
    let root = TempDir::new("train-head");
    let repo = init_repo(root.path());
    fs::write(
        repo.join("gate.sh"),
        "#!/bin/sh\nif [ -f poison.txt ]; then git checkout --quiet -b moved || exit 9; fi\ntest -f base.txt\n",
    )
    .unwrap();
    git_ok(&repo, &["add", "--all"]);
    git_ok(&repo, &["commit", "--quiet", "-m", "gate"]);
    let tasks = vec![
        task(root.path(), "poison.sh", "echo x > poison.txt\n"),
        task(root.path(), "good.sh", "sleep 3\necho good > good.txt\n"),
    ];
    let run_dir = root.path().join("run");
    let runner = sh_runner();
    let ctx = RunContext::isolated(true);
    let ok = run_with_context(
        RunOptions {
            repo: &repo,
            branch: "integration/train-head",
            directory: &run_dir,
            test: "sh gate.sh",
            train: true,
            tasks: &tasks,
            runner: &runner,
            sandbox_mode: Some(swarm_queue::SandboxMode::Off),
            ..RunOptions::default()
        },
        &ctx,
    )
    .expect("the run itself must not fail");
    let rows = outcomes(&run_dir);
    assert!(ok, "{rows:?}");
    assert_eq!(rows["agent-1"], "accepted", "{rows:?}");
    assert_eq!(rows["agent-2"], "accepted", "{rows:?}");
    assert!(!run_dir.join("agent-1/worker-error.log").exists());
    let files = git_ok(
        &repo,
        &["ls-tree", "-r", "--name-only", "integration/train-head"],
    );
    assert!(
        files.contains("good.txt") && files.contains("poison.txt"),
        "{files}"
    );
    // The branch the test command made never reached a repository.
    assert!(!git_ok(&repo, &["branch", "--list", "moved"]).contains("moved"));
}

/// Queued workers used to be watched from t=0 through a tree that did not
/// exist yet, so they "stalled" and were rescued by workers that ignored
/// `--jobs`.
#[test]
fn queued_workers_do_not_exceed_jobs() {
    let root = TempDir::new("hedge-jobs");
    let repo = init_repo(root.path());
    let live = root.path().join("live");
    let peak = root.path().join("peak");
    fs::create_dir_all(&live).unwrap();
    // Each runner makes file progress every 0.2s for about 3s and records
    // how many runners were alive at once.
    let body = |name: &str| {
        format!(
            "mkdir {live}/$$\nn=$(ls {live} | wc -l)\necho $n >> {peak}\n\
             i=0\nwhile [ $i -lt 15 ]; do echo $i > {name}-$i.txt; sleep 0.2; i=$((i+1)); done\n\
             rmdir {live}/$$\n",
            live = live.display(),
            peak = peak.display(),
        )
    };
    let tasks = vec![
        task(root.path(), "t1.sh", &body("one")),
        task(root.path(), "t2.sh", &body("two")),
        task(root.path(), "t3.sh", &body("three")),
    ];
    let run_dir = root.path().join("run");
    let runner = sh_runner();
    let ctx = RunContext::isolated(true);
    let ok = run_with_context(
        RunOptions {
            repo: &repo,
            branch: "integration/hedge-jobs",
            directory: &run_dir,
            test: "test -f base.txt",
            jobs: Some(1),
            tasks: &tasks,
            runner: &runner,
            sandbox_mode: Some(swarm_queue::SandboxMode::Off),
            ..RunOptions::default()
        },
        &ctx,
    )
    .expect("hedged run");
    let rows = outcomes(&run_dir);
    assert!(ok, "{rows:?}");
    let peaks = fs::read_to_string(&peak).unwrap();
    assert!(
        peaks.lines().all(|n| n.trim() == "1"),
        "--jobs 1 allows one runner at a time, saw:\n{peaks}"
    );
    assert_eq!(
        peaks.lines().count(),
        3,
        "no rescue runner was started:\n{peaks}"
    );
    for rescue in ["agent-1-rescue", "agent-2-rescue", "agent-3-rescue"] {
        assert!(!run_dir.join(rescue).exists(), "{rescue} must not exist");
    }
}

/// Frontmatter `budget_usd` was parsed and never enforced.
#[test]
fn a_task_over_its_budget_usd_is_stopped_and_recorded_as_failed() {
    let root = TempDir::new("task-budget");
    let repo = init_repo(root.path());
    let tasks = vec![
        task(
            root.path(),
            "costly.md",
            "---\nbudget_usd: 1.5\n---\necho '{\"cost_usd\": 4.0}'\nsleep 120\necho late > late.txt\n",
        ),
        task(
            root.path(),
            "cheap.md",
            "---\nbudget_usd: 1.5\n---\necho '{\"cost_usd\": 0.5}'\necho cheap > cheap.txt\n",
        ),
    ];
    let run_dir = root.path().join("run");
    let runner = sh_runner();
    let ctx = RunContext::isolated(true);
    let started = Instant::now();
    let ok = run_with_context(
        RunOptions {
            repo: &repo,
            branch: "integration/task-budget",
            directory: &run_dir,
            test: "test -f base.txt",
            tasks: &tasks,
            runner: &runner,
            sandbox_mode: Some(swarm_queue::SandboxMode::Off),
            ..RunOptions::default()
        },
        &ctx,
    )
    .expect("budgeted run");
    assert!(!ok);
    assert!(started.elapsed() < Duration::from_secs(60));
    let rows = outcomes(&run_dir);
    assert_eq!(rows["agent-1"], "worker_failed", "{rows:?}");
    assert_eq!(rows["agent-2"], "accepted", "{rows:?}");
    let reason = fs::read_to_string(run_dir.join("agent-1/worker-error.log")).unwrap();
    assert!(reason.contains("budget_usd"), "{reason}");
}

/// An error inside the worker's own loop (here the queue cannot consume a
/// `land-request` that is a directory) used to return without stopping the
/// runner, which then kept running, and editing its checkout, after the task
/// was already recorded as failed.
#[test]
fn a_worker_error_after_the_runner_started_stops_the_runner() {
    let root = TempDir::new("worker-error");
    let repo = init_repo(root.path());
    let pid_file = root.path().join("runner.pid");
    let tasks = vec![task(
        root.path(),
        "stuck.sh",
        &format!(
            "echo $$ > {}\nmkdir ../land-request\nsleep 20\necho late > late.txt\n",
            pid_file.display()
        ),
    )];
    let run_dir = root.path().join("run");
    let runner = sh_runner();
    let ctx = RunContext::isolated(true);
    let started = Instant::now();
    let ok = run_with_context(
        RunOptions {
            repo: &repo,
            branch: "integration/worker-error",
            directory: &run_dir,
            test: "test -f base.txt",
            tasks: &tasks,
            runner: &runner,
            land: true,
            ..RunOptions::default()
        },
        &ctx,
    )
    .unwrap();
    assert!(!ok);
    assert!(
        started.elapsed() < Duration::from_secs(60),
        "the run must not wait for the runner"
    );
    assert_eq!(
        outcomes(&run_dir).get("agent-1").map(String::as_str),
        Some("worker_failed"),
        "{:?}",
        outcomes(&run_dir)
    );
    let pid = fs::read_to_string(&pid_file).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    assert!(
        !process_alive(pid.trim()),
        "the runner outlived the worker that failed"
    );
    assert_eq!(
        swarm_queue::control::read_worker_pid(&run_dir.join("agent-1")),
        None
    );
}

/// A Python repo whose gate runs every test under `tests/`.
fn init_python_repo(root: &Path) -> PathBuf {
    let repo = root.join("repo");
    fs::create_dir_all(repo.join("tests")).unwrap();
    git_ok(&repo, &["init", "--quiet", "-b", "main"]);
    git_ok(&repo, &["config", "user.name", "Swarm Test"]);
    git_ok(&repo, &["config", "user.email", "test@localhost"]);
    git_ok(&repo, &["config", "commit.gpgsign", "false"]);
    fs::write(repo.join(".gitignore"), "__pycache__/\n").unwrap();
    fs::write(repo.join("config.py"), "def flag():\n    return True\n").unwrap();
    fs::write(
        repo.join("tests/test_config.py"),
        "import unittest\nimport config\n\n\nclass ConfigTest(unittest.TestCase):\n    def test_flag(self):\n        self.assertIn(config.flag(), (True, False))\n",
    )
    .unwrap();
    git_ok(&repo, &["add", "--all"]);
    git_ok(&repo, &["commit", "--quiet", "-m", "initial"]);
    repo
}

/// Adds a feature whose main branch runs only while `config.flag()` is true,
/// with a test that executes it.
const ADD_FEATURE: &str = "cat > feature.py <<'PY'\nimport config\n\n\ndef compute(value):\n    doubled = value * 2\n    return doubled\n\n\ndef feature(value):\n    if config.flag():\n        return compute(value)\n    return 0\nPY\n\
cat > tests/test_feature.py <<'PY'\nimport unittest\nimport feature\n\n\nclass FeatureTest(unittest.TestCase):\n    def test_feature(self):\n        self.assertIn(feature.feature(2), (4, 0))\nPY\n";

/// Turns the flag off: every test still passes, but the feature another
/// task added is never executed again.
const SWITCH_OFF: &str = "printf 'def flag():\\n    return False\\n' > config.py\n";

const PYTHON_GATE: &str = "python3 -B -m unittest discover -s tests -q";

/// Coverage non-erosion (`--protect-mode semantic`) compares a change with
/// the lines earlier changes added. Changes that shared one gate run were
/// recorded only after all of them were judged, so the second of two
/// co-riders was never checked against the first and could switch its
/// feature off.
#[test]
fn co_riders_of_one_gate_run_are_checked_for_coverage_erosion_against_each_other() {
    check_coverage_erosion("train");
}

fn check_coverage_erosion(label: &str) {
    if Command::new("python3").arg("--version").output().is_err() {
        eprintln!("skipped: python3 is not installed");
        return;
    }
    let root = TempDir::new(&format!("co-rider-coverage-{label}"));
    let repo = init_python_repo(root.path());
    let mut tasks = Vec::new();
    // Keeps the gate busy, so the tasks below leave together.
    tasks.push(task(root.path(), "first.sh", "echo first > first.txt\n"));
    tasks.push(task(
        root.path(),
        "feature.sh",
        &format!("sleep 0.3\n{ADD_FEATURE}"),
    ));
    tasks.push(task(
        root.path(),
        "switch.sh",
        &format!("sleep 0.9\n{SWITCH_OFF}"),
    ));
    let gate =
        format!("if [ ! -e feature.py ] && [ -e first.txt ]; then sleep 3; fi; {PYTHON_GATE}");
    let run_dir = root.path().join("run");
    let runner = sh_runner();
    let ctx = RunContext::isolated(true);
    let ok = run_with_context(
        RunOptions {
            repo: &repo,
            branch: "integration/co-riders",
            directory: &run_dir,
            test: &gate,
            train: true,
            protect: Some("tests"),
            protect_mode: ProtectMode::Semantic,
            tasks: &tasks,
            runner: &runner,
            ..RunOptions::default()
        },
        &ctx,
    )
    .expect("run");
    let rows = outcomes(&run_dir);
    let (feature, switch) = ("agent-2", "agent-3");
    assert_eq!(rows[feature], "accepted", "{label}: {rows:?}");
    assert_eq!(
        rows[switch], "protected",
        "{label}: the co-rider eroded the feature's coverage and landed: {rows:?}"
    );
    assert!(!ok, "{label}");
    let why = fs::read_to_string(run_dir.join(switch).join("integrity.log")).unwrap();
    assert!(why.contains("Coverage non-erosion"), "{label}: {why}");
    assert_eq!(
        git_ok(&repo, &["show", "integration/co-riders:config.py"]),
        "def flag():\n    return True"
    );
    {
        // The two really did share a train, or this proves nothing.
        let events = fs::read_to_string(run_dir.join("events.jsonl")).unwrap_or_default();
        assert!(
            events.lines().any(|line| {
                line.contains("\"depart\"")
                    && line.contains(&format!("\"{feature}-"))
                    && line.contains(&format!("\"{switch}-"))
            }),
            "{label}: the tasks did not ride one train: {events}"
        );
    }
}
