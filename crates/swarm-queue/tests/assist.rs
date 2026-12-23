//! End-to-end tests of the worker-assist mechanisms on real temp git repos:
//! compile-check tier, flake detection, acceptance checks, run memory, shared
//! notes, and dynamic tasks (`.swarm/spawn`, `.swarm/blocked-on`).
//!
//! Workers are shell scripts: the runner executes whatever follows the
//! `### SCRIPT` line of the prompt, so prompt text swarm adds is ignored.

use std::fs;
use std::path::{Path, PathBuf};

use std::sync::atomic::{AtomicU64, Ordering};

use swarm_queue::assist::{AssistOptions, MemorySummary};
use swarm_queue::{run_with_context, RunContext, RunOptions};

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        static NONCE: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "swarm-assist-it-{label}-{}-{}",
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

fn init_repo(root: &Path) -> PathBuf {
    let repo = root.join("repo");
    fs::create_dir_all(&repo).unwrap();
    git_ok(&repo, &["init", "--quiet", "-b", "main"]);
    git_ok(&repo, &["config", "user.name", "Swarm Test"]);
    git_ok(&repo, &["config", "user.email", "test@localhost"]);
    git_ok(&repo, &["config", "commit.gpgsign", "false"]);
    fs::write(repo.join("base.txt"), "base\n").unwrap();
    git_ok(&repo, &["add", "--all"]);
    git_ok(&repo, &["commit", "--quiet", "-m", "initial"]);
    repo
}

/// Runs the part of the prompt after `### SCRIPT` as a shell script.
fn script_runner() -> Vec<String> {
    vec![
        "sh".to_owned(),
        "-c".to_owned(),
        // A spawned task ends with the delimiter that closes another agent's text.
        "awk 'found && /^END OF TEXT FROM ANOTHER AGENT>>>$/ { exit } found { print } /^### SCRIPT$/ { found = 1 }' | sh".to_owned(),
    ]
}

fn task(root: &Path, name: &str, frontmatter: &str, script: &str) -> String {
    let path = root.join(format!("{name}.md"));
    let front = if frontmatter.is_empty() {
        String::new()
    } else {
        format!("---\n{frontmatter}\n---\n")
    };
    fs::write(
        &path,
        format!("{front}Do the thing.\n### SCRIPT\n{script}\n"),
    )
    .unwrap();
    path.display().to_string()
}

struct RunResult {
    ok: bool,
    dir: PathBuf,
}

impl RunResult {
    fn summary(&self) -> String {
        fs::read_to_string(self.dir.join("summary.json")).unwrap()
    }

    fn field(&self, key: &str) -> u64 {
        let summary = self.summary();
        let needle = format!("\"{key}\": ");
        let at = summary
            .find(&needle)
            .unwrap_or_else(|| panic!("no {key} in {summary}"));
        summary[at + needle.len()..]
            .chars()
            .take_while(char::is_ascii_digit)
            .collect::<String>()
            .parse()
            .unwrap()
    }

    fn results(&self) -> String {
        fs::read_to_string(self.dir.join("results.tsv")).unwrap()
    }

    fn outcome_of(&self, agent: &str) -> String {
        self.results()
            .lines()
            .filter(|line| line.starts_with(&format!("{agent}\t")))
            .filter_map(|line| line.split('\t').nth(1))
            .next_back()
            .unwrap_or("missing")
            .to_owned()
    }
}

#[allow(clippy::too_many_arguments)]
fn run(
    root: &Path,
    repo: &Path,
    label: &str,
    test_cmd: &str,
    tasks: &[String],
    land: bool,
    jobs: Option<usize>,
    assist: AssistOptions<'_>,
) -> RunResult {
    let dir = root.join(format!("run-{label}"));
    let runner = script_runner();
    let branch = format!("integration/{label}");
    let ctx = RunContext::isolated(true);
    let ok = run_with_context(
        RunOptions {
            repo,
            branch: &branch,
            directory: &dir,
            test: test_cmd,
            tasks,
            runner: &runner,
            land,
            jobs,
            assist,
            ..RunOptions::default()
        },
        &ctx,
    )
    .expect("run");
    RunResult { ok, dir }
}

fn branch_has(repo: &Path, label: &str, file: &str) -> bool {
    swarm_queue::process::git_command(repo)
        .args(["cat-file", "-e", &format!("integration/{label}:{file}")])
        .output()
        .is_ok_and(|out| out.status.success())
}

fn count_lines(path: &Path) -> usize {
    fs::read_to_string(path).map_or(0, |text| text.lines().count())
}

