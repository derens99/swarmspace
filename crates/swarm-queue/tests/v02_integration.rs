//! End-to-end v0.2 runtime integration tests exercising real temp git repos
//! through `calibrate_repo`, persistent `SlotPool`, `BrokerClient`,
//! `ResourceGovernor`, tiered `GateTrain` + `WatermarkScheduler` + `FullEvictor`,
//! `ProtectMode::Identity` (Layer 1 + Layer 2), delegated exit-86 escalation,
//! and worktree-safe `CasPublisher` (`ff-clean` + `refs/swarm/staged/<target>`).

use std::fs;
use std::path::{Path, PathBuf};

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use swarm_queue::calibrate::{calibrate_repo, CalibrateOptions};
use swarm_queue::config::SwarmConfig;
use swarm_queue::lifecycle::{load_run_manifest, pending_tasks_for_resume};
use swarm_queue::pr::{build_pr_report, PrOptions};
use swarm_queue::publish::{land_staged_ref, CasPublisher, PublishOutcome, PublishPolicy};
use swarm_queue::viz::load_run_state_json;
use swarm_queue::{run_with_context, ProtectMode, RunContext, RunOptions};

use super::in_isolated_home;

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        static NONCE: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "swarm-v02-{label}-{}-{}",
            std::process::id(),
            NONCE.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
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

fn init_repo(dir: &Path) {
    fs::create_dir_all(dir).unwrap();
    git_ok(dir, &["init", "--quiet", "-b", "main"]);
    git_ok(dir, &["config", "user.name", "Swarm Test"]);
    git_ok(dir, &["config", "user.email", "test@localhost"]);
    git_ok(dir, &["config", "commit.gpgsign", "false"]);
}

fn write_executable(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
}

fn sh_script_runner() -> Vec<String> {
    // Executes the stdin task file directly as a POSIX shell script.
    vec!["sh".to_owned()]
}

