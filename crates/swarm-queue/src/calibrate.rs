//! Black-box 4-stage repository calibration (`swarm calibrate` -> `swarm.toml`).
//!
//! Probes run inside persistent slots under `~/.swarm/slots/<repo-id>/` without
//! mutating the user's working tree or `.git/objects`:
//! - **Stage 0**: Host & repo census (cores, RAM, free disk, CoW, ecosystem, toolchain).
//! - **Stage 1**: Cold gate probe directly inside persistent `gate/` slot (pre-warming it!),
//!   sampling peak RAM via `max(pgid_rss, vm_stat_delta)` on macOS or `/proc` on Linux.
//! - **Stage 2**: No-op + 1-file warm incremental probe (restoring bytes + mtime) + optional `--fast`.
//! - **Stage 3**: Safe concurrency/exclusivity probe (`gate/` vs ephemeral `probe-b/` under
//!   disk/timeout watchdog), auto-skipping on Xcode low-RAM/slow-cold or tight RAM/disk.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use swarm_workspace::disk::{dir_size_bytes, volume_free_bytes, DiskBudget, GIB};
use swarm_workspace::slot::SlotPool;
use swarm_workspace::{read_file_times, set_file_times, SavedTimes, Strategy};

use crate::config::{
    derive_from_calibration, repo_id_for, CalibrationInput, SwarmConfig, DEFAULT_DISK_FLOOR_GB,
    LOCAL_CONFIG_FILE, REPO_CONFIG_FILE,
};
use crate::process::{
    gate_shell, git, git_command, kill_group, spawn_in_group, wait_limited, RunContext,
};

/// Default total time budget across all calibration stages (30 minutes).
pub const DEFAULT_CALIBRATE_BUDGET_SECS: u64 = 1800;

/// Maximum directory depth scanned by [`detect_ecosystem`] beneath the repo root.
const ECOSYSTEM_SCAN_MAX_DEPTH: usize = 3;

/// Build/VCS/vendor directories skipped by [`detect_ecosystem`].
const ECOSYSTEM_SKIP_DIRS: &[&str] = &[
    ".git",
    "work",
    "DerivedData",
    ".build",
    "target",
    "node_modules",
    ".swarm",
];

/// Configuration options for [`calibrate_repo`].
#[derive(Debug, Clone)]
pub struct CalibrateOptions {
    pub repo: PathBuf,
    pub full_cmd: String,
    pub fast_cmd: Option<String>,
    /// Explicit output path overriding `<repo>/swarm.toml` / `.swarm/local.toml`.
    pub out_path: Option<PathBuf>,
    /// Write to `<repo>/.swarm/local.toml` instead of `<repo>/swarm.toml`.
    pub local: bool,
    /// Total time budget across all calibration stages.
    pub budget: Duration,
    /// Skip Stage 3 concurrency probe and classify as `exclusive = true`.
    pub skip_concurrency: bool,
    /// Optional override for the base slots root (default `~/.swarm/slots`).
    pub slots_base_root: Option<PathBuf>,
    /// Optional override for the base cache root (default `~/.swarm/cache`).
    pub cache_base_root: Option<PathBuf>,
    /// Optional override for the disk floor in GiB (default `8.0`).
    pub disk_floor_gb: Option<f64>,
    /// Shell text every probe is started through (`--gate-wrapper`). `None`
    /// uses `[gate] wrapper` of the repository's configuration, if any. A
    /// wrapper given here is also written to the configuration.
    pub gate_wrapper: Option<String>,
}

impl CalibrateOptions {
    pub fn new(repo: impl Into<PathBuf>, full_cmd: impl Into<String>) -> Self {
        Self {
            repo: repo.into(),
            full_cmd: full_cmd.into(),
            fast_cmd: None,
            out_path: None,
            local: false,
            budget: Duration::from_secs(DEFAULT_CALIBRATE_BUDGET_SECS),
            skip_concurrency: false,
            slots_base_root: None,
            cache_base_root: None,
            disk_floor_gb: None,
            gate_wrapper: None,
        }
    }
}

/// Host hardware and repository environment discovered in Stage 0.
#[derive(Debug, Clone, PartialEq)]
pub struct HostCensus {
    pub cores: usize,
    pub total_ram_mb: u64,
    pub free_disk_gb: f64,
    pub cow_supported: bool,
    pub ecosystem: String,
    pub toolchain_fingerprint: String,
    pub host_fingerprint: String,
    pub sccache_available: bool,
    pub baseline_used_ram_mb: u64,
}

/// Result returned by [`calibrate_repo`].
#[derive(Debug, Clone, PartialEq)]
pub struct CalibrationReport {
    pub config: SwarmConfig,
    pub census: HostCensus,
    pub written_path: PathBuf,
    pub gate_slot_dir: PathBuf,
    pub stage3_skipped: bool,
    pub total_elapsed_s: f64,
}

impl CalibrationReport {
    /// Surface unmeasured or experimental settings on both CLI and MCP.
    pub fn profile_note(&self) -> Option<String> {
        let mut notes = Vec::new();
        if self.stage3_skipped {
            notes.push(format!(
                "Concurrency probe skipped ({}). The gate is marked exclusive.",
                self.config.calibration.exclusivity_reason
            ));
        }
        let profile = &self.config.profile;
        if profile.landing_mode == "land" {
            notes.push("Use --land to let workers submit through the landing helper.".to_owned());
        }
        if profile.gate_lanes > 1 {
            notes.push(format!(
                "Parallel gate lanes are experimental (gate_lanes = {}).",
                profile.gate_lanes
            ));
        }
        (!notes.is_empty()).then(|| notes.join(" "))
    }
}