#[test]
fn ordinary_workers_keep_preflight_writes_in_the_checkout() {
    let root = TempDir::new("preflight with spaces");
    let repo = init_repo(root.path());
    let script = r#"set -e
        if sh .swarm/accept; then exit 1; fi
        grep -q missing .swarm/accept.out
        echo ready > feature.txt
        sh .swarm/check
        sh .swarm/accept
        for name in accept check; do
            test -s .swarm/$name.log
            test -s .swarm/$name.out
            test ! -e ../$name.log
            test ! -e ../$name.out
        done"#;
    let tasks = [task(
        root.path(),
        "feature",
        r#"accept: if test "$SWARM_ACCEPT_PREFLIGHT" = 1; then test "$TMPDIR" = "$PWD/.swarm/tmp" || exit 2; fi; echo checking; test -f feature.txt || { echo missing; exit 1; }"#,
        script,
    )];
    let result = run(
        root.path(),
        &repo,
        "preflight",
        "true",
        &tasks,
        false,
        None,
        AssistOptions {
            check_cmd: Some(
                r#"test "$TMPDIR" = "$PWD/.swarm/tmp" && echo ok && touch "$TMPDIR/checked""#,
            ),
            ..AssistOptions::default()
        },
    );
    assert!(
        result.ok,
        "{}\n{}",
        result.results(),
        fs::read_to_string(result.dir.join("agent-1/agent.log")).unwrap()
    );
    assert_eq!(result.field("check_runs"), 1);
    assert_eq!(result.field("accept_preflight_runs"), 2);
    assert_eq!(result.field("accept_runs"), 1);
    assert_eq!(result.field("accept_failures"), 0);
    assert!(branch_has(&repo, "preflight", "feature.txt"));
    assert!(!branch_has(&repo, "preflight", ".swarm"));
}

#[test]
fn reusing_a_worker_slot_preserves_individual_preflight_counts() {
    let root = TempDir::new("slot-preflight");
    let repo = init_repo(root.path());
    let mut config = swarm_queue::config::SwarmConfig::default();
    config.slots.root = root.path().join("slots").display().to_string();
    config.cache.shared_root = root.path().join("cache").display().to_string();
    let tasks = ["one", "two"].map(|name| {
        task(
            root.path(),
            name,
            &format!("accept: test -s {name}"),
            &format!(
                r#"set -e
                test ! -s .swarm/check.log
                test ! -s .swarm/accept.log
                test ! -e .swarm/accept.out
                pwd > {name}
                sh .swarm/check
                sh .swarm/accept"#
            ),
        )
    });
    let dir = root.path().join("run");
    let ok = run_with_context(
        RunOptions {
            repo: &repo,
            directory: &dir,
            branch: "integration/slot",
            runner: &script_runner(),
            test: "true",
            tasks: &tasks,
            jobs: Some(1),
            use_slots: true,
            disk_floor_gb: Some(0.01),
            swarm_config: Some(config),
            assist: AssistOptions {
                check_cmd: Some("true"),
                ..AssistOptions::default()
            },
            ..RunOptions::default()
        },
        &RunContext::isolated(true),
    )
    .unwrap();
    let result = RunResult { ok, dir };
    assert!(result.ok, "{}", result.results());
    assert_eq!(
        git_ok(&repo, &["show", "integration/slot:one"]),
        git_ok(&repo, &["show", "integration/slot:two"])
    );
    for key in ["check_runs", "accept_preflight_runs", "accept_runs"] {
        assert_eq!(result.field(key), 2, "{key}");
    }
}

/// 1. The compile check stops broken work in `.swarm/land` before it takes a
///    gate run; the same broken work costs a full gate without it.
#[test]
fn check_tier_rejects_broken_work_before_it_takes_a_gate_seat() {
    let root = TempDir::new("check");
    let repo = init_repo(root.path());
    let script = "echo oops > broken.txt\n\
                  echo feature > feature.txt\n\
                  sh .swarm/land > .swarm/land-1.out 2>&1\n\
                  rm -f broken.txt\n\
                  sh .swarm/land > .swarm/land-2.out 2>&1\n";

    let mut gates = Vec::new();
    for (label, check) in [("off", None), ("on", Some("test ! -f broken.txt"))] {
        let gate_log = root.path().join(format!("gates-{label}.log"));
        let test_cmd = format!(
            "echo gate >> '{}'; test ! -f broken.txt",
            gate_log.display()
        );
        let tasks = vec![task(root.path(), &format!("t-{label}"), "", script)];
        let result = run(
            root.path(),
            &repo,
            label,
            &test_cmd,
            &tasks,
            true,
            None,
            AssistOptions {
                check_cmd: check,
                ..AssistOptions::default()
            },
        );
        assert!(result.ok, "{label}: {}", result.results());
        assert!(branch_has(&repo, label, "feature.txt"));
        gates.push(count_lines(&gate_log));
        if check.is_some() {
            assert_eq!(result.field("check_land_rejections"), 1);
            assert_eq!(result.field("check_runs"), 2);
            let first = fs::read_to_string(result.dir.join("agent-1/tree/.swarm/land-1.out"))
                .unwrap_or_default();
            assert!(
                first.contains("compile check failed") && first.contains("NOT queued"),
                "{first}"
            );
        } else {
            assert_eq!(result.field("check_runs"), 0);
        }
    }
    // Baseline + broken attempt + fixed attempt, against baseline + fixed attempt.
    assert_eq!(gates, vec![3, 2], "the check tier saves one gate run");
}