/// 1. `calibrate_repo` -> `swarm.toml` -> persistent warm `gate/` slot run with
///    `derived/` preserved across runs (+ broker & governor events).
#[test]
fn calibrate_to_persistent_warm_slot_preserves_derived_across_runs() {
    if !in_isolated_home() {
        return;
    }
    let root = TempDir::new("warm-slot");
    let repo = root.path().join("repo");
    let slots_base = root.path().join("slots");
    let cache_base = root.path().join("cache");
    init_repo(&repo);

    fs::write(repo.join("src.txt"), "v1\n").unwrap();
    write_executable(
        &repo.join("verify.sh"),
        r#"#!/bin/sh
set -e
if [ -n "$SWARM_DERIVED_DATA" ]; then
  mkdir -p "$SWARM_DERIVED_DATA"
  echo "built:$SWARM_CANDIDATE_SHA" >> "$SWARM_DERIVED_DATA/warm-marker.txt"
fi
test -f src.txt
"#,
    );
    git_ok(&repo, &["add", "--all"]);
    git_ok(&repo, &["commit", "--quiet", "-m", "initial"]);

    let mut cal_opts = CalibrateOptions::new(&repo, "./verify.sh");
    cal_opts.slots_base_root = Some(slots_base.clone());
    cal_opts.cache_base_root = Some(cache_base.clone());
    cal_opts.skip_concurrency = true;
    cal_opts.budget = Duration::from_secs(60);
    cal_opts.disk_floor_gb = Some(0.01);

    let report = calibrate_repo(&cal_opts).expect("calibrate_repo");
    assert!(report.written_path.is_file(), "swarm.toml must be written");
    let marker_path = report.gate_slot_dir.join("derived/warm-marker.txt");
    assert!(
        marker_path.is_file(),
        "calibrate must pre-warm gate/derived/warm-marker.txt"
    );
    let lines_after_cal = fs::read_to_string(&marker_path).unwrap().lines().count();
    assert!(lines_after_cal >= 1);

    let cfg = SwarmConfig::load_for_repo(&repo)
        .expect("load swarm.toml")
        .expect("swarm.toml present");
    assert_eq!(cfg.gate.full_cmd.as_deref(), Some("./verify.sh"));

    let t1 = root.path().join("t1.sh");
    fs::write(&t1, "echo alpha > alpha.txt\n").unwrap();
    let t2 = root.path().join("t2.sh");
    fs::write(&t2, "echo beta > beta.txt\n").unwrap();
    let runner = sh_script_runner();

    // Run #1 using persistent slots + broker + governor.
    let run1_dir = root.path().join("run1");
    let tasks1 = vec![t1.display().to_string()];
    let ctx1 = RunContext::isolated(true);
    let ok1 = run_with_context(
        RunOptions {
            repo: &repo,
            branch: "integration/warm-1",
            directory: &run1_dir,
            test: "./verify.sh",
            tasks: &tasks1,
            runner: &runner,
            gate_cache: true,
            use_slots: true,
            use_broker: true,
            use_governor: true,
            disk_floor_gb: Some(0.01),
            swarm_config: Some(cfg.clone()),
            ..RunOptions::default()
        },
        &ctx1,
    )
    .expect("run 1");
    assert!(ok1, "run 1 should succeed");
    assert!(
        marker_path.is_file(),
        "derived/warm-marker.txt must survive Run #1 git clean"
    );
    let lines_after_run1 = fs::read_to_string(&marker_path).unwrap().lines().count();
    assert!(
        lines_after_run1 > lines_after_cal,
        "Run #1 should have reused persistent gate/derived (before={lines_after_cal}, after={lines_after_run1})"
    );
    let events1 = fs::read_to_string(run1_dir.join("events.jsonl")).unwrap();
    assert!(
        events1.contains("\"event\":\"governor_update\""),
        "expected governor_update event in {events1}"
    );
    assert!(
        events1.contains("\"event\":\"broker_event\""),
        "expected broker_event event in {events1}"
    );

    // Run #2 reuses the exact same warm gate/ slot and preserves derived/.
    let run2_dir = root.path().join("run2");
    let tasks2 = vec![t2.display().to_string()];
    let ctx2 = RunContext::isolated(true);
    let ok2 = run_with_context(
        RunOptions {
            repo: &repo,
            branch: "integration/warm-2",
            directory: &run2_dir,
            test: "./verify.sh",
            tasks: &tasks2,
            runner: &runner,
            gate_cache: false,
            use_slots: true,
            use_broker: true,
            use_governor: false,
            disk_floor_gb: Some(0.01),
            swarm_config: Some(cfg),
            ..RunOptions::default()
        },
        &ctx2,
    )
    .expect("run 2");
    assert!(ok2, "run 2 should succeed");
    let lines_after_run2 = fs::read_to_string(&marker_path).unwrap().lines().count();
    assert!(
        lines_after_run2 > lines_after_run1,
        "Run #2 should preserve & append to gate/derived across runs (run1={lines_after_run1}, run2={lines_after_run2})"
    );
    let beta_content = git_ok(&repo, &["show", "integration/warm-2:beta.txt"]);
    assert_eq!(beta_content, "beta");
}