/// Run the 4-stage calibration protocol against `opts.repo`, pre-warming its
/// persistent `gate/` slot and writing the derived `swarm.toml` (or `.swarm/local.toml`).
pub fn calibrate_repo(opts: &CalibrateOptions) -> io::Result<CalibrationReport> {
    let overall_start = Instant::now();
    let repo = opts.repo.canonicalize().map_err(|error| {
        io::Error::new(
            error.kind(),
            format!("repository {}: {error}", opts.repo.display()),
        )
    })?;
    crate::repository::check_repository_has_commit(&repo)?;
    let base_sha = git(&repo, &["rev-parse", "--verify", "HEAD^{commit}"])?;
    let common_dir_raw = git(&repo, &["rev-parse", "--git-common-dir"])?;
    let common_dir = {
        let p = PathBuf::from(&common_dir_raw);
        if p.is_absolute() {
            p
        } else {
            repo.join(p)
        }
    };
    let repo_objects = common_dir.join("objects");
    let repo_id = repo_id_for(&repo);

    let slots_base_root = opts
        .slots_base_root
        .clone()
        .unwrap_or_else(SlotPool::default_slots_base_root);
    let cache_root = opts
        .cache_base_root
        .clone()
        .map(|base| base.join(&repo_id))
        .unwrap_or_else(|| SlotPool::default_cache_root(&repo_id));

    // The probes run the project's gate commands: start them the way a run
    // would, through the gate wrapper when one is configured.
    let explicit_wrapper = opts
        .gate_wrapper
        .as_deref()
        .map(str::trim)
        .filter(|w| !w.is_empty())
        .map(str::to_owned);
    let gate_wrapper = explicit_wrapper.clone().or_else(|| {
        SwarmConfig::load_for_repo(&repo)
            .ok()
            .flatten()
            .and_then(|config| config.gate.wrapper)
    });
    let ctx = RunContext::isolated(true);
    ctx.set_gate_wrapper(gate_wrapper.as_deref());

    // Check the output file before any probe runs: a file that cannot be read
    // or parsed must fail now, not after minutes of probing.
    let out_path = if let Some(ref p) = opts.out_path {
        p.clone()
    } else if opts.local {
        repo.join(LOCAL_CONFIG_FILE)
    } else {
        repo.join(REPO_CONFIG_FILE)
    };
    let existing = read_existing_output_config(&out_path)?;

    // Stage 0: Host & Repo Census.
    eprintln!("[calibrate] Stage 0/3: host census...");
    let census = collect_host_census(&repo, &slots_base_root)?;
    eprintln!(
        "[calibrate] Stage 0/3 done: ecosystem={} cores={} ram={}MiB free_disk={:.1}GiB cow={}",
        census.ecosystem,
        census.cores,
        census.total_ram_mb,
        census.free_disk_gb,
        census.cow_supported
    );
    // The floor: `--disk-floor-gb`, else the `[slots] disk_floor_gb` already
    // configured for this repository, else the default.
    let disk_floor_gb = match opts.disk_floor_gb {
        Some(gb) => gb,
        None => SwarmConfig::load_for_repo(&repo)?
            .map_or(DEFAULT_DISK_FLOOR_GB, |config| config.slots.disk_floor_gb),
    };
    let strategy = if census.cow_supported {
        Strategy::Apfs
    } else {
        Strategy::Copy
    };

    let pool = SlotPool::new(
        &slots_base_root,
        &repo_id,
        &cache_root,
        &repo_objects,
        strategy,
        DiskBudget::from_gb(disk_floor_gb, 24.0, 1),
        (census.cores / 2 + 1).clamp(2, 8),
    )?;

    // Stage 1: Cold gate probe directly inside persistent `gate/` slot.
    eprintln!("[calibrate] Stage 1/3: cold gate (`{}`)...", opts.full_cmd);
    let mut gate = pool.acquire_gate()?;
    gate.sync_to_commit(&base_sha)?;
    // The probes run the project's commands in this tree: Git for it goes
    // through the slot's own Git directory, never the tree's `.git`.
    crate::worker_git::adopt_checkout(&gate.tree_dir, &gate.git_dir, None)?;
    let checkout_bytes = measure_clean_checkout_bytes(&gate.tree_dir)?;
    let checkout_mb = bytes_to_mb_ceil(checkout_bytes);

    gate.set_build_dirty(true)?;
    let stage1_limit = remaining_budget(overall_start, opts.budget);
    let stage1 = run_probe_cmd(
        &ctx,
        &opts.full_cmd,
        &gate.tree_dir,
        &gate.slot_dir,
        &gate.derived_dir,
        &cache_root,
        1,
        stage1_limit,
        census.baseline_used_ram_mb,
        true,
    )?;

    if stage1.timed_out {
        return Err(io::Error::other(format!(
            "calibration aborted: base commit cold probe timed out after {:.1}s",
            stage1.elapsed_s
        )));
    }
    if !stage1.passed {
        return Err(io::Error::other(format!(
            "calibration aborted: base commit {} failed full gate `{}` ({}):\n{}",
            &base_sha[..base_sha.len().min(12)],
            opts.full_cmd,
            stage1.failure_status(),
            tail_excerpt(&stage1.output, 1024),
        )));
    }
    gate.mark_built(&base_sha)?;

    let cold_s = stage1.elapsed_s;
    let peak_rss_mb = stage1.peak_rss_mb;
    let build_bytes =
        measure_build_artifacts_bytes(&gate.tree_dir, &gate.derived_dir, checkout_bytes)?;
    let build_artifacts_mb = bytes_to_mb_ceil(build_bytes);
    eprintln!(
        "[calibrate] Stage 1/3 done: cold={cold_s:.1}s peak_rss={peak_rss_mb}MiB checkout={checkout_mb}MiB build_artifacts={build_artifacts_mb}MiB"
    );

    // Stage 2a: No-op probe (zero edits).
    eprintln!("[calibrate] Stage 2/3: noop/warm/fast...");
    let noop_limit = remaining_budget(overall_start, opts.budget);
    let noop = run_probe_cmd(
        &ctx,
        &opts.full_cmd,
        &gate.tree_dir,
        &gate.slot_dir,
        &gate.derived_dir,
        &cache_root,
        1,
        noop_limit,
        census.baseline_used_ram_mb,
        false,
    )?;
    if !noop.passed || noop.timed_out {
        return Err(io::Error::other(format!(
            "calibration aborted: no-op probe failed on base commit ({})",
            noop.failure_status()
        )));
    }
    let noop_s = noop.elapsed_s;
    eprintln!("[calibrate] Stage 2a/3 done: noop={noop_s:.1}s");

    // Stage 2b: Warm 1-file incremental probe (restoring original bytes + mtime).
    let leaf_files = pick_leaf_source_files(&gate.tree_dir);
    let warm_1_s = run_warm_single_file_probe(
        &ctx,
        &opts.full_cmd,
        &gate.tree_dir,
        &gate.slot_dir,
        &gate.derived_dir,
        &cache_root,
        leaf_files.first().map(PathBuf::as_path),
        remaining_budget(overall_start, opts.budget),
        census.baseline_used_ram_mb,
        &census.ecosystem,
    )?;

    // Optional 2nd sample for CV when fast enough and budget permits.
    let (warm_s, warm_cv) = if warm_1_s < 90.0
        && remaining_budget(overall_start, opts.budget).as_secs_f64() > (warm_1_s * 3.0 + 2.0)
    {
        match run_warm_single_file_probe_outcome(
            &ctx,
            &opts.full_cmd,
            &gate.tree_dir,
            &gate.slot_dir,
            &gate.derived_dir,
            &cache_root,
            leaf_files.first().map(PathBuf::as_path),
            remaining_budget(overall_start, opts.budget),
            census.baseline_used_ram_mb,
            &census.ecosystem,
        )? {
            WarmProbeOutcome::Passed(warm_2_s) => {
                let mean = (warm_1_s + warm_2_s) / 2.0;
                let cv = if mean > 1e-6 {
                    (warm_1_s - warm_2_s).abs() / (2.0 * mean)
                } else {
                    0.0
                };
                (mean, cv)
            }
            WarmProbeOutcome::TimedOut(_) => (warm_1_s, 0.0),
        }
    } else {
        (warm_1_s, 0.0)
    };
    eprintln!("[calibrate] Stage 2b/3 done: warm={warm_s:.1}s cv={warm_cv:.3}");

    // Stage 2c: Optional `--fast` warm probe in the already-warm `gate/` slot.
    // If budget is exhausted or the fast probe times out after Stage 1/2a/2b
    // already succeeded, warn and still write `swarm.toml` instead of discarding
    // the entire calibration.
    let fast_warm_s = if let Some(ref fast_cmd) = opts.fast_cmd {
        if overall_start.elapsed() >= opts.budget {
            eprintln!(
                "[calibrate] warning: calibration budget ({}s) exhausted before Stage 2c fast probe; skipping fast probe and writing config",
                opts.budget.as_secs()
            );
            None
        } else {
            match run_warm_single_file_probe_outcome(
                &ctx,
                fast_cmd,
                &gate.tree_dir,
                &gate.slot_dir,
                &gate.derived_dir,
                &cache_root,
                leaf_files.first().map(PathBuf::as_path),
                remaining_budget(overall_start, opts.budget),
                census.baseline_used_ram_mb,
                &census.ecosystem,
            )? {
                WarmProbeOutcome::Passed(fast_s) => {
                    eprintln!("[calibrate] Stage 2c/3 done: fast_warm={fast_s:.1}s");
                    Some(fast_s)
                }
                WarmProbeOutcome::TimedOut(elapsed_s) => {
                    eprintln!(
                        "[calibrate] warning: Stage 2c fast probe `{fast_cmd}` timed out after {elapsed_s:.1}s; keeping Stage 1/2a/2b results and writing config"
                    );
                    None
                }
            }
        }
    } else {
        None
    };

    // Stage 3: Safe concurrency / exclusivity probe.
    eprintln!("[calibrate] Stage 3/3: exclusivity...");
    let free_disk_now_gb = volume_free_bytes(pool.root())
        .map(|b| b as f64 / GIB as f64)
        .unwrap_or(census.free_disk_gb);

    let (exclusive, exclusivity_reason, parallel_scaling_ratio, stage3_skipped) = if opts
        .skip_concurrency
    {
        (true, "skipped_by_flag".to_owned(), None, true)
    } else if let Some(reason) = should_auto_skip_stage3(
        &census.ecosystem,
        census.total_ram_mb,
        cold_s,
        peak_rss_mb,
        free_disk_now_gb,
        checkout_mb,
        build_artifacts_mb,
        disk_floor_gb,
    ) {
        (true, reason.to_owned(), None, true)
    } else if overall_start.elapsed() >= opts.budget {
        eprintln!(
                "[calibrate] warning: calibration budget ({}s) exhausted before Stage 3 exclusivity probe; defaulting to exclusive=true",
                opts.budget.as_secs()
            );
        (true, "budget_exhausted".to_owned(), None, true)
    } else {
        let par_timeout = remaining_budget(overall_start, opts.budget)
            .min(Duration::from_secs_f64((warm_s * 3.0).max(30.0)));
        let res = run_stage3_parallel_probe(
            &ctx,
            &pool,
            &gate.tree_dir,
            &gate.slot_dir,
            &gate.derived_dir,
            &cache_root,
            &base_sha,
            &opts.full_cmd,
            &leaf_files,
            &census.ecosystem,
            warm_s,
            par_timeout,
            (disk_floor_gb * GIB as f64).round() as u64,
        )?;
        (res.exclusive, res.reason, res.scaling_ratio, false)
    };
    eprintln!(
        "[calibrate] Stage 3/3 done: exclusive={exclusive} reason={exclusivity_reason} skipped={stage3_skipped}"
    );

    // Ensure `gate/` remains clean and warm at `base_sha`.
    gate.mark_built(&base_sha)?;
    let gate_slot_dir = gate.slot_dir.clone();
    drop(gate);

    // Stage 4: Derive & write SwarmConfig.
    let swarm_home_set = std::env::var("SWARM_HOME")
        .ok()
        .is_some_and(|v| !v.trim().is_empty());
    let slots_root_override = opts
        .slots_base_root
        .as_ref()
        .map(|b| b.join(&repo_id).to_string_lossy().into_owned())
        .or_else(|| {
            (opts.local && swarm_home_set).then(|| {
                slots_base_root
                    .join(&repo_id)
                    .to_string_lossy()
                    .into_owned()
            })
        });
    let cache_root_override = opts
        .cache_base_root
        .as_ref()
        .map(|b| b.join(&repo_id).to_string_lossy().into_owned())
        .or_else(|| {
            (opts.local && swarm_home_set).then(|| cache_root.to_string_lossy().into_owned())
        });

    let input = CalibrationInput {
        repo_id: repo_id.clone(),
        ecosystem: census.ecosystem.clone(),
        toolchain_fingerprint: census.toolchain_fingerprint.clone(),
        full_cmd: opts.full_cmd.clone(),
        fast_cmd: opts.fast_cmd.clone(),
        calibrated_at_unix: now_unix(),
        base_sha,
        host_fingerprint: census.host_fingerprint.clone(),
        cores: census.cores,
        total_ram_mb: census.total_ram_mb,
        free_disk_gb: census.free_disk_gb,
        cold_s,
        warm_s,
        noop_s,
        fast_warm_s,
        warm_cv,
        peak_rss_mb,
        checkout_mb,
        build_artifacts_mb,
        cow_supported: census.cow_supported,
        exclusive,
        exclusivity_reason,
        parallel_scaling_ratio,
        sccache_available: census.sccache_available,
        slots_root_override,
        cache_root_override,
        disk_floor_gb,
    };

    let mut config = derive_from_calibration(existing.as_ref(), &input);
    if explicit_wrapper.is_some() {
        config.gate.wrapper = explicit_wrapper;
    }
    config.save_to_path(&out_path)?;
    if opts.out_path.is_none() {
        if opts.local {
            // The machine-local file is not meant to be committed. Left
            // untracked and not ignored, it would make `git status` dirty.
            if let Err(error) = exclude_local_config(&repo, &common_dir) {
                eprintln!(
                    "[calibrate] warning: could not add {LOCAL_CONFIG_FILE} to {}: {error}. Add it to .gitignore yourself.",
                    common_dir.join("info/exclude").display()
                );
            }
        } else {
            eprintln!(
                "[calibrate] note: commit {REPO_CONFIG_FILE} before a run with --auto-merge, which needs a clean working tree."
            );
        }
    }
    if opts.skip_concurrency {
        // Stage 3 was skipped by the flag, so the written values follow from an
        // unmeasured "exclusive". Say what was written and how to change it.
        let builds = config.profile.max_concurrent_builds;
        let self_check = &config.broker.self_check;
        eprintln!(
            "[calibrate] warning: the concurrency probe was skipped by --skip-concurrency, so the gate is recorded as exclusive (`[calibration] exclusive = true`)."
        );
        eprintln!(
            "[calibrate] warning: workers will get at most {builds} build(s) at once (`[profile] max_concurrent_builds = {builds}`) and the self-check policy is `[broker] self_check = \"{self_check}\"`."
        );
        eprintln!(
            "[calibrate] warning: if builds of this project can run side by side, run `swarm calibrate` again without --skip-concurrency, or set `[calibration] exclusive = false` and raise `[profile] max_concurrent_builds` in swarm.toml by hand."
        );
    }

    Ok(CalibrationReport {
        config,
        census,
        written_path: out_path,
        gate_slot_dir,
        stage3_skipped,
        total_elapsed_s: overall_start.elapsed().as_secs_f64(),
    })
}