/// 2. A test that fails once and passes on a rerun of the same tree is
///    recorded as flaky and does not reject the task. A failure that repeats
///    is believed, and the same failure is not rerun again.
#[test]
fn flake_rerun_lands_a_healthy_task_and_believes_a_repeated_failure() {
    let root = TempDir::new("flake");
    let repo = init_repo(root.path());
    let state = root.path().join("state");
    fs::create_dir_all(&state).unwrap();
    let memory = root.path().join("memory");
    // The gate flakes exactly once per marker file, the first time the
    // candidate holds feature.txt, and fails for real whenever bad.txt exists.
    let test_cmd = |marker: &str| {
        format!(
            "if [ -f bad.txt ]; then echo 'FAIL: test_real (tests.Suite.test_real)'; exit 1; fi; \
             if [ -f feature.txt ] && [ ! -f '{0}/{marker}' ]; then touch '{0}/{marker}'; \
             echo 'FAIL: test_flaky (tests.Suite.test_flaky)'; exit 1; fi; echo ok",
            state.display()
        )
    };

    let healthy = task(root.path(), "healthy", "", "echo feature > feature.txt");
    let control = run(
        root.path(),
        &repo,
        "flake-off",
        &test_cmd("off"),
        std::slice::from_ref(&healthy),
        false,
        None,
        AssistOptions::default(),
    );
    assert!(
        !control.ok,
        "without reruns the flake rejects a healthy task"
    );
    assert_eq!(control.outcome_of("agent-1"), "tests_failed");

    let bad_a = task(root.path(), "bad-a", "", "echo x > bad.txt; echo a > a.txt");
    let bad_b = task(root.path(), "bad-b", "", "echo x > bad.txt; echo b > b.txt");
    let with = run(
        root.path(),
        &repo,
        "flake-on",
        &test_cmd("on"),
        &[healthy, bad_a, bad_b],
        false,
        Some(1),
        AssistOptions {
            flake_retries: 1,
            memory_dir: Some(&memory),
            ..AssistOptions::default()
        },
    );
    assert_eq!(with.outcome_of("agent-1"), "accepted", "{}", with.results());
    assert_eq!(with.outcome_of("agent-2"), "tests_failed");
    assert_eq!(with.outcome_of("agent-3"), "tests_failed");
    assert_eq!(with.field("flakes_caught"), 1);
    // One rerun for the flake, one for the first real failure, none for the
    // second task that fails the same test.
    assert_eq!(with.field("flake_reruns"), 2);
    let summary = MemorySummary::load(&memory);
    assert_eq!(
        summary.flaky_tests,
        vec![("test_flaky (tests.Suite.test_flaky)".to_owned(), 1)]
    );
    assert!(with.dir.join("flake-events.tsv").is_file());
    assert!(with.dir.join("agent-1/test.flake-1.log").is_file());
}

#[test]
fn targeted_retries_keep_the_initial_suite_when_the_failure_set_shrinks() {
    let root = TempDir::new("targeted-flake");
    let repo = init_repo(root.path());
    let change = task(root.path(), "change", "", "echo change > feature.txt");
    let result = run_acceptance_mode(
        root.path(),
        &repo,
        "targeted",
        r#"echo '{"id":"stable","outcome":"pass"}' > "$SWARM_TEST_MANIFEST"
if test -f feature.txt; then
    echo '{"id":"one","outcome":"fail"}' >> "$SWARM_TEST_MANIFEST"
    echo '{"id":"two","outcome":"fail"}' >> "$SWARM_TEST_MANIFEST"
    exit 1
fi"#,
        &[change],
        RunOptions {
            protect_mode: swarm_queue::protect::ProtectMode::Identity,
            assist: AssistOptions {
                flake_retries: 2,
                flake_rerun_cmd: Some(
                    r#"if grep -qx one "$SWARM_RERUN_TESTS"; then
    echo '{"id":"two","outcome":"fail"}' > "$SWARM_TEST_MANIFEST"
    exit 1
fi
grep -qx two "$SWARM_RERUN_TESTS""#,
                ),
                ..AssistOptions::default()
            },
            ..RunOptions::default()
        },
    );
    assert!(result.ok, "{}", result.results());
    assert_eq!(result.field("flake_reruns"), 2);
}

