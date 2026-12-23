//! Integration tests for warm checkpoints, the copy-on-write gate pool and
//! hedged rescue on real temporary Git repositories.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use swarm_coord::{ConflictReason, LinearizeVerdict};
use swarm_queue::gate_pool::{
    extract_dep_cone, in_memory_merge_tree, GatePool, WarmCheckpointManager,
};
use swarm_queue::hedge::{build_rescue_packet, HedgeRace, Racer};

static TMP_NONCE: AtomicU64 = AtomicU64::new(1);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        let nonce = TMP_NONCE.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "swarm-scale-test-{}-{}-{label}",
            std::process::id(),
            nonce
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn git_ok(dir: &Path, args: &[&str]) -> String {
    let mut cmd = swarm_queue::process::git_command(dir);
    for key in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_PREFIX",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    ] {
        cmd.env_remove(key);
    }
    let out = cmd
        .args([
            "-c",
            "user.name=SwarmTest",
            "-c",
            "user.email=test@localhost",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .output()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {:?} failed in {}:\nstdout: {}\nstderr: {}",
        args,
        dir.display(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn init_repo(dir: &Path, files: &[(&str, &str)]) -> String {
    fs::create_dir_all(dir).expect("mkdir repo");
    git_ok(dir, &["init", "--quiet"]);
    for (rel, content) in files {
        let full = dir.join(rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).expect("mkdir parent");
        }
        fs::write(&full, content).expect("write file");
    }
    git_ok(dir, &["add", "--all"]);
    git_ok(dir, &["commit", "--quiet", "-m", "initial"]);
    git_ok(dir, &["rev-parse", "HEAD"])
}

fn commit_change(dir: &Path, base: &str, rel: &str, content: &str, msg: &str) -> String {
    git_ok(dir, &["checkout", "--quiet", "--force", "--detach", base]);
    let full = dir.join(rel);
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent).expect("mkdir parent");
    }
    fs::write(&full, content).expect("write changed file");
    git_ok(dir, &["add", "--all"]);
    git_ok(dir, &["commit", "--quiet", "-m", msg]);
    git_ok(dir, &["rev-parse", "HEAD"])
}