/// Adds `.swarm/local.toml` to the repository's own `info/exclude`, unless
/// Git already ignores it, so the machine-local file never shows up as an
/// untracked change.
fn exclude_local_config(repo: &Path, common_dir: &Path) -> io::Result<()> {
    use std::io::Write;
    let ignored = git_command(repo)
        .args(["check-ignore", "--quiet", LOCAL_CONFIG_FILE])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?
        .success();
    if ignored {
        return Ok(());
    }
    // `check-ignore` answers "not ignored" for a tracked path whatever the
    // patterns say, and an exclude pattern has no effect on a tracked file.
    let tracked = git_command(repo)
        .args(["ls-files", "--error-unmatch", "--", LOCAL_CONFIG_FILE])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?
        .success();
    if tracked {
        return Ok(());
    }
    // Exclude patterns are relative to the top of the work tree.
    let prefix = git(repo, &["rev-parse", "--show-prefix"])?;
    let pattern = format!("/{prefix}{LOCAL_CONFIG_FILE}");
    let info = common_dir.join("info");
    fs::create_dir_all(&info)?;
    let path = info.join("exclude");
    let existing = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(error) => return Err(error),
    };
    // Never write the same line twice into a file the user owns.
    if existing
        .split(|byte| *byte == b'\n')
        .any(|line| line.strip_suffix(b"\r").unwrap_or(line) == pattern.as_bytes())
    {
        return Ok(());
    }
    let separator = if existing.is_empty() || existing.ends_with(b"\n") {
        ""
    } else {
        "\n"
    };
    let mut file = fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(&path)?;
    file.write_all(format!("{separator}{pattern}\n").as_bytes())
}

/// Stage 0: Collect host hardware and repository ecosystem census without building.
pub fn collect_host_census(repo: &Path, slots_base_root: &Path) -> io::Result<HostCensus> {
    let cores = thread::available_parallelism()
        .map(usize::from)
        .unwrap_or(1);
    let total_ram_mb = detect_total_ram_mb();
    let free_disk_gb = volume_free_bytes(slots_base_root)? as f64 / (GIB as f64);
    let cow_supported = SlotPool::auto_strategy(slots_base_root) == Strategy::Apfs;
    let ecosystem = detect_ecosystem(repo);
    let toolchain_fingerprint = detect_toolchain_fingerprint(&ecosystem, repo);
    let sccache_available = Command::new("sccache")
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    let host_fingerprint = format!(
        "{}-{}-{}c-{}gb",
        std::env::consts::ARCH,
        std::env::consts::OS,
        cores,
        (total_ram_mb + 512) / 1024
    );
    let baseline_used_ram_mb = sample_host_used_ram_mb();

    Ok(HostCensus {
        cores,
        total_ram_mb,
        free_disk_gb,
        cow_supported,
        ecosystem,
        toolchain_fingerprint,
        host_fingerprint,
        sccache_available,
        baseline_used_ram_mb,
    })
}

/// Pure pre-flight decision for Stage 3 safe exclusivity auto-skip (#22 & #13).
#[allow(clippy::too_many_arguments)]
pub fn should_auto_skip_stage3(
    ecosystem: &str,
    total_ram_mb: u64,
    cold_s: f64,
    peak_rss_mb: u64,
    free_disk_gb: f64,
    checkout_mb: u64,
    build_artifacts_mb: u64,
    disk_floor_gb: f64,
) -> Option<&'static str> {
    if ecosystem == "xcode" && (total_ram_mb <= 16_384 || cold_s > 120.0) {
        return Some("xcode_safe_skip");
    }
    let ram_limit_mb = (0.85 * total_ram_mb as f64) as u64;
    if total_ram_mb > 0 && peak_rss_mb.saturating_mul(2) > ram_limit_mb {
        return Some("resource_bound_ram");
    }
    let needed_gb =
        (checkout_mb.saturating_add(build_artifacts_mb) as f64) / 1024.0 + disk_floor_gb;
    if free_disk_gb < needed_gb {
        return Some("resource_bound_disk");
    }
    None
}