/// 3. A task's `accept:` command is run by the queue after the tests. Work
///    that passes the tests but not the acceptance check does not land, and
///    under `--land` the agent is told why and can fix it.
#[test]
fn acceptance_check_blocks_work_that_passes_tests_but_misses_the_task() {
    let root = TempDir::new("accept");
    let repo = init_repo(root.path());

    let done = task(
        root.path(),
        "done",
        "accept: test -f a.txt",
        "echo a > a.txt",
    );
    let missed = task(
        root.path(),
        "missed",
        "accept: grep -q finished b.txt",
        "echo todo > b.txt",
    );
    let serial = run(
        root.path(),
        &repo,
        "accept-serial",
        "true",
        &[done, missed],
        false,
        Some(1),
        AssistOptions::default(),
    );
    assert!(!serial.ok);
    assert_eq!(serial.outcome_of("agent-1"), "accepted");
    assert_eq!(serial.outcome_of("agent-2"), "tests_failed");
    assert_eq!(serial.field("accept_runs"), 2);
    assert_eq!(serial.field("accept_failures"), 1);
    assert!(!branch_has(&repo, "accept-serial", "b.txt"));

    let fixer = task(
        root.path(),
        "fixer",
        "accept: grep -q finished b.txt",
        "echo todo > b.txt\n\
         sh .swarm/land > .swarm/land-1.out 2>&1\n\
         echo finished > b.txt\n\
         sh .swarm/land > .swarm/land-2.out 2>&1\n",
    );
    let landed = run(
        root.path(),
        &repo,
        "accept-land",
        "true",
        &[fixer],
        true,
        None,
        AssistOptions {
            no_accept_preflight: true,
            ..AssistOptions::default()
        },
    );
    assert!(landed.ok, "{}", landed.results());
    assert!(branch_has(&repo, "accept-land", "b.txt"));
    assert_eq!(landed.field("accept_failures"), 1);
    assert_eq!(landed.field("accept_preflight_runs"), 0);
    let first = fs::read_to_string(landed.dir.join("agent-1/tree/.swarm/land-1.out")).unwrap();
    assert!(first.contains("ACCEPTANCE CHECK FAILED"), "{first}");
    let prompt = fs::read_to_string(landed.dir.join("agent-1/prompt.md")).unwrap();
    assert!(prompt.contains("grep -q finished b.txt"), "{prompt}");
}

fn run_acceptance_mode(
    root: &Path,
    repo: &Path,
    label: &str,
    test: &str,
    tasks: &[String],
    mode: RunOptions<'_>,
) -> RunResult {
    let dir = root.join(format!("run-{label}"));
    let branch = format!("integration/{label}");
    let runner = if mode.runner.is_empty() {
        script_runner()
    } else {
        mode.runner.to_vec()
    };
    let ok = run_with_context(
        RunOptions {
            repo,
            branch: &branch,
            directory: &dir,
            test,
            tasks,
            runner: &runner,
            ..mode
        },
        &RunContext::isolated(true),
    )
    .expect("run acceptance mode");
    RunResult { ok, dir }
}

#[test]
fn train_test_removal_permission_belongs_only_to_the_named_task() {
    let root = TempDir::new("test-permission");
    let repo = init_repo(root.path());
    let unrelated = task(
        root.path(),
        "unrelated",
        "allow_test_changes: [suite::required]",
        "echo ok > unrelated.txt",
    );
    let delete = task(root.path(), "delete", "", "rm base.txt");
    let result = run_acceptance_mode(
        root.path(),
        &repo,
        "permissions",
        r#"echo '{"id":"suite::other","outcome":"pass"}' > "$SWARM_TEST_MANIFEST"
if test -f base.txt; then
    echo '{"id":"suite::required","outcome":"pass"}' >> "$SWARM_TEST_MANIFEST"
fi"#,
        &[unrelated, delete],
        RunOptions {
            train: true,
            protect_mode: swarm_queue::protect::ProtectMode::Identity,
            ..RunOptions::default()
        },
    );
    assert!(!result.ok, "{}", result.results());
    assert!(branch_has(&repo, "permissions", "base.txt"));
    assert!(branch_has(&repo, "permissions", "unrelated.txt"));
}

#[test]
fn watermark_replay_rechecks_acceptance_without_evicted_work() {
    let root = TempDir::new("accept-eviction");
    let repo = init_repo(root.path());
    let provider = task(root.path(), "provider", "", "echo broken > api.txt");
    // The second fast train passes only because the first supplied api.txt.
    let consumer = task(
        root.path(),
        "consumer",
        "accept: test -f api.txt",
        &format!(
            "while [ ! -s \"{}\" ]; do sleep 0.03; done\necho client > client.txt",
            root.path().join("run-eviction/watermark.tsv").display()
        ),
    );
    let result = run_acceptance_mode(
        root.path(),
        &repo,
        "eviction",
        "test ! -f api.txt",
        &[provider, consumer],
        RunOptions {
            fast_test: Some("true"),
            max_train_size: Some(1),
            timeout: Some(std::time::Duration::from_secs(30)),
            ..RunOptions::default()
        },
    );
    assert!(!result.ok);
    assert!(!branch_has(&repo, "eviction", "api.txt"));
    assert!(
        !branch_has(&repo, "eviction", "client.txt"),
        "{}",
        result.results()
    );
    assert!(result.results().contains("# quarantined\tagent-2\t"));
    assert_eq!(result.field("accept_failures"), 1);
}