#[test]
fn warm_checkpoint_seeds_cow_and_rebases_cargo_paths() {
    let tmp = TempDir::new("warm-cow");
    let run_dir = tmp.path().join("run");
    let warm_dir = run_dir.join("integration");
    fs::create_dir_all(warm_dir.join("src")).unwrap();
    fs::create_dir_all(warm_dir.join("target/debug/.fingerprint/demo-abc")).unwrap();
    fs::create_dir_all(warm_dir.join("target/debug/deps")).unwrap();

    fs::write(warm_dir.join("src/lib.rs"), "pub fn base() -> u32 { 1 }\n").unwrap();

    let warm_str = warm_dir.display().to_string();
    let fp_path = warm_dir.join("target/debug/.fingerprint/demo-abc/lib-demo.json");
    let dep_path = warm_dir.join("target/debug/deps/demo.d");
    let bin_path = warm_dir.join("target/debug/deps/libdemo.rlib");

    fs::write(
        &fp_path,
        format!(
            r#"{{"rustc":123,"path":"{warm_str}/src/lib.rs","out":"{warm_str}/target/debug"}}"#
        ),
    )
    .unwrap();
    fs::write(
        &dep_path,
        format!("{warm_str}/target/debug/deps/libdemo.rlib: {warm_str}/src/lib.rs\n"),
    )
    .unwrap();
    let binary_payload = b"\x7fELF\x00\x01binary-rlib-content\x00";
    fs::write(&bin_path, binary_payload).unwrap();

    let orig_fp_mtime = fs::metadata(&fp_path).unwrap().modified().unwrap();
    let orig_dep_mtime = fs::metadata(&dep_path).unwrap().modified().unwrap();

    let mut mgr = WarmCheckpointManager::new(&run_dir, 2);
    let published_base = mgr.publish_tip("tip_base_001", &warm_dir).unwrap();
    assert!(published_base.is_dir());
    assert_eq!(mgr.latest_tip(), Some("tip_base_001"));
    assert!(mgr.has_checkpoint("tip_base_001").unwrap());

    // Sleep briefly so a non-mtime-preserving write would produce a distinct timestamp.
    thread::sleep(Duration::from_millis(25));

    let worker_dst = run_dir.join("agent-1/tree");
    let stats = mgr
        .seed_checkout("tip_base_001", &warm_dir, &worker_dst)
        .unwrap();
    assert_eq!(stats.files_rewritten, 2);
    assert!(stats.bytes_replaced > 0);

    let worker_str = worker_dst.display().to_string();
    let worker_fp = worker_dst.join("target/debug/.fingerprint/demo-abc/lib-demo.json");
    let worker_dep = worker_dst.join("target/debug/deps/demo.d");
    let worker_bin = worker_dst.join("target/debug/deps/libdemo.rlib");

    let fp_text = fs::read_to_string(&worker_fp).unwrap();
    let dep_text = fs::read_to_string(&worker_dep).unwrap();
    assert!(fp_text.contains(&worker_str), "fp not rebased: {fp_text}");
    assert!(
        !fp_text.contains(&warm_str),
        "stale warm path left in fp: {fp_text}"
    );
    assert!(
        dep_text.contains(&worker_str),
        "dep not rebased: {dep_text}"
    );
    assert!(
        !dep_text.contains(&warm_str),
        "stale warm path left in dep: {dep_text}"
    );
    assert_eq!(fs::read(&worker_bin).unwrap(), binary_payload);

    // Mtimes on rewritten Cargo metadata files must be preserved so Cargo stays warm.
    assert_eq!(
        fs::metadata(&worker_fp).unwrap().modified().unwrap(),
        orig_fp_mtime
    );
    assert_eq!(
        fs::metadata(&worker_dep).unwrap().modified().unwrap(),
        orig_dep_mtime
    );

    // Simulate a failed gate checkout: mutate and discard without touching checkpoints.
    let failed_gate = run_dir.join("gate-failed");
    mgr.seed_checkout("tip_base_001", &warm_dir, &failed_gate)
        .unwrap();
    fs::write(failed_gate.join("src/lib.rs"), "BROKEN CODE").unwrap();
    WarmCheckpointManager::discard_checkout(&failed_gate).unwrap();
    assert!(!failed_gate.exists());
    // Checkpoint remains immutable and still matches baseline source!
    assert_eq!(
        fs::read_to_string(published_base.join("src/lib.rs")).unwrap(),
        "pub fn base() -> u32 { 1 }\n"
    );
    assert!(!mgr.has_checkpoint("failed_gate_sha").unwrap());

    // Cadence refresh (`refresh_every = 2`): landing 1 defers, landing 2 publishes & prunes old tip.
    let kept_path = mgr.publish_tip("tip_land_002", &warm_dir).unwrap();
    assert_eq!(kept_path, published_base);
    assert!(!mgr.has_checkpoint("tip_land_002").unwrap());

    let published_next = mgr.publish_tip("tip_land_003", &warm_dir).unwrap();
    assert!(published_next.is_dir());
    assert_eq!(mgr.latest_tip(), Some("tip_land_003"));
    assert!(mgr.has_checkpoint("tip_land_003").unwrap());
    assert!(
        !mgr.has_checkpoint("tip_base_001").unwrap(),
        "old checkpoint should have been pruned"
    );
}