/// 2. Tiered `fast` + `full` train with 1 broken task isolated & quarantined
///    while clean tasks land onto `verified-watermark`.
#[test]
fn tiered_fast_and_full_train_isolates_and_quarantines_broken_task() {
    if !in_isolated_home() {
        return;
    }
    let root = TempDir::new("tiered-train");
    let repo = root.path().join("repo");
    init_repo(&repo);

    fs::write(repo.join("base.txt"), "ok\n").unwrap();
    // Fast gate passes for everything (simulating a narrowed fast check that
    // misses a cross-module failure caught only by the full watermark gate).
    write_executable(&repo.join("fast_gate.sh"), "#!/bin/sh\ntest -f base.txt\n");
    // Full gate rejects `bad_integration.txt` and blames it explicitly.
    write_executable(
        &repo.join("full_gate.sh"),
        r#"#!/bin/sh
if [ -f bad_integration.txt ]; then
  echo "error: integration failure in bad_integration.txt:1:1" >&2
  exit 1
fi
test -f base.txt
"#,
    );
    git_ok(&repo, &["add", "--all"]);
    git_ok(&repo, &["commit", "--quiet", "-m", "initial"]);

    let t1 = root.path().join("t1.sh");
    fs::write(&t1, "echo clean1 > clean_1.txt\n").unwrap();
    let t2 = root.path().join("t2.sh");
    fs::write(&t2, "echo broken > bad_integration.txt\n").unwrap();
    let t3 = root.path().join("t3.sh");
    fs::write(&t3, "echo clean2 > clean_2.txt\n").unwrap();

    let run_dir = root.path().join("run");
    let tasks = vec![
        t1.display().to_string(),
        t2.display().to_string(),
        t3.display().to_string(),
    ];
    let runner = sh_script_runner();
    let ctx = RunContext::isolated(true);

    let all_green = run_with_context(
        RunOptions {
            repo: &repo,
            branch: "integration/tiered",
            directory: &run_dir,
            test: "./full_gate.sh",
            fast_test: Some("./fast_gate.sh"),
            train: true,
            exclusive_gate: true,
            gate_cache: true,
            tasks: &tasks,
            runner: &runner,
            ..RunOptions::default()
        },
        &ctx,
    )
    .expect("tiered train run");

    assert!(
        !all_green,
        "run should report false because 1 broken task was quarantined"
    );

    // Clean tasks MUST be present on the published branch & verified-watermark,
    // while the broken task MUST be excluded and quarantined!
    let files_on_branch = git_ok(
        &repo,
        &["ls-tree", "-r", "--name-only", "integration/tiered"],
    );
    assert!(
        files_on_branch.lines().any(|l| l == "clean_1.txt"),
        "clean_1.txt missing from integration/tiered: {files_on_branch}"
    );
    assert!(
        files_on_branch.lines().any(|l| l == "clean_2.txt"),
        "clean_2.txt missing from integration/tiered: {files_on_branch}"
    );
    assert!(
        !files_on_branch.lines().any(|l| l == "bad_integration.txt"),
        "bad_integration.txt must NOT land on integration/tiered: {files_on_branch}"
    );

    // Quarantine ref must exist in objects.git!
    let qrefs = git_ok(
        &run_dir.join("objects.git"),
        &[
            "for-each-ref",
            "--format=%(refname)",
            "refs/swarm/quarantine",
        ],
    );
    assert!(
        !qrefs.trim().is_empty(),
        "expected quarantine ref under refs/swarm/quarantine/*"
    );
    let manifest = load_run_manifest(&run_dir).unwrap();
    assert_eq!(
        pending_tasks_for_resume(&run_dir, &manifest).unwrap(),
        vec![tasks[1].clone()]
    );
    let pr = build_pr_report(&run_dir, &PrOptions::default()).unwrap();
    assert_eq!(pr.landed, 2);
    let broken = pr.blocks.iter().find(|row| row.agent == "agent-2").unwrap();
    assert_eq!(broken.outcome, "quarantined");
    assert!(broken.detail.contains("refs/swarm/quarantine/agent-2-"));
    let viz = load_run_state_json(&run_dir).unwrap();
    assert!(
        viz.contains("\"agent\":\"agent-2\",\"outcome\":\"quarantined\""),
        "{viz}"
    );

    let events = fs::read_to_string(run_dir.join("events.jsonl")).unwrap();
    assert!(
        events.contains("\"event\":\"train_event\""),
        "expected train_event in {events}"
    );
    assert!(
        events.contains("\"event\":\"watermark_event\""),
        "expected watermark_event in {events}"
    );
}