#[test]
fn no_patch_still_requires_task_acceptance() {
    let root = TempDir::new("accept-no-changes");
    let repo = init_repo(root.path());
    let satisfied = task(root.path(), "satisfied", "accept: test -f base.txt", "true");
    let missing = task(
        root.path(),
        "missing",
        "accept: test -f missing.txt",
        "true",
    );
    let tasks = [satisfied, missing];
    for mode in ["serial", "train"] {
        let run = run_acceptance_mode(
            root.path(),
            &repo,
            mode,
            "true",
            &tasks,
            RunOptions {
                train: mode == "train",
                ..RunOptions::default()
            },
        );
        assert!(!run.ok, "{mode}: {}", run.results());
        assert_eq!(run.outcome_of("agent-1"), "no_changes", "{mode}");
        assert_eq!(run.outcome_of("agent-2"), "tests_failed", "{mode}");
        assert_eq!(run.field("accept_runs"), 2, "{mode}");
    }
}

#[test]
fn train_checks_a_rider_whose_patch_is_already_applied() {
    let root = TempDir::new("accept-train-duplicate");
    let repo = init_repo(root.path());
    let good = task(root.path(), "good", "", "echo present > shared.txt");
    let duplicate = task(
        root.path(),
        "dup",
        "accept: false",
        "echo present > shared.txt",
    );
    let run = run_acceptance_mode(
        root.path(),
        &repo,
        "train",
        "true",
        &[good, duplicate],
        RunOptions {
            train: true,
            jobs: Some(1),
            max_train_size: Some(4),
            ..RunOptions::default()
        },
    );
    assert!(!run.ok);
    assert_eq!(run.outcome_of("agent-1"), "accepted", "{}", run.results());
    assert_eq!(run.outcome_of("agent-2"), "tests_failed");
    assert!(branch_has(&repo, "train", "shared.txt"));
}

/// 3b. Under `--land` the acceptance check runs in the worker's checkout
///     before the request is queued, so work that fails it costs no gate run.
///     The queue still runs it after the gate.
#[test]
fn acceptance_check_runs_before_the_gate_under_land() {
    let root = TempDir::new("accept-pre");
    let repo = init_repo(root.path());
    let script = "echo todo > b.txt\n\
                  sh .swarm/land > .swarm/land-1.out 2>&1\n\
                  sh .swarm/accept > .swarm/accept-manual.out 2>&1\n\
                  echo finished > b.txt\n\
                  sh .swarm/land > .swarm/land-2.out 2>&1\n";

    let mut gates = Vec::new();
    for (label, off) in [("pre-off", true), ("pre-on", false)] {
        let gate_log = root.path().join(format!("gates-{label}.log"));
        let test_cmd = format!("echo gate >> '{}'", gate_log.display());
        let tasks = vec![task(
            root.path(),
            &format!("t-{label}"),
            "accept: grep -q finished b.txt",
            script,
        )];
        let result = run(
            root.path(),
            &repo,
            label,
            &test_cmd,
            &tasks,
            true,
            None,
            AssistOptions {
                no_accept_preflight: off,
                ..AssistOptions::default()
            },
        );
        assert!(result.ok, "{label}: {}", result.results());
        assert!(branch_has(&repo, label, "b.txt"));
        gates.push(count_lines(&gate_log));
        if off {
            assert_eq!(result.field("accept_failures"), 1);
            assert_eq!(result.field("accept_land_rejections"), 0);
            assert!(!result.dir.join("agent-1/tree/.swarm/accept").exists());
        } else {
            // The queue ran it once, on the work that passes.
            assert_eq!(result.field("accept_runs"), 1);
            assert_eq!(result.field("accept_failures"), 0);
            assert_eq!(result.field("accept_land_rejections"), 1);
            assert_eq!(result.field("accept_preflight_runs"), 3);
            let first = fs::read_to_string(result.dir.join("agent-1/tree/.swarm/land-1.out"))
                .unwrap_or_default();
            assert!(
                first.contains("acceptance check failed") && first.contains("NOT queued"),
                "{first}"
            );
            let manual =
                fs::read_to_string(result.dir.join("agent-1/tree/.swarm/accept-manual.out"))
                    .unwrap_or_default();
            assert!(manual.contains("acceptance check failed"), "{manual}");
            let prompt = fs::read_to_string(result.dir.join("agent-1/prompt.md")).unwrap();
            assert!(prompt.contains("sh .swarm/accept"), "{prompt}");
        }
    }
    // Baseline + failed attempt + fixed attempt, against baseline + fixed attempt.
    assert_eq!(gates, vec![3, 2], "the pre-gate check saves one gate run");
}