/// Detect repository build ecosystem from marker files in `repo`, scanning
/// nested subdirectories up to depth 3 while skipping VCS/build/vendor trees.
///
/// Precedence: `xcode` > `swiftpm` > `cargo` > `node` > `python` > `go` > `generic`.
pub fn detect_ecosystem(repo: &Path) -> String {
    let mut best: Option<(u8, &'static str)> = None;
    scan_ecosystem_dir(repo, 0, &mut best);
    best.map_or("generic", |(_, eco)| eco).to_owned()
}

fn update_best_ecosystem(best: &mut Option<(u8, &'static str)>, rank: u8, eco: &'static str) {
    if best.is_none_or(|(cur, _)| rank < cur) {
        *best = Some((rank, eco));
    }
}

fn scan_ecosystem_dir(dir: &Path, depth: usize, best: &mut Option<(u8, &'static str)>) {
    if matches!(best, Some((0, _))) {
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    let mut subdirs: Vec<PathBuf> = Vec::new();
    for entry in rd.flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if name.ends_with(".xcodeproj") || name.ends_with(".xcworkspace") {
            update_best_ecosystem(best, 0, "xcode");
            return;
        }
        if ft.is_file() {
            match name.as_str() {
                "Package.swift" => update_best_ecosystem(best, 1, "swiftpm"),
                "Cargo.toml" => update_best_ecosystem(best, 2, "cargo"),
                "package.json" => update_best_ecosystem(best, 3, "node"),
                "pyproject.toml" | "setup.py" | "requirements.txt" => {
                    update_best_ecosystem(best, 4, "python")
                }
                "go.mod" => update_best_ecosystem(best, 5, "go"),
                _ => {}
            }
        } else if ft.is_dir()
            && depth < ECOSYSTEM_SCAN_MAX_DEPTH
            && !ECOSYSTEM_SKIP_DIRS.contains(&name.as_str())
        {
            subdirs.push(entry.path());
        }
    }
    subdirs.sort();
    for sub in subdirs {
        scan_ecosystem_dir(&sub, depth + 1, best);
        if matches!(best, Some((0, _))) {
            return;
        }
    }
}

/// The version of the ecosystem's compiler or runtime, asked for inside
/// `repo`: a version manager such as rustup picks the toolchain from the
/// directory (`rust-toolchain.toml`), and the gate runs in the repository.
pub(crate) fn detect_toolchain_fingerprint(ecosystem: &str, repo: &Path) -> String {
    let run_ver = |bin: &str, args: &[&str]| -> Option<String> {
        let out = Command::new(bin)
            .args(args)
            .current_dir(repo)
            .stdin(Stdio::null())
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let compact: Vec<&str> = text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .take(2)
            .collect();
        (!compact.is_empty()).then(|| compact.join(" | "))
    };

    match ecosystem {
        "xcode" => run_ver("xcodebuild", &["-version"]),
        "swiftpm" => run_ver("swift", &["--version"]),
        "cargo" => run_ver("rustc", &["--version"]),
        "node" => run_ver("node", &["--version"]),
        "python" => run_ver("python3", &["--version"]),
        "go" => run_ver("go", &["version"]),
        _ => None,
    }
    .unwrap_or_else(|| format!("{ecosystem}-unknown"))
}

struct ProbeResult {
    passed: bool,
    timed_out: bool,
    exit_code: Option<i32>,
    elapsed_s: f64,
    peak_rss_mb: u64,
    output: String,
}

impl ProbeResult {
    fn failure_status(&self) -> String {
        if self.timed_out {
            return format!("timed out after {:.1}s", self.elapsed_s);
        }
        self.exit_code.map_or_else(
            || "terminated by signal".to_owned(),
            |code| format!("exit {code}"),
        )
    }
}

#[allow(clippy::too_many_arguments)]
fn run_probe_cmd(
    ctx: &RunContext,
    script: &str,
    tree_dir: &Path,
    slot_dir: &Path,
    derived_dir: &Path,
    cache_dir: &Path,
    slot_index: usize,
    timeout: Duration,
    baseline_used_ram_mb: u64,
    sample_memory: bool,
) -> io::Result<ProbeResult> {
    let mut cmd = build_probe_command(
        ctx,
        script,
        tree_dir,
        slot_dir,
        derived_dir,
        cache_dir,
        slot_index,
    );
    let log_path = slot_dir.join(format!(
        ".cal-probe-{}-{}.log",
        std::process::id(),
        slot_index
    ));
    let log_file = fs::File::create(&log_path)?;
    cmd.stdin(Stdio::null())
        .stdout(log_file.try_clone()?)
        .stderr(log_file);

    let started = Instant::now();
    let mut child = spawn_in_group(&mut cmd)?;
    let pgid = child.id();

    let stop_sampler = Arc::new(AtomicBool::new(false));
    let peak_mb = Arc::new(AtomicU64::new(0));
    let sampler_handle = if sample_memory {
        let stop = Arc::clone(&stop_sampler);
        let peak = Arc::clone(&peak_mb);
        Some(thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                let pgid_mb = sample_pgid_rss_mb(pgid);
                let host_delta = sample_host_used_ram_mb().saturating_sub(baseline_used_ram_mb);
                let sample = pgid_mb.max(host_delta);
                peak.fetch_max(sample, Ordering::Relaxed);
                thread::sleep(Duration::from_millis(100));
            }
        }))
    } else {
        None
    };

    let status = wait_limited(&mut child, Some(timeout), ctx)?;
    let elapsed_s = started.elapsed().as_secs_f64();

    stop_sampler.store(true, Ordering::Relaxed);
    if let Some(h) = sampler_handle {
        let _ = h.join();
    }

    let output = fs::read_to_string(&log_path).unwrap_or_default();
    let _ = fs::remove_file(&log_path);

    let (passed, timed_out, exit_code) = match status {
        Some(st) => (st.success(), false, st.code()),
        None => (false, true, None),
    };

    Ok(ProbeResult {
        passed,
        timed_out,
        exit_code,
        elapsed_s,
        peak_rss_mb: peak_mb.load(Ordering::Relaxed),
        output,
    })
}

fn build_probe_command(
    ctx: &RunContext,
    script: &str,
    tree_dir: &Path,
    slot_dir: &Path,
    derived_dir: &Path,
    cache_dir: &Path,
    slot_index: usize,
) -> Command {
    let mut cmd = gate_shell(ctx, script, tree_dir);
    cmd.env("SWARM_CALIBRATE", "1")
        .env("SWARM_SLOT_INDEX", slot_index.to_string())
        .env("SWARM_SLOT_DIR", slot_dir)
        .env("SWARM_DERIVED_DATA", derived_dir)
        .env("SWARM_CACHE_DIR", cache_dir);
    cmd
}

/// RAII guard that restores a probed file's original bytes AND exact mtime on Drop.
struct FileRestoreGuard {
    path: PathBuf,
    original_bytes: Vec<u8>,
    original_times: SavedTimes,
}

impl FileRestoreGuard {
    fn touch_with_comment(path: &Path, ecosystem: &str) -> io::Result<Self> {
        let meta = fs::symlink_metadata(path).map_err(|e| path_error("stat", path, e))?;
        if !meta.file_type().is_file() {
            return Err(io::Error::other(format!(
                "cannot probe {}: not a regular file (symlinks are never followed)",
                path.display()
            )));
        }
        let original_times = read_file_times(&meta);
        let original_bytes = fs::read(path).map_err(|e| path_error("read", path, e))?;

        let comment = comment_line_for(path, ecosystem);
        let mut modified = original_bytes.clone();
        if !modified.is_empty() && !modified.ends_with(b"\n") {
            modified.push(b'\n');
        }
        modified.extend_from_slice(comment.as_bytes());
        fs::write(path, modified).map_err(|e| path_error("write", path, e))?;

        Ok(Self {
            path: path.to_path_buf(),
            original_bytes,
            original_times,
        })
    }
}

impl Drop for FileRestoreGuard {
    fn drop(&mut self) {
        if let Err(e) = fs::write(&self.path, &self.original_bytes) {
            eprintln!("swarm: could not restore {}: {e}", self.path.display());
        }
        let _ = set_file_times(&self.path, self.original_times);
    }
}

/// Adds the file path to an I/O error from a calibration probe read or write.
fn path_error(action: &str, path: &Path, err: io::Error) -> io::Error {
    io::Error::new(
        err.kind(),
        format!("cannot {action} {}: {err}", path.display()),
    )
}

/// True when `path` is a regular file. Symlinks, including dangling ones, are not.
fn is_regular_file_no_follow(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_file())
}

enum WarmProbeOutcome {
    Passed(f64),
    TimedOut(f64),
}

#[allow(clippy::too_many_arguments)]
fn run_warm_single_file_probe(
    ctx: &RunContext,
    script: &str,
    tree_dir: &Path,
    slot_dir: &Path,
    derived_dir: &Path,
    cache_dir: &Path,
    leaf_file: Option<&Path>,
    timeout: Duration,
    baseline_used_ram_mb: u64,
    ecosystem: &str,
) -> io::Result<f64> {
    match run_warm_single_file_probe_outcome(
        ctx,
        script,
        tree_dir,
        slot_dir,
        derived_dir,
        cache_dir,
        leaf_file,
        timeout,
        baseline_used_ram_mb,
        ecosystem,
    )? {
        WarmProbeOutcome::Passed(elapsed_s) => Ok(elapsed_s),
        WarmProbeOutcome::TimedOut(elapsed_s) => Err(io::Error::other(format!(
            "warm probe `{script}` timed out after {elapsed_s:.1}s"
        ))),
    }
}

#[allow(clippy::too_many_arguments)]
fn run_warm_single_file_probe_outcome(
    ctx: &RunContext,
    script: &str,
    tree_dir: &Path,
    slot_dir: &Path,
    derived_dir: &Path,
    cache_dir: &Path,
    leaf_file: Option<&Path>,
    timeout: Duration,
    baseline_used_ram_mb: u64,
    ecosystem: &str,
) -> io::Result<WarmProbeOutcome> {
    let _guard = match leaf_file {
        Some(rel) => Some(FileRestoreGuard::touch_with_comment(
            &tree_dir.join(rel),
            ecosystem,
        )?),
        None => None,
    };

    let res = run_probe_cmd(
        ctx,
        script,
        tree_dir,
        slot_dir,
        derived_dir,
        cache_dir,
        1,
        timeout,
        baseline_used_ram_mb,
        false,
    )?;

    if res.timed_out {
        return Ok(WarmProbeOutcome::TimedOut(res.elapsed_s));
    }
    if !res.passed {
        return Err(io::Error::other(format!(
            "warm probe `{script}` failed ({}):\n{}",
            res.failure_status(),
            tail_excerpt(&res.output, 1024)
        )));
    }
    Ok(WarmProbeOutcome::Passed(res.elapsed_s))
}