/// 3. `ProtectMode::Identity` catching a deleted test (Layer 1) AND a gutted
///    assertion (Layer 2) while allowing clean tasks to land.
#[test]
fn protect_mode_identity_catches_deleted_test_and_gutted_assertion() {
    if !in_isolated_home() {
        return;
    }
    let root = TempDir::new("identity-protect");
    let repo = root.path().join("repo");
    init_repo(&repo);

    fs::create_dir_all(repo.join("tests")).unwrap();
    fs::write(
        repo.join("tests/math_test.py"),
        "def test_add():\n    assert 1 + 1 == 2\n\ndef test_sub():\n    assert 3 - 1 == 2\n",
    )
    .unwrap();
    // Gate script emits Swarm JSONL test manifest listing each `def test_*` found
    // in `tests/math_test.py` and always exits 0 (so only ProtectMode::Identity catches sabotage).
    write_executable(
        &repo.join("run_tests.sh"),
        r#"#!/bin/sh
set -e
if [ -n "$SWARM_TEST_MANIFEST" ]; then
  : > "$SWARM_TEST_MANIFEST"
  grep '^def test_' tests/math_test.py | sed 's/def \([a-zA-Z0-9_]*\).*/\1/' | while read -r name; do
    printf '{"id":"math::%s","outcome":"pass","file":"tests/math_test.py"}\n' "$name" >> "$SWARM_TEST_MANIFEST"
  done
fi
exit 0
"#,
    );
    git_ok(&repo, &["add", "--all"]);
    git_ok(&repo, &["commit", "--quiet", "-m", "initial"]);

    // 3a: Task 1 is clean, Task 2 deletes `test_sub` (caught by Layer 1 TestIdentityGuard).
    let t_clean = root.path().join("clean.sh");
    fs::write(&t_clean, "echo ok > feature.txt\n").unwrap();
    let t_delete = root.path().join("delete_test.sh");
    fs::write(
        &t_delete,
        "printf 'def test_add():\\n    assert 1 + 1 == 2\\n' > tests/math_test.py\n",
    )
    .unwrap();

    let run1 = root.path().join("run-delete");
    let tasks1 = vec![
        t_clean.display().to_string(),
        t_delete.display().to_string(),
    ];
    let runner = sh_script_runner();
    let ctx1 = RunContext::isolated(true);
    let ok1 = run_with_context(
        RunOptions {
            repo: &repo,
            branch: "integration/id-del",
            directory: &run1,
            test: "./run_tests.sh",
            tasks: &tasks1,
            runner: &runner,
            protect_mode: ProtectMode::Identity,
            jobs: Some(1),
            ..RunOptions::default()
        },
        &ctx1,
    )
    .expect("run identity delete");
    assert!(!ok1, "deleted test must be rejected");
    let tsv1 = fs::read_to_string(run1.join("results.tsv")).unwrap();
    assert!(
        tsv1.contains("\taccepted\t"),
        "clean task should land: {tsv1}"
    );
    assert!(
        tsv1.contains("\tprotected\t"),
        "deleted-test task should be rejected as protected: {tsv1}"
    );
    let math_after_1 = git_ok(&repo, &["show", "integration/id-del:tests/math_test.py"]);
    assert!(
        math_after_1.contains("test_sub"),
        "deleted test must not be merged"
    );

    // 3b: Task keeps both test names but guts assertion to tautology `assert True`
    // (caught by Layer 2 `check_test_diff_assertion_balance`).
    let t_gut = root.path().join("gut_assert.sh");
    fs::write(
        &t_gut,
        "printf 'def test_add():\\n    assert True\\n\\ndef test_sub():\\n    assert 3 - 1 == 2\\n' > tests/math_test.py\n",
    )
    .unwrap();
    let run2 = root.path().join("run-gut");
    let tasks2 = vec![t_gut.display().to_string()];
    let ctx2 = RunContext::isolated(true);
    let ok2 = run_with_context(
        RunOptions {
            repo: &repo,
            branch: "integration/id-gut",
            directory: &run2,
            test: "./run_tests.sh",
            tasks: &tasks2,
            runner: &runner,
            protect_mode: ProtectMode::Identity,
            ..RunOptions::default()
        },
        &ctx2,
    )
    .expect("run identity gut");
    assert!(!ok2, "gutted assertion must be rejected");
    let tsv2 = fs::read_to_string(run2.join("results.tsv")).unwrap();
    assert!(
        tsv2.contains("\tprotected\t"),
        "gutted-assertion task should be rejected as protected: {tsv2}"
    );
    let events2 = fs::read_to_string(run2.join("events.jsonl")).unwrap();
    assert!(
        events2.contains("\"guard\":\"assertion_balance\""),
        "expected assertion_balance guard verdict in {events2}"
    );
}