/// 6a. A worker hands a follow-up to another agent with `.swarm/spawn`; the
///     follow-up waits for its parent, runs, and lands. The spawn budget holds.
#[test]
fn spawn_adds_a_follow_up_task_that_runs_after_its_parent() {
    let root = TempDir::new("spawn");
    let repo = init_repo(root.path());
    let script = "cat > follow.md <<'TASK'\n\
---\n\
name: follow\n\
depends_on: [self]\n\
accept: test -f follow.txt\n\
---\n\
Finish the follow-up.\n\
### SCRIPT\n\
test -f parent.txt && echo follow > follow.txt\n\
TASK\n\
sh .swarm/spawn follow.md > .swarm/spawn-1.out 2>&1\n\
sh .swarm/spawn follow.md > .swarm/spawn-2.out 2>&1\n\
rm follow.md\n\
echo parent > parent.txt\n";
    let parent = task(root.path(), "parent", "name: parent", script);
    let result = run(
        root.path(),
        &repo,
        "spawn",
        "true",
        &[parent],
        false,
        None,
        AssistOptions {
            max_spawn: 1,
            ..AssistOptions::default()
        },
    );
    assert!(result.ok, "{}", result.results());
    assert_eq!(result.outcome_of("agent-1"), "accepted");
    assert_eq!(result.outcome_of("agent-2"), "accepted");
    assert_eq!(result.field("spawned"), 1);
    assert_eq!(result.field("landed"), 2);
    assert!(branch_has(&repo, "spawn", "parent.txt"));
    assert!(branch_has(&repo, "spawn", "follow.txt"));
    let tree = result.dir.join("agent-1/tree/.swarm");
    let first = fs::read_to_string(tree.join("spawn-1.out")).unwrap();
    let second = fs::read_to_string(tree.join("spawn-2.out")).unwrap();
    assert!(first.starts_with("QUEUED as task 'follow'"), "{first}");
    assert!(second.starts_with("REJECTED"), "{second}");
    assert!(result.results().contains("# spawned\tagent-2\tname=follow"));
}

/// 6b. A worker that cannot finish until another task lands says so with
///     `.swarm/blocked-on`, and is restarted on top of that task's work with
///     its earlier edits saved as a patch.
#[test]
fn blocked_on_restarts_a_task_after_the_one_it_waits_for() {
    let root = TempDir::new("blocked");
    let repo = init_repo(root.path());
    let one = task(
        root.path(),
        "one",
        "name: one",
        "sleep 1\necho one > one.txt\n",
    );
    let two = task(
        root.path(),
        "two",
        "name: two",
        "if [ ! -f one.txt ]; then\n\
           echo partial > partial.txt\n\
           sh .swarm/blocked-on nosuch > .swarm/blocked-bad.out 2>&1\n\
           sh .swarm/blocked-on one > .swarm/blocked.out 2>&1\n\
           exit 0\n\
         fi\n\
         test -f .swarm/rescue.patch || exit 3\n\
         grep -q partial.txt .swarm/rescue.patch || exit 4\n\
         echo two > two.txt\n",
    );
    let result = run(
        root.path(),
        &repo,
        "blocked",
        "true",
        &[one, two],
        false,
        None,
        AssistOptions {
            max_spawn: 1,
            ..AssistOptions::default()
        },
    );
    assert!(result.ok, "{}", result.results());
    assert_eq!(result.outcome_of("agent-1"), "accepted");
    assert_eq!(result.outcome_of("agent-2"), "accepted");
    assert_eq!(result.field("requeued"), 1);
    assert!(branch_has(&repo, "blocked", "two.txt"));
    assert!(
        !branch_has(&repo, "blocked", "partial.txt"),
        "the paused attempt's partial work must not land"
    );
    assert!(result.results().contains("# requeued\tagent-2\tafter=one"));
    let prompt = fs::read_to_string(result.dir.join("agent-2/prompt.md")).unwrap();
    assert!(
        prompt.contains("paused it with `.swarm/blocked-on one`"),
        "{prompt}"
    );
}