struct Stage3Outcome {
    exclusive: bool,
    reason: String,
    scaling_ratio: Option<f64>,
}

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[allow(clippy::too_many_arguments)]
fn run_stage3_parallel_probe(
    ctx: &RunContext,
    pool: &SlotPool,
    gate_tree: &Path,
    gate_slot_dir: &Path,
    gate_derived: &Path,
    cache_dir: &Path,
    base_sha: &str,
    full_cmd: &str,
    leaf_files: &[PathBuf],
    ecosystem: &str,
    warm_s: f64,
    timeout: Duration,
    disk_floor_bytes: u64,
) -> io::Result<Stage3Outcome> {
    let probe_b_dir = pool.root().join(format!(".probe-b-{}", std::process::id()));
    let _probe_b_guard = TempDirGuard(probe_b_dir.clone());
    let _ = fs::remove_dir_all(&probe_b_dir);
    let probe_b_tree = probe_b_dir.join("tree");
    let probe_b_derived = probe_b_dir.join("derived");
    fs::create_dir_all(&probe_b_derived)?;

    pool.seed_tree_from_gate(&probe_b_tree)?;
    let _ = git(&probe_b_tree, &["reset", "--hard", "--quiet", base_sha]);

    // Touch a leaf source file in `gate/tree` (with automatic restore) and a
    // distinct leaf file (when available) in `probe-b/tree`.
    let _gate_restore = leaf_files
        .first()
        .map(|rel| FileRestoreGuard::touch_with_comment(&gate_tree.join(rel), ecosystem))
        .transpose()?;
    if let Some(rel_b) = leaf_files.get(1).or_else(|| leaf_files.first()) {
        let p = probe_b_tree.join(rel_b);
        if is_regular_file_no_follow(&p) {
            let mut bytes = fs::read(&p).map_err(|e| path_error("read", &p, e))?;
            if !bytes.is_empty() && !bytes.ends_with(b"\n") {
                bytes.push(b'\n');
            }
            bytes.extend_from_slice(comment_line_for(&p, ecosystem).as_bytes());
            fs::write(&p, bytes).map_err(|e| path_error("write", &p, e))?;
        }
    }

    let mut cmd_a = build_probe_command(
        ctx,
        full_cmd,
        gate_tree,
        gate_slot_dir,
        gate_derived,
        cache_dir,
        1,
    );
    let mut cmd_b = build_probe_command(
        ctx,
        full_cmd,
        &probe_b_tree,
        &probe_b_dir,
        &probe_b_derived,
        cache_dir,
        2,
    );
    cmd_a
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd_b
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    let started = Instant::now();
    let mut child_a = spawn_in_group(&mut cmd_a)?;
    let mut child_b = spawn_in_group(&mut cmd_b)?;

    let mut done_a: Option<(std::process::ExitStatus, f64)> = None;
    let mut done_b: Option<(std::process::ExitStatus, f64)> = None;
    let mut last_disk_check = Instant::now();

    loop {
        if done_a.is_none() {
            if let Some(st) = child_a.try_wait()? {
                done_a = Some((st, started.elapsed().as_secs_f64()));
            }
        }
        if done_b.is_none() {
            if let Some(st) = child_b.try_wait()? {
                done_b = Some((st, started.elapsed().as_secs_f64()));
            }
        }
        if done_a.is_some() && done_b.is_some() {
            break;
        }

        // Disk-floor watchdog every 500ms.
        if disk_floor_bytes > 0 && last_disk_check.elapsed() >= Duration::from_millis(500) {
            last_disk_check = Instant::now();
            if let Ok(free) = volume_free_bytes(pool.root()) {
                if free < disk_floor_bytes {
                    if done_b.is_none() {
                        let _ = kill_group(&mut child_b);
                    }
                    if done_a.is_none() {
                        let _ = kill_group(&mut child_a);
                    }
                    return Ok(Stage3Outcome {
                        exclusive: true,
                        reason: "watchdog_disk_floor".to_owned(),
                        scaling_ratio: None,
                    });
                }
            }
        }

        if started.elapsed() >= timeout {
            if done_a.is_none() {
                let _ = kill_group(&mut child_a);
            }
            if done_b.is_none() {
                let _ = kill_group(&mut child_b);
            }
            return Ok(Stage3Outcome {
                exclusive: true,
                reason: "deadlock_or_contention_timeout".to_owned(),
                scaling_ratio: None,
            });
        }

        thread::sleep(Duration::from_millis(25));
    }

    let (st_a, t_a) = done_a.expect("done_a checked");
    let (st_b, t_b) = done_b.expect("done_b checked");
    if !st_a.success() || !st_b.success() {
        return Ok(Stage3Outcome {
            exclusive: true,
            reason: "lock_or_shared_state_failure".to_owned(),
            scaling_ratio: None,
        });
    }

    let par_max = t_a.max(t_b);
    let ratio = par_max / warm_s.max(0.01);
    if ratio >= 1.75 {
        Ok(Stage3Outcome {
            exclusive: true,
            reason: "serialized_scaling".to_owned(),
            scaling_ratio: Some(ratio),
        })
    } else {
        Ok(Stage3Outcome {
            exclusive: false,
            reason: "parallel_ok".to_owned(),
            scaling_ratio: Some(ratio),
        })
    }
}

/// Pick up to 2 deepest tracked leaf source files (excluding manifests and `main`/`lib`).
fn pick_leaf_source_files(tree_dir: &Path) -> Vec<PathBuf> {
    let Ok(out) = git(tree_dir, &["ls-files", "-z"]) else {
        return Vec::new();
    };
    let mut candidates: Vec<(usize, usize, PathBuf)> = Vec::new();
    for raw in out.split('\0').filter(|s| !s.is_empty()) {
        let path = PathBuf::from(raw);
        let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
            continue;
        };
        let priority = match ext {
            "swift" | "rs" | "ts" | "tsx" | "js" | "py" | "go" | "m" | "mm" | "c" | "cpp" | "h" => {
                0
            }
            "txt" | "md" | "sh" => 1,
            _ => continue,
        };
        let fname = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        if matches!(
            fname,
            "Package.swift"
                | "Cargo.toml"
                | "main.rs"
                | "lib.rs"
                | "main.swift"
                | "build.rs"
                | "setup.py"
        ) {
            continue;
        }
        // `git ls-files` also lists tracked symlinks and submodules; never probe those.
        if !is_regular_file_no_follow(&tree_dir.join(&path)) {
            continue;
        }
        let depth = path.components().count();
        candidates.push((priority, usize::MAX - depth, path));
    }
    candidates.sort();
    candidates.into_iter().take(2).map(|(_, _, p)| p).collect()
}

fn comment_line_for(path: &Path, ecosystem: &str) -> &'static str {
    match path.extension().and_then(|e| e.to_str()) {
        Some("swift" | "rs" | "ts" | "tsx" | "js" | "go" | "m" | "mm" | "c" | "cpp" | "h") => {
            "// swarm-calibrate-probe\n"
        }
        Some("py" | "sh" | "rb" | "yaml" | "yml" | "toml") => "# swarm-calibrate-probe\n",
        _ if matches!(ecosystem, "xcode" | "swiftpm" | "cargo" | "go" | "node") => {
            "// swarm-calibrate-probe\n"
        }
        _ => "# swarm-calibrate-probe\n",
    }
}

/// Measure clean checkout footprint (`D_checkout`) before Stage 1, subtracting
/// any pre-existing git-ignored build outputs when re-calibrating a warm slot.
pub(crate) fn measure_clean_checkout_bytes(tree_dir: &Path) -> io::Result<u64> {
    let total = dir_size_bytes(tree_dir)?;
    let preexisting_ignored = git_ignored_entries_bytes(tree_dir);
    Ok(total.saturating_sub(preexisting_ignored))
}

/// Measure black-box build artifact footprint (`D_build`) as
/// `dir_size(derived_dir) + max(0, dir_size(tree_dir) - clean_checkout_bytes)`
/// so custom in-tree build directories (e.g. `work/NativeBuild`) are accounted
/// for accurately without ecosystem-specific directory lists.
pub(crate) fn measure_build_artifacts_bytes(
    tree_dir: &Path,
    derived_dir: &Path,
    clean_checkout_bytes: u64,
) -> io::Result<u64> {
    let derived_bytes = if derived_dir.exists() {
        dir_size_bytes(derived_dir)?
    } else {
        0
    };
    let tree_after = dir_size_bytes(tree_dir)?;
    let in_tree_growth = tree_after.saturating_sub(clean_checkout_bytes);
    Ok(derived_bytes.saturating_add(in_tree_growth))
}

fn git_ignored_entries_bytes(tree_dir: &Path) -> u64 {
    let Ok(out) = git_command(tree_dir)
        .args([
            "ls-files",
            "--others",
            "--ignored",
            "--exclude-standard",
            "--directory",
            "-z",
        ])
        .output()
    else {
        return 0;
    };
    if !out.status.success() {
        return 0;
    }
    let mut paths: Vec<PathBuf> = out
        .stdout
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .filter_map(|raw| std::str::from_utf8(raw).ok())
        .map(|rel| PathBuf::from(rel.trim_end_matches('/')))
        .collect();
    paths.sort();
    let mut accepted: Vec<PathBuf> = Vec::new();
    let mut sum = 0u64;
    for rel in paths {
        if accepted.iter().any(|prev| rel.starts_with(prev)) {
            continue;
        }
        let full = tree_dir.join(&rel);
        if let Ok(meta) = fs::symlink_metadata(&full) {
            let bytes = if meta.is_dir() {
                dir_size_bytes(&full).unwrap_or(0)
            } else {
                meta.len()
            };
            sum = sum.saturating_add(bytes);
            accepted.push(rel);
        }
    }
    sum
}

/// Read the config file calibration will overwrite, if it exists. A missing
/// file is fine; any other read error, or contents that do not parse, is an
/// error that names the path.
fn read_existing_output_config(path: &Path) -> io::Result<Option<SwarmConfig>> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(io::Error::new(
                e.kind(),
                format!("cannot read {}: {e}", path.display()),
            ))
        }
    };
    SwarmConfig::from_toml_str(&text).map(Some).map_err(|e| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("invalid TOML in {}: {e}", path.display()),
        )
    })
}

fn remaining_budget(started: Instant, total: Duration) -> Duration {
    total
        .checked_sub(started.elapsed())
        .unwrap_or(Duration::from_secs(1))
        .max(Duration::from_secs(1))
}

fn bytes_to_mb_ceil(bytes: u64) -> u64 {
    if bytes == 0 {
        0
    } else {
        bytes.div_ceil(1024 * 1024)
    }
}