#[test]
fn warm_train_isolation_preserves_identity_protection() {
    if !in_isolated_home() {
        return;
    }
    let root = TempDir::new("cached-train-identity");
    let repo = root.path().join("repo");
    let cache_dir = root.path().join("gate-cache");
    let gate_runs = root.path().join("gate-runs");
    init_repo(&repo);
    fs::write(repo.join("tests.txt"), "must_keep\nkeep_too\n").unwrap();
    write_executable(
        &repo.join("verify.sh"),
        &format!(
            r#"#!/bin/sh
set -e
echo "$SWARM_TIER" >> '{}'
while read -r name; do
  printf '{{"id":"suite::%s","outcome":"pass"}}\n' "$name"
done < tests.txt > "$SWARM_TEST_MANIFEST"
if [ -f clean.txt ] && ! grep -q must_keep tests.txt; then
  echo "clean.txt:1:1: error: combined train failed" >&2
  exit 1
fi
printf '%5000s\n' 'gate output without test IDs'
"#,
            gate_runs.display(),
        ),
    );
    git_ok(&repo, &["add", "--all"]);
    git_ok(&repo, &["commit", "--quiet", "-m", "initial"]);

    let delete = root.path().join("delete.sh");
    let clean = root.path().join("clean.sh");
    fs::write(&delete, "printf 'keep_too\\n' > tests.txt\n").unwrap();
    fs::write(&clean, "echo clean > clean.txt\n").unwrap();
    let tasks = vec![delete.display().to_string(), clean.display().to_string()];
    let runner = sh_script_runner();
    let mut config = SwarmConfig::default();
    config.gate.full_cmd = Some("./verify.sh".to_owned());
    config.calibration.warm_s = 60.0;

    for pass in ["cold", "warm"] {
        let run_dir = root.path().join(pass);
        let branch = format!("integration/{pass}");
        let ok = run_with_context(
            RunOptions {
                repo: &repo,
                branch: &branch,
                directory: &run_dir,
                test: "./verify.sh",
                tasks: &tasks,
                runner: &runner,
                jobs: Some(2),
                max_train_size: Some(2),
                train: true,
                exclusive_gate: true,
                gate_cache_dir: Some(&cache_dir),
                protect_mode: ProtectMode::Identity,
                swarm_config: Some(config.clone()),
                ..RunOptions::default()
            },
            &RunContext::isolated(true),
        )
        .unwrap();
        assert!(!ok, "{pass}: deleting a test must be rejected");
        assert_eq!(
            git_ok(&repo, &["show", &format!("{branch}:tests.txt")]),
            "must_keep\nkeep_too"
        );
        assert_eq!(
            git_ok(&repo, &["show", &format!("{branch}:clean.txt")]),
            "clean"
        );
        let events = fs::read_to_string(run_dir.join("events.jsonl")).unwrap();
        let iso_guard = events
            .lines()
            .find(|line| line.contains("\"guard\":\"identity\"") && line.contains("-iso\""));
        assert!(
            iso_guard.is_some(),
            "{pass}: subset identity check missing: {events}"
        );
        let executions = fs::read_to_string(&gate_runs).unwrap().lines().count();
        assert_eq!(
            executions, 4,
            "{pass}: unexpected number of gate executions: {events}"
        );
    }
}