#[test]
fn gate_pool_disjoint_tictoc_lanes_and_in_memory_merge_tree() {
    let tmp = TempDir::new("gate-pool");
    let repo = tmp.path().join("repo");
    let base = init_repo(
        &repo,
        &[
            ("src/lib.rs", "pub mod alpha;\npub mod beta;\npub mod config;\npub mod checkout;\n"),
            ("src/alpha.rs", "pub fn alpha_val() -> u32 {\n    1\n}\n"),
            ("src/beta.rs", "pub fn beta_val() -> u32 {\n    2\n}\n"),
            ("src/config.rs", "pub fn tax_rate() -> u32 {\n    5\n}\n"),
            (
                "src/checkout.rs",
                "use crate::config::tax_rate;\n\npub fn total(x: u32) -> u32 {\n    x + tax_rate()\n}\n",
            ),
        ],
    );

    // Two completely disjoint commits on `alpha.rs` and `beta.rs`.
    let alpha_commit = commit_change(
        &repo,
        &base,
        "src/alpha.rs",
        "pub fn alpha_val() -> u32 {\n    10\n}\n\npub fn alpha_helper() -> u32 { 99 }\n",
        "update alpha",
    );
    let beta_commit = commit_change(
        &repo,
        &base,
        "src/beta.rs",
        "pub fn beta_val() -> u32 {\n    20\n}\n\npub fn beta_helper() -> u32 { 88 }\n",
        "update beta",
    );

    // Conflicting edit to `src/alpha.rs` on the same lines.
    let alpha_conflict = commit_change(
        &repo,
        &base,
        "src/alpha.rs",
        "pub fn alpha_val() -> u32 {\n    777\n}\n",
        "conflicting alpha",
    );

    // Write-skew pair: checkout reads `src/config.rs`, while config_commit mutates `src/config.rs`.
    let checkout_commit = commit_change(
        &repo,
        &base,
        "src/checkout.rs",
        "use crate::config::tax_rate;\n\npub fn total(x: u32) -> u32 {\n    x * 2 + tax_rate()\n}\n",
        "update checkout reading config",
    );
    let config_commit = commit_change(
        &repo,
        &base,
        "src/config.rs",
        "pub fn tax_rate() -> u32 {\n    12\n}\n",
        "mutate config tax_rate",
    );

    // Reset working tree to base and verify in-memory merge-tree works without touching worktree.
    git_ok(
        &repo,
        &["checkout", "--quiet", "--force", "--detach", &base],
    );
    let merged_tree = in_memory_merge_tree(&repo, &base, &alpha_commit, &beta_commit).unwrap();
    assert!(
        merged_tree.is_some(),
        "disjoint commits must merge cleanly in-memory"
    );
    let conflict_tree = in_memory_merge_tree(&repo, &base, &alpha_commit, &alpha_conflict).unwrap();
    assert!(
        conflict_tree.is_none(),
        "conflicting edits must report Ok(None)"
    );
    // Working tree HEAD is still untouched at `base`.
    assert_eq!(git_ok(&repo, &["rev-parse", "HEAD"]), base);

    let cone_alpha = extract_dep_cone(&repo, &base, &alpha_commit).unwrap();
    let cone_beta = extract_dep_cone(&repo, &base, &beta_commit).unwrap();
    let cone_alpha_conflict = extract_dep_cone(&repo, &base, &alpha_conflict).unwrap();
    let cone_checkout = extract_dep_cone(&repo, &base, &checkout_commit).unwrap();
    let cone_config = extract_dep_cone(&repo, &base, &config_commit).unwrap();

    assert!(cone_alpha.write_paths.contains(Path::new("src/alpha.rs")));
    assert!(cone_alpha.write_symbols.contains("alpha_helper"));
    assert!(cone_checkout
        .read_paths
        .contains(Path::new("src/config.rs")));
    assert!(cone_checkout.read_symbols.contains("tax_rate"));

    // Acquire 2 disjoint parallel lanes simultaneously!
    let mut pool = GatePool::new(2);
    let v0 = pool.tip_version();
    let lane_a = pool.try_acquire_disjoint(v0, &cone_alpha).unwrap();
    let lane_b = pool.try_acquire_disjoint(v0, &cone_beta).unwrap();
    assert_ne!(lane_a, lane_b);
    assert_eq!(pool.busy_lanes(), 2);

    // Release both as landed -> advances ledger to v1, v2.
    assert_eq!(pool.release_lane(lane_a, Some(cone_alpha)), Some(1));
    assert_eq!(pool.release_lane(lane_b, Some(cone_beta)), Some(2));
    assert_eq!(pool.busy_lanes(), 0);

    // Overlapping write-write commit based on v0 is rejected!
    match pool.try_acquire_disjoint(v0, &cone_alpha_conflict) {
        Err(LinearizeVerdict::Conflict { reason, .. }) => {
            assert_eq!(reason, ConflictReason::WriteWrite);
        }
        other => panic!("expected WriteWrite conflict, got {other:?}"),
    }

    // Write-skew test: checkout lands at v3 (reading src/config.rs), then config_commit
    // still based on v2 attempts to write src/config.rs -> WriteSkew rejected!
    let v2 = pool.tip_version();
    let lane_chk = pool.try_acquire_disjoint(v2, &cone_checkout).unwrap();
    // While checkout is active in lane, config_commit also conflicts on active gate!
    match pool.try_acquire_disjoint(v2, &cone_config) {
        Err(LinearizeVerdict::Conflict { reason, .. }) => {
            assert_eq!(reason, ConflictReason::ActiveGateConflict);
        }
        other => panic!("expected ActiveGateConflict, got {other:?}"),
    }
    assert_eq!(pool.release_lane(lane_chk, Some(cone_checkout)), Some(3));

    match pool.try_acquire_disjoint(v2, &cone_config) {
        Err(LinearizeVerdict::Conflict { reason, .. }) => {
            assert_eq!(reason, ConflictReason::WriteSkew);
        }
        other => panic!("expected WriteSkew conflict, got {other:?}"),
    }

    // Rebased to v3, config_commit linearizes cleanly!
    let lane_cfg = pool.try_acquire_disjoint(3, &cone_config).unwrap();
    assert_eq!(pool.release_lane(lane_cfg, None), None);
    // Failed/aborted gate (`None`) does NOT advance ledger version!
    assert_eq!(pool.tip_version(), 3);
}