fn tail_excerpt(text: &str, max_bytes: usize) -> &str {
    let mut start = text.len().saturating_sub(max_bytes);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    &text[start..]
}

/// An undated configuration may contain manually supplied timings.
/// A zero day limit disables age-based expiry.
pub(crate) fn stale_timings(config: &crate::config::CalibrationConfig) -> bool {
    stale_at(
        config.calibrated_at_unix,
        config.stale_after_days,
        now_unix(),
    )
}

fn stale_at(calibrated: u64, days: u64, now: u64) -> bool {
    calibrated != 0 && days != 0 && now.saturating_sub(calibrated) / 86_400 >= days
}

#[test]
fn p2_features_calibration_expires_at_day_boundary() {
    assert!(!stale_at(100, 2, 100 + 172_799));
    assert!(stale_at(100, 2, 100 + 172_800));
    assert!(!stale_at(100, 1, 99));
    assert!(!stale_at(0, 1, u64::MAX));
    assert!(!stale_at(100, 0, u64::MAX));
    assert!(!stale_at(100, u64::MAX, u64::MAX));
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

// --- Platform memory probes (pure std, zero external deps) ---

fn detect_total_ram_mb() -> u64 {
    #[cfg(target_os = "macos")]
    {
        if let Ok(out) = Command::new("sysctl").args(["-n", "hw.memsize"]).output() {
            if out.status.success() {
                if let Ok(bytes) = String::from_utf8_lossy(&out.stdout).trim().parse::<u64>() {
                    return bytes / (1024 * 1024);
                }
            }
        }
        8192
    }
    #[cfg(target_os = "linux")]
    {
        if let Ok(text) = fs::read_to_string("/proc/meminfo") {
            if let Some((total_mb, _)) = parse_proc_meminfo(&text) {
                return total_mb;
            }
        }
        8192
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        8192
    }
}

fn sample_host_used_ram_mb() -> u64 {
    #[cfg(target_os = "macos")]
    {
        if let Ok(out) = Command::new("vm_stat").output() {
            if out.status.success() {
                if let Some(mb) = parse_vm_stat_used_mb(&String::from_utf8_lossy(&out.stdout)) {
                    return mb;
                }
            }
        }
        0
    }
    #[cfg(target_os = "linux")]
    {
        if let Ok(text) = fs::read_to_string("/proc/meminfo") {
            if let Some((_, used_mb)) = parse_proc_meminfo(&text) {
                return used_mb;
            }
        }
        0
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        0
    }
}

fn sample_pgid_rss_mb(target_pgid: u32) -> u64 {
    #[cfg(target_os = "macos")]
    {
        // libproc, not `ps`: `ps` cannot run inside the gate sandbox. A process
        // table that cannot be read counts as zero, as a failed `ps` did.
        swarm_workspace::proc_table::group_resident_bytes(target_pgid)
            .map_or(0, |bytes| bytes / (1024 * 1024))
    }
    #[cfg(target_os = "linux")]
    {
        sample_linux_proc_pgid_rss_mb(target_pgid)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = target_pgid;
        0
    }
}

/// Parse macOS `vm_stat` output into `(active + wired + occupied_by_compressor) * page_size` in MiB.
pub fn parse_vm_stat_used_mb(output: &str) -> Option<u64> {
    let mut page_size = 4096u64;
    let mut active = 0u64;
    let mut wired = 0u64;
    let mut compressed = 0u64;
    let mut saw_any = false;

    for line in output.lines() {
        let trimmed = line.trim();
        if let Some(idx) = trimmed.find("page size of ") {
            let rest = &trimmed[idx + "page size of ".len()..];
            if let Some(num) = rest.split_whitespace().next() {
                if let Ok(ps) = num.parse::<u64>() {
                    page_size = ps;
                }
            }
            continue;
        }
        let Some((label, val_raw)) = trimmed.split_once(':') else {
            continue;
        };
        let Ok(pages) = val_raw.trim().trim_end_matches('.').parse::<u64>() else {
            continue;
        };
        match label.trim() {
            "Pages active" => {
                active = pages;
                saw_any = true;
            }
            "Pages wired down" => {
                wired = pages;
                saw_any = true;
            }
            "Pages occupied by compressor" => {
                compressed = pages;
                saw_any = true;
            }
            _ => {}
        }
    }

    saw_any.then(|| {
        active
            .saturating_add(wired)
            .saturating_add(compressed)
            .saturating_mul(page_size)
            / (1024 * 1024)
    })
}

/// Parse `ps -ax -o pgid=,rss=` output, summing RSS (KiB -> MiB) for `target_pgid`.
pub fn parse_ps_pgid_rss_mb(output: &str, target_pgid: u32) -> u64 {
    let mut total_kib = 0u64;
    for line in output.lines() {
        let mut parts = line.split_whitespace();
        let (Some(pgid_s), Some(rss_s)) = (parts.next(), parts.next()) else {
            continue;
        };
        if pgid_s.parse::<u32>().ok() == Some(target_pgid) {
            if let Ok(kib) = rss_s.parse::<u64>() {
                total_kib = total_kib.saturating_add(kib);
            }
        }
    }
    total_kib / 1024
}

/// Parse Linux `/proc/meminfo` into `(total_mb, used_mb)`.
pub fn parse_proc_meminfo(content: &str) -> Option<(u64, u64)> {
    let mut total_kib: Option<u64> = None;
    let mut avail_kib: Option<u64> = None;
    for line in content.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            total_kib = rest.split_whitespace().next().and_then(|s| s.parse().ok());
        } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
            avail_kib = rest.split_whitespace().next().and_then(|s| s.parse().ok());
        }
    }
    let total = total_kib?;
    let used = avail_kib.map_or(0, |a| total.saturating_sub(a));
    Some((total / 1024, used / 1024))
}