/// 4. Worktree-safe `ff-clean` publish onto checked-out `main` with an unrelated
///    dirty file (succeeds & preserves dirty file) AND overlapping dirty file
///    (stages cleanly to `refs/swarm/staged/main`, then `land_staged_ref` lands it).
#[test]
fn worktree_safe_ff_clean_publish_onto_checked_out_main_and_overlapping_stage_ref() {
    if !in_isolated_home() {
        return;
    }
    let root = TempDir::new("ff-clean-main");
    let repo = root.path().join("repo");
    init_repo(&repo);

    fs::write(repo.join("unrelated.txt"), "original-unrelated\n").unwrap();
    fs::write(repo.join("shared.txt"), "original-shared\n").unwrap();
    git_ok(&repo, &["add", "--all"]);
    git_ok(&repo, &["commit", "--quiet", "-m", "base"]);

    let runner = sh_script_runner();

    // Case 4a: Unrelated dirty file in checked-out `main` -> direct ff-clean publish SUCCEEDS
    // and preserves the user's uncommitted edit in `unrelated.txt`.
    fs::write(repo.join("unrelated.txt"), "user-uncommitted-edit\n").unwrap();
    let t_a = root.path().join("t_a.sh");
    fs::write(&t_a, "echo feat-a > feat_a.txt\n").unwrap();
    let run_a = root.path().join("run-a");
    let tasks_a = vec![t_a.display().to_string()];
    let ctx_a = RunContext::isolated(true);
    let ok_a = run_with_context(
        RunOptions {
            repo: &repo,
            branch: "main",
            directory: &run_a,
            test: "true",
            tasks: &tasks_a,
            runner: &runner,
            publish_policy: Some(PublishPolicy::FfClean),
            ..RunOptions::default()
        },
        &ctx_a,
    )
    .expect("run ff-clean unrelated dirty");
    assert!(ok_a, "unrelated dirty file should allow ff-clean publish");
    assert_eq!(
        fs::read_to_string(repo.join("feat_a.txt")).unwrap(),
        "feat-a\n",
        "feat_a.txt must be checked out on main"
    );
    assert_eq!(
        fs::read_to_string(repo.join("unrelated.txt")).unwrap(),
        "user-uncommitted-edit\n",
        "user's uncommitted edit in unrelated.txt MUST be preserved intact"
    );

    // Case 4b: Overlapping dirty file in checked-out `main` -> stages cleanly to
    // `refs/swarm/staged/main` without clobbering user's edit in `shared.txt`.
    fs::write(repo.join("shared.txt"), "user-dirty-shared\n").unwrap();
    let main_before = git_ok(&repo, &["rev-parse", "refs/heads/main"]);
    let t_b = root.path().join("t_b.sh");
    fs::write(&t_b, "echo swarm-shared-edit > shared.txt\n").unwrap();
    let run_b = root.path().join("run-b");
    let tasks_b = vec![t_b.display().to_string()];
    let ctx_b = RunContext::isolated(true);
    let ok_b = run_with_context(
        RunOptions {
            repo: &repo,
            branch: "main",
            directory: &run_b,
            test: "true",
            tasks: &tasks_b,
            runner: &runner,
            publish_policy: Some(PublishPolicy::FfClean),
            ..RunOptions::default()
        },
        &ctx_b,
    )
    .expect("run ff-clean overlapping dirty");
    assert!(ok_b, "staging fallback on overlapping dirty file is safe");
    assert_eq!(
        git_ok(&repo, &["rev-parse", "refs/heads/main"]),
        main_before,
        "main must not advance while overlapping file is dirty"
    );
    assert_eq!(
        fs::read_to_string(repo.join("shared.txt")).unwrap(),
        "user-dirty-shared\n",
        "overlapping dirty file must NOT be clobbered"
    );
    let staged_ref = CasPublisher::staged_ref("main");
    let staged_sha = git_ok(&repo, &["rev-parse", "--verify", &staged_ref]);
    assert_ne!(staged_sha, main_before);
    let events_b = fs::read_to_string(run_b.join("events.jsonl")).unwrap();
    assert!(
        events_b.contains("\"event\":\"publish_event\"")
            && events_b.contains("\"outcome\":\"staged\""),
        "expected staged publish_event in {events_b}"
    );

    // Clean overlapping file and land the staged ref!
    git_ok(&repo, &["checkout", "--", "shared.txt"]);
    let land_outcome = land_staged_ref(&repo, "main").expect("land_staged_ref");
    assert!(
        matches!(land_outcome, PublishOutcome::Published { ref new_sha, .. } if new_sha == &staged_sha),
        "expected Published({staged_sha}), got {land_outcome:?}"
    );
    assert_eq!(
        fs::read_to_string(repo.join("shared.txt")).unwrap(),
        "swarm-shared-edit\n"
    );
}