/// 3b. In a gate train, an acceptance failure is blamed on its own rider:
///     the rider that meets its check lands, the one that misses it does not.
#[test]
fn acceptance_checks_ride_gate_trains_and_blame_the_right_rider() {
    let root = TempDir::new("accept-train");
    let repo = init_repo(root.path());
    let good = task(
        root.path(),
        "good",
        "accept: test -f good.txt",
        "echo good > good.txt",
    );
    let bad = task(
        root.path(),
        "bad",
        "accept: grep -q finished bad.txt",
        "echo todo > bad.txt",
    );
    let dir = root.path().join("run-train");
    let runner = script_runner();
    let tasks = vec![good, bad];
    let ctx = RunContext::isolated(true);
    let ok = run_with_context(
        RunOptions {
            repo: &repo,
            branch: "integration/train",
            directory: &dir,
            test: "true",
            tasks: &tasks,
            runner: &runner,
            train: true,
            max_train_size: Some(4),
            ..RunOptions::default()
        },
        &ctx,
    )
    .expect("run");
    let result = RunResult { ok, dir };
    assert!(!result.ok);
    assert_eq!(
        result.outcome_of("agent-1"),
        "accepted",
        "{}",
        result.results()
    );
    assert_eq!(result.outcome_of("agent-2"), "tests_failed");
    assert!(branch_has(&repo, "train", "good.txt"));
    assert!(!branch_has(&repo, "train", "bad.txt"));
    assert!(result.field("accept_failures") >= 1);
}

/// The agent directory is writable by the worker. Links it leaves there must
/// not send the coordinator's own writes somewhere else: the collected
/// preflight logs, and the answer to a `.swarm/spawn` request.
#[cfg(unix)]
#[test]
fn links_in_the_agent_directory_never_redirect_preflight_logs_or_spawn_replies() {
    let root = TempDir::new("agent-dir-links");
    let repo = init_repo(root.path());
    let outside = root.path().join("outside");
    fs::create_dir_all(outside.join("requests")).unwrap();
    fs::write(outside.join("victim.txt"), "precious\n").unwrap();
    fs::write(
        outside.join("requests/planted.md"),
        "---\nname: planted\n---\nDo it.\n### SCRIPT\necho planted > planted.txt\n",
    )
    .unwrap();
    // `check.log` becomes a link to a file that does not exist yet,
    // `accept.log` a link to an existing file, and `spawn/` a link to a
    // directory that holds what looks like a request.
    let script = format!(
        "set -e\n\
         echo feature > feature.txt\n\
         sh .swarm/check\n\
         sh .swarm/accept\n\
         ln -s '{o}/created.txt' ../check.log\n\
         ln -s '{o}/victim.txt' ../accept.log\n\
         ln -s '{o}/requests' ../spawn\n\
         sleep 1\n",
        o = outside.display()
    );
    let tasks = [task(
        root.path(),
        "feature",
        "accept: echo accept-ran; test -f feature.txt",
        &script,
    )];
    let result = run(
        root.path(),
        &repo,
        "agent-dir-links",
        "true",
        &tasks,
        false,
        None,
        AssistOptions {
            check_cmd: Some("echo check-ran"),
            max_spawn: 1,
            ..AssistOptions::default()
        },
    );
    assert!(result.ok, "{}", result.results());
    assert_eq!(result.outcome_of("agent-1"), "accepted");
    // Nothing was created or changed outside the run.
    assert_eq!(
        fs::read_to_string(outside.join("victim.txt")).unwrap(),
        "precious\n"
    );
    let mut left: Vec<String> = fs::read_dir(&outside)
        .unwrap()
        .chain(fs::read_dir(outside.join("requests")).unwrap())
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    left.sort();
    assert_eq!(left, ["planted.md", "requests", "victim.txt"]);
    // The linked directory was not taken for a request.
    assert_eq!(result.field("spawned"), 0);
    assert!(!branch_has(&repo, "agent-dir-links", "planted.txt"));
    // The logs were still collected, as real files in the agent directory.
    for name in ["check.log", "accept.log"] {
        let log = result.dir.join("agent-1").join(name);
        assert!(
            fs::symlink_metadata(&log).unwrap().file_type().is_file(),
            "{name}"
        );
        assert!(!fs::read_to_string(&log).unwrap().is_empty(), "{name}");
    }
}

#[test]
fn accept_first_skips_only_the_failing_candidate_gate() {
    for train in [false, true] {
        let root = TempDir::new("accept-first");
        let repo = init_repo(root.path());
        let trace = root.path().join("trace");
        let missing = task(
            root.path(),
            "missing",
            "accept_first: true\naccept: test -f required",
            "touch partial",
        );
        let result = run_acceptance_mode(
            root.path(),
            &repo,
            "early",
            &format!("echo gate >> '{}'", trace.display()),
            &[missing],
            RunOptions {
                train,
                ..Default::default()
            },
        );
        assert!(!result.ok);
        assert_eq!(result.outcome_of("agent-1"), "tests_failed");
        assert_eq!(
            fs::read_to_string(trace).unwrap(),
            "gate\n",
            "baseline only"
        );
        assert_eq!(result.field("accept_first_failures"), 1);
        assert_eq!(result.field("accept_runs"), 0);
        assert!(!branch_has(&repo, "early", "partial"));
    }
}