#[test]
fn rescue_packet_and_race_preserve_first_winner() {
    let tmp = TempDir::new("hedge");
    // 5. Build `.swarm/rescue.patch` and clean-slate rescue prompt from a real git repo.
    let worker_repo = tmp.path().join("straggler-repo");
    let base = init_repo(
        &worker_repo,
        &[(
            "src/calc.rs",
            "pub fn add(a: i32, b: i32) -> i32 { a + b }\n",
        )],
    );
    fs::write(
        worker_repo.join("src/calc.rs"),
        "pub fn add(a: i32, b: i32) -> i32 { a - b }\n",
    )
    .unwrap();
    fs::write(worker_repo.join("src/notes.rs"), "pub fn helper() {}\n").unwrap();

    let patch_path = worker_repo.join(".swarm/rescue.patch");
    let prompt = build_rescue_packet(
        &worker_repo,
        &base,
        "thread 'test_add' panicked at 'assertion failed: 2 == 4'",
        &patch_path,
    )
    .unwrap();

    assert!(prompt.contains(
        "Partial attempt from a stuck peer — reuse sound pieces or rewrite cleanly from scratch on current tip"
    ));
    let patch_contents = fs::read_to_string(&patch_path).unwrap();
    assert!(patch_contents.contains("-pub fn add(a: i32, b: i32) -> i32 { a + b }"));
    assert!(patch_contents.contains("+pub fn add(a: i32, b: i32) -> i32 { a - b }"));
    assert!(patch_contents.contains("src/notes.rs"));
    assert!(patch_contents.contains("assertion failed: 2 == 4"));

    // 6. HedgeRace first-to-land winner-takes-all semantics.
    let race = Arc::new(HedgeRace::new());
    let r1 = Arc::clone(&race);
    let r2 = Arc::clone(&race);
    let h1 = thread::spawn(move || r1.try_claim_win(Racer::Primary));
    let h2 = thread::spawn(move || r2.try_claim_win(Racer::Rescue));
    let won1 = h1.join().unwrap();
    let won2 = h2.join().unwrap();

    // Exactly one racer wins!
    assert_ne!(won1, won2);
    let winner = race.winner().expect("winner recorded");
    assert_eq!(won1, winner == Racer::Primary);
    assert_eq!(won2, winner == Racer::Rescue);
    assert!(race.is_finished());
    assert!(race.should_cancel(winner.sibling()));
    assert!(!race.should_cancel(winner));

    // Real process termination check with default OS cancellation (Unix).
    #[cfg(unix)]
    {
        let mut child = Command::new("sleep")
            .arg("60")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id();
        let live_race = HedgeRace::new();
        live_race.register_pid(Racer::Primary, pid);
        assert!(live_race.try_claim_win(Racer::Rescue));
        let status = child.wait().unwrap();
        assert!(
            !status.success(),
            "losing child process should be terminated"
        );
    }
}