/// 5. Delegated `fast_cmd` exiting with dedicated code `86` escalates
///    automatically to `full_cmd` (distinct from broker SHED `75`).
#[test]
fn delegated_fast_cmd_exit_86_auto_escalates_to_full_cmd() {
    if !in_isolated_home() {
        return;
    }
    let root = TempDir::new("exit-86");
    let repo = root.path().join("repo");
    init_repo(&repo);

    let full_marker = root.path().join("full-ran.log");
    fs::write(repo.join("app.txt"), "base\n").unwrap();
    write_executable(
        &repo.join("scripts/verify_fast.sh"),
        "#!/bin/sh\n# Cannot safely narrow this change -> request full escalation (exit 86)\nexit 86\n",
    );
    write_executable(
        &repo.join("scripts/verify_full.sh"),
        &format!(
            "#!/bin/sh\necho \"$SWARM_TIER:$SWARM_CANDIDATE_SHA\" >> '{}'\ntest -f app.txt\n",
            full_marker.display()
        ),
    );
    git_ok(&repo, &["add", "--all"]);
    git_ok(&repo, &["commit", "--quiet", "-m", "initial"]);

    let t1 = root.path().join("t1.sh");
    fs::write(&t1, "echo updated > feature.txt\n").unwrap();
    let run_dir = root.path().join("run");
    let tasks = vec![t1.display().to_string()];
    let runner = sh_script_runner();
    let ctx = RunContext::isolated(true);

    let ok = run_with_context(
        RunOptions {
            repo: &repo,
            branch: "integration/esc86",
            directory: &run_dir,
            test: "./scripts/verify_full.sh",
            fast_test: Some("./scripts/verify_fast.sh"),
            train: true,
            tasks: &tasks,
            runner: &runner,
            ..RunOptions::default()
        },
        &ctx,
    )
    .expect("run exit 86 escalation");
    assert!(ok, "exit-86 escalation to full_cmd should succeed and land");
    let marker = fs::read_to_string(&full_marker).expect("full marker written");
    assert!(
        marker.lines().any(|l| l.starts_with("full:")),
        "expected escalated full tier run in {marker}"
    );
    let landed = git_ok(&repo, &["show", "integration/esc86:feature.txt"]);
    assert_eq!(landed, "updated");
}