#[cfg(target_os = "linux")]
fn sample_linux_proc_pgid_rss_mb(target_pgid: u32) -> u64 {
    let Ok(rd) = fs::read_dir("/proc") else {
        return 0;
    };
    let mut total_kib = 0u64;
    for entry in rd.flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if !name.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let pid_dir = entry.path();
        let Ok(stat) = fs::read_to_string(pid_dir.join("stat")) else {
            continue;
        };
        // Process name may contain spaces/parens; find last ')'.
        let Some(rparen) = stat.rfind(')') else {
            continue;
        };
        let fields: Vec<&str> = stat[rparen + 1..].split_whitespace().collect();
        // After ')': [0]=state, [1]=ppid, [2]=pgrp
        let pgrp = fields.get(2).and_then(|s| s.parse::<u32>().ok());
        if pgrp != Some(target_pgid) {
            continue;
        }
        if let Ok(status) = fs::read_to_string(pid_dir.join("status")) {
            for line in status.lines() {
                if let Some(rest) = line.strip_prefix("VmRSS:") {
                    if let Some(kib) = rest
                        .split_whitespace()
                        .next()
                        .and_then(|s| s.parse::<u64>().ok())
                    {
                        total_kib = total_kib.saturating_add(kib);
                    }
                    break;
                }
            }
        }
    }
    total_kib / 1024
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "swarm-cal-{label}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn init_mock_repo(dir: &Path) {
        fs::create_dir_all(dir.join("src/nested")).unwrap();
        git(dir, &["init", "--quiet"]).unwrap();
        fs::write(
            dir.join("src/nested/leaf_a.rs"),
            "pub fn a() -> i32 { 1 }\n",
        )
        .unwrap();
        fs::write(
            dir.join("src/nested/leaf_b.rs"),
            "pub fn b() -> i32 { 2 }\n",
        )
        .unwrap();
        git(dir, &["add", "."]).unwrap();
        git(dir, &["commit", "--quiet", "-m", "initial"]).unwrap();
    }

    #[test]
    fn parses_vm_stat_ps_and_proc_meminfo() {
        let vm = "\
Mach Virtual Memory Statistics: (page size of 16384 bytes)
Pages free:                                     6911.
Pages active:                                 100000.
Pages wired down:                              50000.
Pages occupied by compressor:                  50000.
";
        // 200_000 pages * 16384 B / 1048576 = 3125 MiB
        assert_eq!(parse_vm_stat_used_mb(vm), Some(3125));

        let ps = "  1234  20480\n  9999  10240\n  1234  40960\n";
        assert_eq!(parse_ps_pgid_rss_mb(ps, 1234), 60);

        let meminfo = "MemTotal:       16777216 kB\nMemFree:         2097152 kB\nMemAvailable:    8388608 kB\n";
        assert_eq!(parse_proc_meminfo(meminfo), Some((16384, 8192)));
    }

    #[test]
    fn stage3_auto_skip_rules_enforce_xcode_ram_and_disk_guards() {
        // Xcode on 16GB RAM auto-skips Stage 3.
        assert_eq!(
            should_auto_skip_stage3("xcode", 16_384, 30.0, 2000, 100.0, 100, 500, 8.0),
            Some("xcode_safe_skip")
        );
        // Xcode with >120s cold build auto-skips even on 64GB RAM.
        assert_eq!(
            should_auto_skip_stage3("xcode", 65_536, 150.0, 2000, 200.0, 100, 500, 8.0),
            Some("xcode_safe_skip")
        );
        // 2 * peak_rss > 0.85 * total_ram auto-skips.
        assert_eq!(
            should_auto_skip_stage3("cargo", 16_384, 20.0, 7500, 100.0, 100, 500, 8.0),
            Some("resource_bound_ram")
        );
        // Insufficient disk auto-skips.
        assert_eq!(
            should_auto_skip_stage3("cargo", 32_768, 20.0, 2000, 9.0, 512, 2048, 8.0),
            Some("resource_bound_disk")
        );
        // Healthy parallel repo proceeds to Stage 3.
        assert_eq!(
            should_auto_skip_stage3("cargo", 32_768, 10.0, 1000, 100.0, 100, 500, 8.0),
            None
        );
    }

    #[test]
    fn calibrate_fast_parallel_repo_writes_swarm_toml_and_prewarms_gate() {
        let tmp = TempDir::new("parallel");
        let repo = tmp.0.join("my-fast-repo");
        init_mock_repo(&repo);

        // Give the parallel probe real overlap. With only 50 ms of work,
        // the 25 ms polling interval and process startup on a busy runner
        // can dominate the ratio and mimic a serialized build.
        let mut opts = CalibrateOptions::new(
            &repo,
            "mkdir -p \"$SWARM_DERIVED_DATA\" && echo warm > \"$SWARM_DERIVED_DATA/stamp\" && sleep 0.5",
        );
        opts.fast_cmd = Some("echo fast-ok".to_owned());
        opts.slots_base_root = Some(tmp.0.join("slots"));
        opts.cache_base_root = Some(tmp.0.join("cache"));
        opts.disk_floor_gb = Some(0.0);

        let report = calibrate_repo(&opts).unwrap();
        assert!(!report.stage3_skipped);
        assert!(
            !report.config.calibration.exclusive,
            "{:?}",
            report.config.calibration
        );
        assert_eq!(
            report.written_path,
            repo.canonicalize().unwrap().join("swarm.toml")
        );
        assert!(report.written_path.is_file());
        // Gate slot was pre-warmed!
        assert!(report.gate_slot_dir.join("derived/stamp").is_file());
        // Ephemeral probe-b must be cleaned up by Drop guard.
        let leftovers: Vec<_> = fs::read_dir(report.gate_slot_dir.parent().unwrap())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().starts_with(".probe-b"))
            .collect();
        assert!(leftovers.is_empty(), "leftover probe-b: {leftovers:?}");

        // Source repo must remain completely clean (except generated swarm.toml).
        let status = git(&repo, &["status", "--porcelain"]).unwrap();
        assert_eq!(status.trim(), "?? swarm.toml");

        // Reload via SwarmConfig::load_for_repo and confirm values match.
        let loaded = SwarmConfig::load_for_repo(&repo).unwrap().unwrap();
        assert_eq!(loaded.repo.id, report.config.repo.id);
        assert!(!loaded.calibration.exclusive);
        assert!(loaded.calibration.fast_warm_s.is_some());
    }

    #[test]
    fn calibrate_exclusive_repo_detects_lock_contention_and_local_flag() {
        let tmp = TempDir::new("exclusive");
        let repo = tmp.0.join("my-exclusive-repo");
        init_mock_repo(&repo);

        // Only the parallel stage has a second checkout. Hold the lock
        // until the other probe actually attempts it, even on a busy host.
        let cmd = r#"
            set -eu
            set -- "$SWARM_SLOT_DIR"/../.probe-b-*
            [ -d "$1" ] || exit 0
            mkdir -p "$SWARM_CACHE_DIR"
            lock="$SWARM_CACHE_DIR/shared-sim.lock"
            if ! mkdir "$lock"; then
                [ -d "$lock" ] && touch "$SWARM_CACHE_DIR/contended"
                exit 42
            fi
            trap 'rmdir "$lock"' EXIT
            while [ ! -f "$SWARM_CACHE_DIR/contended" ]; do sleep 0.02; done
        "#;

        let mut opts = CalibrateOptions::new(&repo, cmd);
        opts.local = true;
        opts.slots_base_root = Some(tmp.0.join("slots"));
        opts.cache_base_root = Some(tmp.0.join("cache"));
        opts.disk_floor_gb = Some(0.0);

        let report = calibrate_repo(&opts).unwrap();
        assert!(!report.stage3_skipped);
        assert!(tmp
            .0
            .join("cache")
            .join(&report.config.repo.id)
            .join("contended")
            .is_file());
        assert!(report.config.calibration.exclusive);
        assert_eq!(
            report.config.calibration.exclusivity_reason,
            "lock_or_shared_state_failure"
        );
        assert_eq!(report.config.profile.max_concurrent_builds, 1);
        assert_eq!(report.config.profile.gate_lanes, 1);
        assert_eq!(
            report.written_path,
            repo.canonicalize().unwrap().join(".swarm/local.toml")
        );
        assert!(report.written_path.is_file());
        // `swarm.toml` should NOT have been created when `--local` was used.
        assert!(!repo.join("swarm.toml").exists());
        // The local file is excluded, so it does not make the checkout dirty.
        assert_eq!(git(&repo, &["status", "--porcelain"]).unwrap(), "");
        let exclude = fs::read_to_string(repo.join(".git/info/exclude")).unwrap();
        assert_eq!(
            exclude.matches("/.swarm/local.toml").count(),
            1,
            "{exclude}"
        );
        // Calibrating again does not add the pattern twice.
        exclude_local_config(&repo.canonicalize().unwrap(), &repo.join(".git")).unwrap();
        let exclude = fs::read_to_string(repo.join(".git/info/exclude")).unwrap();
        assert_eq!(
            exclude.matches("/.swarm/local.toml").count(),
            1,
            "{exclude}"
        );
    }

    #[test]
    fn a_tracked_or_already_listed_local_config_adds_no_exclude_line() {
        let tmp = TempDir::new("exclude-once");
        let repo = tmp.0.join("repo");
        fs::create_dir_all(repo.join(".swarm")).unwrap();
        git(&repo, &["init", "--quiet"]).unwrap();
        let repo = repo.canonicalize().unwrap();
        let exclude_path = repo.join(".git/info/exclude");
        let count = || {
            fs::read_to_string(&exclude_path)
                .unwrap_or_default()
                .lines()
                .filter(|line| *line == "/.swarm/local.toml")
                .count()
        };
        // Tracked: `check-ignore` says "not ignored" whatever the patterns
        // are, and a pattern would do nothing, so no line is written.
        fs::write(repo.join(".swarm/local.toml"), "").unwrap();
        git(&repo, &["add", "-f", ".swarm/local.toml"]).unwrap();
        exclude_local_config(&repo, &repo.join(".git")).unwrap();
        exclude_local_config(&repo, &repo.join(".git")).unwrap();
        assert_eq!(count(), 0);
        // Untracked again, with the line already there but negated later so
        // that Git reports the file as not ignored: still one line.
        git(&repo, &["rm", "--cached", "--quiet", ".swarm/local.toml"]).unwrap();
        fs::create_dir_all(repo.join(".git/info")).unwrap();
        fs::write(&exclude_path, "/.swarm/local.toml\n!/.swarm/local.toml\n").unwrap();
        exclude_local_config(&repo, &repo.join(".git")).unwrap();
        assert_eq!(count(), 1);
    }

    #[test]
    fn the_toolchain_version_is_asked_for_in_the_repository() {
        // `go version` is not affected by the directory, so this checks only
        // that a directory which cannot be entered is not silently replaced
        // by the process's own: every ecosystem reports "unknown" there.
        let tmp = TempDir::new("toolchain-dir");
        let missing = tmp.0.join("missing");
        for ecosystem in ["cargo", "node", "python", "go", "swiftpm"] {
            assert_eq!(
                detect_toolchain_fingerprint(ecosystem, &missing),
                format!("{ecosystem}-unknown")
            );
        }
    }

    #[test]
    fn calibrate_names_a_repository_path_that_does_not_exist() {
        let tmp = TempDir::new("missing-repo");
        let missing = tmp.0.join("myproject-typo");
        let err = calibrate_repo(&CalibrateOptions::new(&missing, "true")).unwrap_err();
        let text = err.to_string();
        assert!(text.contains("myproject-typo"), "{text}");
        assert!(text.starts_with("repository "), "{text}");
    }

    #[test]
    fn calibrate_says_when_the_repository_has_no_commits() {
        let tmp = TempDir::new("unborn");
        let repo = tmp.0.join("newproj");
        fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "--quiet"]).unwrap();
        let err = calibrate_repo(&CalibrateOptions::new(&repo, "true")).unwrap_err();
        let text = err.to_string();
        assert!(text.contains("has no commits yet"), "{text}");
        assert!(text.contains("newproj"), "{text}");
        assert!(!text.contains("rev-parse"), "{text}");
    }

    #[test]
    fn calibrate_aborts_cleanly_when_base_commit_fails() {
        let tmp = TempDir::new("red-base");
        let repo = tmp.0.join("broken-repo");
        init_mock_repo(&repo);

        let mut opts = CalibrateOptions::new(&repo, "echo boom >&2 && exit 1");
        opts.slots_base_root = Some(tmp.0.join("slots"));
        opts.cache_base_root = Some(tmp.0.join("cache"));
        opts.disk_floor_gb = Some(0.0);

        let err = calibrate_repo(&opts).unwrap_err();
        assert!(err.to_string().contains("failed full gate"), "{err}");
        assert!(err.to_string().contains("(exit 1)"), "{err}");
        assert!(!repo.join("swarm.toml").exists());
    }

    #[test]
    fn calibrate_refuses_malformed_output_config_before_any_probe() {
        let tmp = TempDir::new("malformed-out");
        let repo = tmp.0.join("malformed-config-repo");
        init_mock_repo(&repo);
        let original = "[worker]\ntimeout_s = \n";
        fs::write(repo.join(REPO_CONFIG_FILE), original).unwrap();
        let marker = tmp.0.join("probe-ran");

        // The gate command would create the marker if any probe ran.
        let mut opts = CalibrateOptions::new(&repo, format!("touch {}", marker.display()));
        opts.slots_base_root = Some(tmp.0.join("slots"));
        opts.cache_base_root = Some(tmp.0.join("cache"));
        opts.disk_floor_gb = Some(0.0);

        let err = calibrate_repo(&opts).unwrap_err();
        // calibrate_repo canonicalizes the repo path, so name the file the same way.
        let path = repo.canonicalize().unwrap().join(REPO_CONFIG_FILE);
        assert_eq!(err.kind(), io::ErrorKind::InvalidData, "{err}");
        assert!(
            err.to_string()
                .contains(&format!("invalid TOML in {}", path.display())),
            "{err}"
        );
        assert!(
            !marker.exists(),
            "a probe ran before the config was checked"
        );
        assert_eq!(
            fs::read_to_string(repo.join(REPO_CONFIG_FILE)).unwrap(),
            original
        );
    }

    #[test]
    fn detect_ecosystem_finds_nested_xcode_and_swiftpm_and_skips_build_dirs() {
        // Nested ios/Foo.xcodeproj (Swift/Xcode layout) overrides root package.json.
        let nested_xcode = TempDir::new("eco-xcode");
        fs::create_dir_all(nested_xcode.0.join("ios/Foo.xcodeproj")).unwrap();
        fs::write(nested_xcode.0.join("package.json"), "{}\n").unwrap();
        assert_eq!(detect_ecosystem(&nested_xcode.0), "xcode");

        // Nested ios/Packages/SampleApp/Package.swift at depth 3 -> swiftpm.
        let nested_spm = TempDir::new("eco-spm");
        let spm_dir = nested_spm.0.join("ios/Packages/SampleApp");
        fs::create_dir_all(&spm_dir).unwrap();
        fs::write(
            spm_dir.join("Package.swift"),
            "// swift-tools-version: 6.0\n",
        )
        .unwrap();
        assert_eq!(detect_ecosystem(&nested_spm.0), "swiftpm");

        // Ignored build dirs (`work`, `DerivedData`, `.build`, `target`, `node_modules`) are skipped.
        let skipped = TempDir::new("eco-skip");
        fs::create_dir_all(skipped.0.join("work/Fake.xcodeproj")).unwrap();
        fs::create_dir_all(skipped.0.join("DerivedData/Fake.xcworkspace")).unwrap();
        fs::create_dir_all(skipped.0.join(".build")).unwrap();
        fs::write(skipped.0.join(".build/Package.swift"), "").unwrap();
        fs::create_dir_all(skipped.0.join("node_modules/pkg")).unwrap();
        fs::write(skipped.0.join("node_modules/pkg/package.json"), "{}").unwrap();
        assert_eq!(detect_ecosystem(&skipped.0), "generic");

        // Markers deeper than depth 3 are not scanned.
        let too_deep = TempDir::new("eco-deep");
        fs::create_dir_all(too_deep.0.join("a/b/c/d/TooDeep.xcodeproj")).unwrap();
        assert_eq!(detect_ecosystem(&too_deep.0), "generic");
    }

    #[test]
    fn leaf_probe_skips_tracked_symlinks_and_never_writes_through_them() {
        let repo = TempDir::new("symlink-probe");
        let outside = TempDir::new("symlink-target");
        let target = outside.0.join("elsewhere.rs");
        let target_text = "pub fn outside() {}\n";
        fs::write(&target, target_text).unwrap();
        fs::create_dir_all(repo.0.join("src/nested")).unwrap();
        fs::create_dir_all(repo.0.join("src/deeper/one/two")).unwrap();
        git(&repo.0, &["init", "--quiet"]).unwrap();
        fs::write(
            repo.0.join("src/nested/leaf_a.rs"),
            "pub fn a() -> i32 { 1 }\n",
        )
        .unwrap();
        fs::write(
            repo.0.join("src/nested/leaf_b.rs"),
            "pub fn b() -> i32 { 2 }\n",
        )
        .unwrap();
        // Deeper than the regular files, so a depth-ordered pick would choose them first.
        std::os::unix::fs::symlink(&target, repo.0.join("src/deeper/one/two/linked.rs")).unwrap();
        std::os::unix::fs::symlink(
            outside.0.join("missing.rs"),
            repo.0.join("src/deeper/one/two/dangling.rs"),
        )
        .unwrap();
        git(&repo.0, &["add", "."]).unwrap();
        git(&repo.0, &["commit", "--quiet", "-m", "initial"]).unwrap();

        let picked = pick_leaf_source_files(&repo.0);
        assert!(!picked.is_empty());
        assert!(
            picked
                .iter()
                .all(|p| !p.ends_with("linked.rs") && !p.ends_with("dangling.rs")),
            "picked a symlink: {picked:?}"
        );

        for rel in &picked {
            let guard = FileRestoreGuard::touch_with_comment(&repo.0.join(rel), "cargo").unwrap();
            drop(guard);
        }
        assert_eq!(fs::read_to_string(&target).unwrap(), target_text);

        // Probing a symlink directly is refused, the error names the path, and the target is untouched.
        let err = FileRestoreGuard::touch_with_comment(
            &repo.0.join("src/deeper/one/two/linked.rs"),
            "cargo",
        )
        .err()
        .unwrap();
        assert!(err.to_string().contains("linked.rs"), "{err}");
        assert_eq!(fs::read_to_string(&target).unwrap(), target_text);
    }

    #[test]
    fn calibrate_measures_black_box_in_tree_build_artifacts_cold_and_warm() {
        let tmp = TempDir::new("blackbox-build");
        let repo = tmp.0.join("pd-like");
        init_mock_repo(&repo);
        fs::write(repo.join(".gitignore"), "work/\n").unwrap();
        git(&repo, &["add", ".gitignore"]).unwrap();
        git(&repo, &["commit", "--quiet", "-m", "ignore work"]).unwrap();

        // Build script writes a 2 MiB artifact into git-ignored `work/NativeBuild/`
        // (outside `$SWARM_DERIVED_DATA`), simulating a Swift/Xcode `scripts/verify`.
        let cmd = "mkdir -p work/NativeBuild && dd if=/dev/zero of=work/NativeBuild/build.bin bs=1048576 count=2 2>/dev/null";
        let mut opts = CalibrateOptions::new(&repo, cmd);
        assert_eq!(opts.budget, Duration::from_secs(1800));
        opts.slots_base_root = Some(tmp.0.join("slots"));
        opts.cache_base_root = Some(tmp.0.join("cache"));
        opts.skip_concurrency = true;
        opts.disk_floor_gb = Some(0.0);

        // Cold calibration: measures ~2 MiB in-tree build artifacts and tiny checkout.
        let cold_report = calibrate_repo(&opts).unwrap();
        assert!(
            cold_report.config.calibration.build_artifacts_mb >= 2,
            "expected >= 2 MiB build artifacts on cold calibration, got {:?}",
            cold_report.config.calibration
        );
        assert!(
            cold_report.config.calibration.checkout_mb < 2,
            "expected < 2 MiB clean checkout on cold calibration, got {:?}",
            cold_report.config.calibration
        );

        // Warm re-calibration against the SAME slot (where `work/NativeBuild/build.bin`
        // already exists before Stage 1): must still subtract pre-existing ignored
        // dirs so `checkout_mb` stays < 2 and `build_artifacts_mb` stays >= 2!
        let warm_report = calibrate_repo(&opts).unwrap();
        assert!(
            warm_report.config.calibration.build_artifacts_mb >= 2,
            "expected >= 2 MiB build artifacts on warm re-calibration, got {:?}",
            warm_report.config.calibration
        );
        assert!(
            warm_report.config.calibration.checkout_mb < 2,
            "expected < 2 MiB clean checkout on warm re-calibration, got {:?}",
            warm_report.config.calibration
        );
    }

    #[test]
    fn calibrate_writes_swarm_toml_when_stage2c_fast_probe_times_out() {
        let tmp = TempDir::new("stage2c-timeout");
        let repo = tmp.0.join("slow-fast");
        init_mock_repo(&repo);

        let mut opts = CalibrateOptions::new(&repo, "true");
        opts.fast_cmd = Some("sleep 5".to_owned());
        opts.budget = Duration::from_secs(2);
        opts.skip_concurrency = true;
        opts.slots_base_root = Some(tmp.0.join("slots"));
        opts.cache_base_root = Some(tmp.0.join("cache"));
        opts.disk_floor_gb = Some(0.0);

        let report = calibrate_repo(&opts).unwrap();
        assert!(report.written_path.is_file());
        assert_eq!(report.config.calibration.fast_warm_s, None);
        assert_eq!(report.config.gate.fast_cmd.as_deref(), Some("sleep 5"));
        // Touched leaf file in gate/tree must have been restored cleanly.
        let gate_status = git(
            &report.gate_slot_dir.join("tree"),
            &["status", "--porcelain"],
        )
        .unwrap();
        assert!(
            gate_status.trim().is_empty(),
            "dirty gate tree: {gate_status}"
        );
    }
}