#[test]
fn accept_first_is_isolated_and_never_replaces_normal_acceptance() {
    for disabled in [false, true] {
        let root = TempDir::new("accept-isolation");
        let repo = init_repo(root.path());
        let feature = task(
            root.path(),
            "feature",
            r#"accept_first: true
accept: if test "$SWARM_ACCEPT_PREFLIGHT" = 1; then test -f feature && touch poison && rm base.txt; else exit 1; fi"#,
            "touch feature",
        );
        let result = run_acceptance_mode(
            root.path(),
            &repo,
            "isolation",
            "test -f base.txt && test ! -e poison",
            &[feature],
            RunOptions {
                assist: AssistOptions {
                    no_accept_preflight: disabled,
                    ..Default::default()
                },
                ..Default::default()
            },
        );
        assert!(!result.ok);
        assert_eq!(result.field("accept_first_runs"), u64::from(!disabled));
        assert_eq!(result.field("accept_first_failures"), 0);
        assert_eq!(result.field("accept_failures"), 1);
    }
}

#[test]
fn codex_exec_dispatch_uses_the_plan_and_honors_task_pins() {
    use std::os::unix::fs::PermissionsExt;
    let root = TempDir::new("codex-effort");
    let repo = init_repo(root.path());
    let program = root.path().join("codex");
    fs::write(
        &program,
        r#"#!/bin/sh
cat >/dev/null
printf '%s\n' "$@" > "$SWARM_WORKER_ID.args"
"#,
    )
    .unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    let runner = vec![
        program.display().to_string(),
        "-a".into(),
        "never".into(),
        "exec".into(),
        "-".into(),
    ];
    let tasks = [
        task(root.path(), "planned", "", "Edit base.txt"),
        task(root.path(), "pinned", "effort: high", "Edit base.txt"),
    ];
    let plan = swarm_queue::plan::analyze_plan(&repo, &tasks).unwrap();
    let result = run_acceptance_mode(
        root.path(),
        &repo,
        "dispatch",
        "true",
        &tasks,
        RunOptions {
            runner: &runner,
            ..Default::default()
        },
    );
    assert!(result.ok, "{}", result.results());
    for (agent, effort) in [
        ("agent-1", plan.tasks[0].recommended_effort.as_str()),
        ("agent-2", "high"),
    ] {
        let args = git_ok(
            &repo,
            &["show", &format!("integration/dispatch:{agent}.args")],
        );
        assert_eq!(
            args.trim(),
            format!("-a\nnever\nexec\n-c\nmodel_reasoning_effort=\"{effort}\"\n-")
        );
    }
}

#[test]
fn train_keeps_passing_peers_together_across_two_preflight_failures() {
    let root = TempDir::new("accept-train-isolation");
    let repo = init_repo(root.path());
    let mut cfg = swarm_queue::config::SwarmConfig::default();
    cfg.calibration.warm_s = 60.0;
    // A failed check can print misleading diagnostics. Only its task ID is
    // reliable. Neither of the incomplete patches should reach the project gate.
    let tasks = [
        task(
            root.path(),
            "first",
            "accept_first: true\naccept: test -f first.rs",
            "touch first.rs",
        ),
        task(
            root.path(),
            "broken",
            "accept_first: true\naccept: echo 'first.rs:1: error: noisy log'; test -f required",
            "touch draft",
        ),
        task(
            root.path(),
            "last",
            "accept_first: true\naccept: test -f last.rs",
            "touch last.rs",
        ),
        task(
            root.path(),
            "missing",
            "accept_first: true\naccept: echo 'last.rs:2: error: misleading'; test -f missing",
            "touch todo",
        ),
    ];
    let result = run_acceptance_mode(
        root.path(),
        &repo,
        "two-misses",
        "test ! -e draft && test ! -e todo",
        &tasks,
        RunOptions {
            train: true,
            jobs: Some(4),
            max_train_size: Some(4),
            swarm_config: Some(cfg),
            ..RunOptions::default()
        },
    );
    assert!(!result.ok);
    let rows = result.results();
    assert!(rows.contains("riders=4"), "{rows}");
    assert_eq!(
        result.field("gates"),
        2,
        "only baseline and passing pair: {rows}"
    );
    assert_eq!(result.field("accept_runs"), 2);
    assert_eq!(result.field("accept_first_failures"), 4);
    for (agent, file, landed) in [
        ("agent-1", "first.rs", true),
        ("agent-2", "draft", false),
        ("agent-3", "last.rs", true),
        ("agent-4", "todo", false),
    ] {
        assert_eq!(branch_has(&repo, "two-misses", file), landed, "{rows}");
        assert_eq!(
            result.outcome_of(agent),
            if landed { "accepted" } else { "tests_failed" }
        );
    }
    let events = fs::read_to_string(result.dir.join("events.jsonl")).unwrap();
    assert!(
        events.contains("landed=2 rejected=2 gate_runs=1 "),
        "{events}"
    );
}