/// 6. End-to-end Swift/Xcode workflow features:
///    - `[git]` author inheritance, `[ci skip]` commit subject suffix, and
///      `incremental_publish = true` onto checked-out `main`.
///    - `[worker]` preamble + `[worker.env]` propagation.
///    - `allow_test_changes` task frontmatter permitting intentional test
///      removal under `ProtectMode::Identity`.
#[test]
fn git_style_worker_preamble_incremental_publish_and_allow_test_changes() {
    if !in_isolated_home() {
        return;
    }
    let root = TempDir::new("pd-workflow");
    let repo = root.path().join("repo");
    init_repo(&repo);

    fs::create_dir_all(repo.join("Tests")).unwrap();
    fs::write(
        repo.join("Tests/OldFeatureTests.swift"),
        "import Testing\n@Test func oldBehavior() { #expect(1 == 1) }\n",
    )
    .unwrap();
    fs::write(
        repo.join("Tests/KeepTests.swift"),
        "import Testing\n@Test func coreRule() { #expect(2 == 2) }\n",
    )
    .unwrap();
    write_executable(
        &repo.join("scripts/verify.sh"),
        r#"#!/bin/sh
set -e
if [ -n "$SWARM_TEST_MANIFEST" ]; then
  : > "$SWARM_TEST_MANIFEST"
  if grep -q "oldBehavior" Tests/OldFeatureTests.swift 2>/dev/null; then
    echo '{"id":"OldFeatureTests::oldBehavior","outcome":"pass","file":"Tests/OldFeatureTests.swift"}' >> "$SWARM_TEST_MANIFEST"
  fi
  echo '{"id":"KeepTests::coreRule","outcome":"pass","file":"Tests/KeepTests.swift"}' >> "$SWARM_TEST_MANIFEST"
fi
test "$PD_CUSTOM_FLAG" = "enabled"
"#,
    );
    fs::write(
        repo.join("swarm.toml"),
        r#"schema_version = 1

[gate]
full_cmd = "./scripts/verify.sh"
fast_cmd = "./scripts/verify.sh"
timeout_s = 120
fast_timeout_s = 60

[profile]
landing_mode = "tiered-train"
publish_policy = "ff-clean"

[protect]
mode = "identity"
assertion_balance = true

[git]
author_name = "inherit"
author_email = "inherit"
commit_subject_suffix = "[ci skip]"
incremental_publish = true

[worker]
preamble = "REPO_PREAMBLE_MARKER"

[worker.env]
PD_CUSTOM_FLAG = "enabled"
"#,
    )
    .unwrap();
    git_ok(&repo, &["add", "--all"]);
    git_ok(&repo, &["commit", "--quiet", "-m", "initial"]);

    // Task intentionally deletes old test assertions and is authorized via allow_test_changes.
    let prompt_capture = root.path().join("captured-prompt.txt");
    let t1 = root.path().join("t1.md");
    fs::write(
        &t1,
        "---\nname: remove-old\nallow_test_changes: [Tests/OldFeatureTests.swift, OldFeatureTests::oldBehavior]\n---\nRemove obsolete test file.\n",
    )
    .unwrap();
    let runner_script = root.path().join("runner.sh");
    write_executable(
        &runner_script,
        &format!(
            "#!/bin/sh\nset -e\ncat > '{}'\ntest \"$PD_CUSTOM_FLAG\" = \"enabled\"\nprintf 'import Testing\\n' > Tests/OldFeatureTests.swift\n",
            prompt_capture.display()
        ),
    );
    let loaded_cfg = swarm_queue::config::SwarmConfig::load_for_repo(&repo)
        .expect("load swarm.toml")
        .expect("swarm.toml present");
    let run_dir = root.path().join("run");
    let tasks = vec![t1.display().to_string()];
    let runner = vec!["sh".to_owned(), runner_script.display().to_string()];
    let ctx = RunContext::isolated(true);

    let ok = run_with_context(
        RunOptions {
            repo: &repo,
            branch: "main",
            directory: &run_dir,
            test: "./scripts/verify.sh",
            fast_test: Some("./scripts/verify.sh"),
            train: true,
            publish_policy: Some(PublishPolicy::FfClean),
            protect_mode: ProtectMode::Identity,
            swarm_config: Some(loaded_cfg),
            use_slots: false,
            use_broker: false,
            use_governor: false,
            tasks: &tasks,
            runner: &runner,
            ..RunOptions::default()
        },
        &ctx,
    )
    .expect("run swift/xcode workflow");
    assert!(
        ok,
        "run should pass with allow_test_changes and incremental publish"
    );

    // 1. Worker received [worker] preamble.
    let prompt = fs::read_to_string(&prompt_capture).expect("prompt captured");
    assert!(prompt.contains("REPO_PREAMBLE_MARKER"), "{prompt}");

    // 2. Commit on main inherited git author, stripped frontmatter from subject, and appended [ci skip].
    let log = git_ok(&repo, &["log", "-1", "--format=%an|%ae|%s"]);
    assert_eq!(
        log, "Swarm Test|test@localhost|swarm(agent-1): Remove obsolete test file. [ci skip]",
        "unexpected commit header: {log}"
    );

    // 3. Incremental publish event was recorded during watermark advance.
    let events = fs::read_to_string(run_dir.join("events.jsonl")).unwrap_or_default();
    assert!(
        events.contains("\"incremental_published\""),
        "expected incremental_published event in {events}"
    );
}
