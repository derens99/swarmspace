//! Public and internal configuration types, slot environment, budget monitoring,
//! and temp-directory helpers for the integration-queue runtime.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, RwLock};
use std::time::Duration;

use crate::assist::{AssistOptions, AssistSettings};
use crate::config::{SwarmConfig, DEFAULT_DISK_FLOOR_GB};
use crate::gate_pool::WarmCheckpointManager;
use crate::interaction::InteractionGuardMode;
use crate::lifecycle::SavedRunFlags;
use crate::mutation::{resolve_mutation_timeout, MutationConfig, MutationMode};
use crate::process::RunContext;
use crate::protect::ProtectMode;
use crate::publish::PublishPolicy;
use crate::semantic::SsiMode;
use crate::train::DEFAULT_MAX_TRAIN_SIZE;
use crate::union::UnionMode;

use super::gate::Gate;

/// Backwards-compatible run configuration consumed by `swarm_queue::run`.
pub struct Run<'a> {
    pub repo: &'a Path,
    pub branch: &'a str,
    pub directory: &'a Path,
    pub test: &'a str,
    pub tasks: &'a [String],
    pub runner: &'a [String],
    /// Resolve a textual conflict by keeping both sides' lines.
    pub union: bool,
    /// Give a conflict or a failing test gate to the runner once, as a repair task.
    pub repair: bool,
    /// A Git pathspec, usually the tests. A repair that removes or rewrites
    /// landed lines under it, beyond what the task's own change did, is rejected.
    pub protect: Option<&'a str>,
    /// Give each worker a `.swarm/land` command that merges in landed work and
    /// lands the worker's checkout while its agent is still running.
    pub land: bool,
    /// Kill a runner process still running after this long. A worker's task
    /// is then recorded as `worker_failed`; a repair counts as failed.
    pub timeout: Option<Duration>,
    /// Kill the test command after this long and count the run as failed.
    pub test_timeout: Option<Duration>,
    /// Run at most this many workers at once.
    pub jobs: Option<usize>,
    /// Delete ignored files, such as build output, from the integration
    /// checkout after every test run, so each run starts cold.
    pub cold_gate: bool,
}

/// Extended run configuration exposing all Stage 1 and Stage 2 engines
/// alongside backwards-compatible `union: bool`.
pub struct RunOptions<'a> {
    pub repo: &'a Path,
    pub branch: &'a str,
    pub directory: &'a Path,
    pub test: &'a str,
    pub tasks: &'a [String],
    pub runner: &'a [String],
    /// Legacy union flag; synced with `union_mode` via `effective_union_mode()`.
    pub union: bool,
    /// Fine-grained union resolution mode (`Off`, `All`, `AppendOnly`).
    pub union_mode: UnionMode,
    /// Give a conflict or a failing test gate to the runner once, as a repair task.
    pub repair: bool,
    /// A Git pathspec, usually the tests.
    pub protect: Option<&'a str>,
    /// Give each worker a `.swarm/land` command.
    pub land: bool,
    /// Kill a runner process still running after this long.
    pub timeout: Option<Duration>,
    /// Kill the test command after this long and count the run as failed.
    pub test_timeout: Option<Duration>,
    /// Run at most this many workers at once.
    pub jobs: Option<usize>,
    /// Delete ignored files between test runs and worker syncs.
    pub cold_gate: bool,
    /// Seed worker and gate checkouts from baseline-seeded MVCC CoW checkpoints.
    pub warm_workers: bool,
    /// Start the agents while the baseline test run is still going, instead
    /// of after it. A red baseline then stops agents that have already begun.
    pub eager_workers: bool,
    /// Number of concurrent disjoint CoW test-gate lanes (`>= 1`).
    pub gate_lanes: usize,
    /// Enforcement mode for `--protect` (`Lines`, `Semantic`, `Strict`, `Identity`).
    pub protect_mode: ProtectMode,
    /// Stop the run once the cost reported in agent logs exceeds this many USD.
    pub max_cost_usd: Option<f64>,
    /// Narrow each test gate to the tests affected by the candidate's changes.
    pub affected_tests: bool,
    /// First port of the first worker's private range (default 18000).
    pub port_base: Option<u16>,
    /// Number of ports in each worker's private range.
    pub port_stride: u16,
    /// Reuse gate verdicts for identical trees and test commands.
    pub gate_cache: bool,
    /// A full test command independent of tier and change context may reuse a landing.
    pub reuse_landed_baseline: bool,
    /// Gate cache directory (implies `gate_cache`; default `<run-dir>/gate_cache`).
    pub gate_cache_dir: Option<&'a Path>,
    /// Before publishing, replay landed commits onto this trunk (`main`,
    /// `origin/main`) if it moved during the run.
    pub sync_trunk: Option<&'a str>,
    /// Optional fast-tier verification command for tiered gate trains.
    pub fast_test: Option<&'a str>,
    /// Optional worktree-safe publishing policy (enables publishing directly
    /// onto an existing target branch like `main` with CAS retry + staging).
    pub publish_policy: Option<PublishPolicy>,
    /// Enforce exclusive single-slot gate scheduling (e.g. Xcode / Simulator).
    pub exclusive_gate: bool,
    /// Maximum concurrent heavy builds permitted through the build broker.
    pub max_builds: Option<usize>,
    /// Maximum riders per group-commit gate train.
    pub max_train_size: Option<usize>,
    /// Hard volume free-space floor (GiB) enforced by slots & governor.
    pub disk_floor_gb: Option<f64>,
    /// Acquire persistent fixed-path warm slots (`gate/`, `worker-k/`) via `SlotPool`.
    pub use_slots: bool,
    /// Route gate and worker heavy builds through the priority build broker.
    pub use_broker: bool,
    /// Run the background host-telemetry feedback resource governor.
    pub use_governor: bool,
    /// Enable continuous WAL-style group-commit gate trains.
    pub train: bool,
    /// Preserve the host `TMPDIR` instead of pointing child processes at deep temp dirs.
    pub preserve_tmpdir: bool,
    /// Optional loaded repository configuration (`swarm.toml` + `.swarm/local.toml`).
    pub swarm_config: Option<SwarmConfig>,
    /// Shell text every gate command is started through (`--gate-wrapper`).
    /// `None` falls back to `[gate] wrapper` in the loaded configuration.
    pub gate_wrapper: Option<&'a str>,
    /// Check tier, flake detection, notes, run memory and dynamic tasks.
    pub assist: AssistOptions<'a>,
    /// Symbol-level Serializable Snapshot Isolation guard (`Off`, `Escalate`, `Strict`).
    pub ssi_mode: SsiMode,
    /// Diff-targeted mutation gate and proof certificate configuration.
    pub mutation: MutationConfig,
    /// Built-in semantic interaction hazard guard (`Off`, `Report`, `Enforce`).
    pub interaction_guard: InteractionGuardMode,
    /// Optional OS / microVM sandbox mode override (`None` resolves `[sandbox] mode`, defaulting to `Auto`).
    pub sandbox_mode: Option<crate::sandbox::SandboxMode>,
    /// Managed ephemeral service sidecars provisioned per worker and per gate.
    pub sidecars: Vec<crate::sidecar::SidecarSpec>,
    /// Save failed candidate commits in `objects.git` and restore their blobs on resume
    /// when the base commit still matches.
    pub restore_failed_edits: bool,
}

impl Default for RunOptions<'_> {
    fn default() -> Self {
        Self {
            repo: Path::new(""),
            branch: "",
            directory: Path::new(""),
            test: "",
            tasks: &[],
            runner: &[],
            union: false,
            union_mode: UnionMode::Off,
            repair: false,
            protect: None,
            land: false,
            timeout: None,
            test_timeout: None,
            jobs: None,
            cold_gate: false,
            warm_workers: false,
            eager_workers: false,
            gate_lanes: 1,
            protect_mode: ProtectMode::Lines,
            max_cost_usd: None,
            affected_tests: false,
            port_base: None,
            port_stride: 100,
            gate_cache: false,
            reuse_landed_baseline: false,
            gate_cache_dir: None,
            sync_trunk: None,
            fast_test: None,
            publish_policy: None,
            exclusive_gate: false,
            max_builds: None,
            max_train_size: None,
            disk_floor_gb: None,
            use_slots: false,
            use_broker: false,
            use_governor: false,
            train: false,
            preserve_tmpdir: default_preserve_tmpdir(),
            swarm_config: None,
            gate_wrapper: None,
            assist: AssistOptions::default(),
            ssi_mode: SsiMode::Off,
            mutation: MutationConfig::default(),
            interaction_guard: InteractionGuardMode::Off,
            sandbox_mode: None,
            sidecars: Vec::new(),
            restore_failed_edits: false,
        }
    }
}

impl<'a> RunOptions<'a> {
    /// The gate wrapper in force: the flag, else `[gate] wrapper`.
    pub fn effective_gate_wrapper(&self) -> Option<&str> {
        self.gate_wrapper
            .or_else(|| {
                self.swarm_config
                    .as_ref()
                    .and_then(|c| c.gate.wrapper.as_deref())
            })
            .map(str::trim)
            .filter(|w| !w.is_empty())
    }

    /// The flag set `swarm resume` needs to repeat this run.
    pub fn saved_flags(&self) -> SavedRunFlags {
        let union_mode = match self.effective_union_mode() {
            UnionMode::Off => "off",
            UnionMode::All => "all",
            UnionMode::AppendOnly => "append-only",
            UnionMode::Structural => "structural",
        };
        let protect_mode = self.protect_mode.as_str();
        let effective_ssi = self.effective_ssi_mode();
        let effective_mutation = self.effective_mutation_config();
        let effective_interaction = self.effective_interaction_guard();
        let effective_sandbox = self.effective_sandbox_config();
        // Resume may be started from another directory.
        let absolute = |dir: &Path| {
            std::path::absolute(dir)
                .unwrap_or_else(|_| dir.to_path_buf())
                .to_string_lossy()
                .into_owned()
        };
        SavedRunFlags {
            profile: None,
            union_mode: union_mode.to_owned(),
            repair: self.repair,
            land: self.land,
            batch: false,
            gate_lanes: self.gate_lanes,
            warm_workers: self.warm_workers,
            eager_workers: self.effective_eager_workers(),
            cold_gate: self.cold_gate,
            protect: self.protect.map(str::to_owned),
            protect_mode: protect_mode.to_owned(),
            hedge: false,
            hedge_stall_s: None,
            rescue_runner: None,
            max_cost_usd: self.max_cost_usd,
            affected_tests: self.affected_tests,
            port_base: self.port_base,
            port_stride: Some(self.port_stride),
            timeout_s: self.timeout.map(|limit| limit.as_secs()),
            test_timeout_s: self.test_timeout.map(|limit| limit.as_secs()),
            jobs: self.jobs,
            gate_cache: self.gate_cache,
            reuse_landed_baseline: self.effective_reuse_landed_baseline(),
            gate_cache_dir: self.gate_cache_dir.map(absolute),
            sync_trunk: self.sync_trunk.map(str::to_owned),
            fast_test: self.fast_test.map(str::to_owned),
            gate_wrapper: self.effective_gate_wrapper().map(str::to_owned),
            publish_policy: self.publish_policy.map(|p| p.as_str().to_owned()),
            exclusive_gate: self.exclusive_gate,
            max_builds: self.max_builds,
            max_train_size: self.max_train_size,
            disk_floor_gb: self.disk_floor_gb,
            use_slots: self.use_slots,
            use_broker: self.use_broker,
            use_governor: self.use_governor,
            train: self.train,
            preserve_tmpdir: Some(self.preserve_tmpdir),
            assist: Some(AssistSettings {
                check_cmd: self.assist.check_cmd.map(str::to_owned),
                flake_retries: self.assist.flake_retries,
                flake_rerun_cmd: self.assist.flake_rerun_cmd.map(str::to_owned),
                notes: false,
                collaboration: self.assist.collaboration,
                plan_reviewer: self.assist.plan_reviewer.map(str::to_owned),
                max_spawn: self.assist.max_spawn,
                memory_dir: self.assist.memory_dir.map(|dir| absolute(dir).into()),
                no_accept_preflight: self.assist.no_accept_preflight,
            }),
            ssi_mode: effective_ssi.as_str().to_owned(),
            mutation_mode: effective_mutation.mode.as_str().to_owned(),
            mutation_budget: Some(effective_mutation.budget),
            mutation_min_kill: Some(effective_mutation.min_kill_pct),
            mutation_timeout_s: Some(effective_mutation.per_mutant_timeout.as_secs().max(1)),
            interaction_guard: effective_interaction.as_str().to_owned(),
            shard_queue: String::new(),
            sandbox_mode: effective_sandbox.mode.as_str().to_owned(),
            sidecars: self
                .effective_sidecars(self.repo)
                .into_iter()
                .map(|s| s.to_cli_string())
                .collect(),
            restore_failed_edits: self.restore_failed_edits,
        }
    }

    /// Resolve the effective `UnionMode`, honoring explicit option > legacy
    /// `union: true` > `[profile] union_mode` in `swarm.toml`.
    pub fn effective_union_mode(&self) -> UnionMode {
        match self.union_mode {
            UnionMode::Off if self.union => UnionMode::All,
            UnionMode::Off => self
                .swarm_config
                .as_ref()
                .and_then(|c| c.profile.union_mode.as_deref())
                .and_then(|raw| match raw.trim().to_ascii_lowercase().as_str() {
                    "all" => Some(UnionMode::All),
                    "append-only" => Some(UnionMode::AppendOnly),
                    "structural" => Some(UnionMode::Structural),
                    "off" => Some(UnionMode::Off),
                    _ => None,
                })
                .unwrap_or(UnionMode::Off),
            mode => mode,
        }
    }

    /// Resolve the effective SSI guard mode (explicit option > `[profile] ssi`).
    pub fn effective_ssi_mode(&self) -> SsiMode {
        if self.ssi_mode.is_enabled() {
            return self.ssi_mode;
        }
        self.swarm_config
            .as_ref()
            .and_then(|c| c.profile.ssi.parse::<SsiMode>().ok())
            .unwrap_or(SsiMode::Off)
    }

    /// Resolve the effective semantic interaction guard mode (explicit option > `[protect] interaction_guard`).
    pub fn effective_interaction_guard(&self) -> InteractionGuardMode {
        if self.interaction_guard.is_enabled() {
            return self.interaction_guard;
        }
        self.swarm_config
            .as_ref()
            .and_then(|c| {
                c.protect
                    .interaction_guard
                    .parse::<InteractionGuardMode>()
                    .ok()
            })
            .unwrap_or(InteractionGuardMode::Off)
    }

    /// Resolve effective OS / microVM sandbox configuration (`sandbox_mode` > `[sandbox]` > `SandboxMode::Auto`).
    pub fn effective_sandbox_config(&self) -> crate::sandbox::SandboxConfig {
        let mut out = crate::sandbox::SandboxConfig::default();
        if let Some(cfg) = self.swarm_config.as_ref() {
            if let Ok(mode) = cfg.sandbox.mode.parse::<crate::sandbox::SandboxMode>() {
                out.mode = mode;
            }
            out.gate_network = cfg.sandbox.gate_network;
            out.worker_network = cfg.sandbox.worker_network;
            out.cpu_quota_pct = cfg.sandbox.cpu_quota_pct;
            out.memory_max_mb = cfg.sandbox.memory_max_mb;
        }
        if let Some(explicit) = self.sandbox_mode {
            out.mode = explicit;
        }
        out
    }

    /// Resolve effective ephemeral service sidecars (`[sidecars.*]` overridden/extended by CLI `--sidecar`).
    pub fn effective_sidecars(&self, repo: &Path) -> Vec<crate::sidecar::SidecarSpec> {
        let mut by_name: std::collections::BTreeMap<String, crate::sidecar::SidecarSpec> =
            std::collections::BTreeMap::new();
        if let Some(cfg) = self.swarm_config.as_ref() {
            for (name, sc) in &cfg.sidecars {
                if let Ok(kind) = sc.kind.parse::<crate::sidecar::SidecarKind>() {
                    let resolve = |raw: &Option<String>| {
                        raw.as_deref().map(|p| {
                            let path = Path::new(p);
                            if path.is_absolute() {
                                path.to_path_buf()
                            } else {
                                repo.join(path)
                            }
                        })
                    };
                    by_name.insert(
                        name.clone(),
                        crate::sidecar::SidecarSpec {
                            name: name.clone(),
                            kind,
                            template: resolve(&sc.template),
                            init_sql: resolve(&sc.init_sql),
                        },
                    );
                }
            }
        }
        for spec in &self.sidecars {
            by_name.insert(spec.name.clone(), spec.clone());
        }
        by_name.into_values().collect()
    }

    /// Resolve the effective parallel gate lane count.
    pub fn effective_gate_lanes(&self, _repo: &Path) -> usize {
        if self.effective_train_mode() || self.exclusive_gate {
            1
        } else {
            self.gate_lanes.max(1)
        }
    }

    /// Resolve the effective mutation gate configuration (explicit option > `[protect]`).
    pub fn effective_mutation_config(&self) -> MutationConfig {
        let default_timeout = Duration::from_secs(crate::mutation::DEFAULT_PER_MUTANT_TIMEOUT_SECS);
        let explicit_timeout = (self.mutation.per_mutant_timeout != default_timeout)
            .then_some(self.mutation.per_mutant_timeout.as_secs().max(1));
        let resolved_timeout = resolve_mutation_timeout(
            explicit_timeout,
            self.swarm_config.as_ref(),
            self.test_timeout,
            self.effective_fast_test_timeout(),
        );
        if self.mutation.mode.is_enabled() {
            return MutationConfig {
                per_mutant_timeout: resolved_timeout,
                ..self.mutation.clone()
            };
        }
        if let Some(cfg) = self.swarm_config.as_ref() {
            if let Ok(mode) = cfg.protect.mutation_gate.parse::<MutationMode>() {
                if mode.is_enabled() {
                    return MutationConfig {
                        mode,
                        budget: cfg.protect.mutation_budget,
                        min_kill_pct: cfg.protect.mutation_min_kill,
                        per_mutant_timeout: resolved_timeout,
                    };
                }
            }
        }
        MutationConfig {
            per_mutant_timeout: resolved_timeout,
            ..self.mutation.clone()
        }
    }

    /// Resolve whether `--eager-workers` is active (explicit flag or `[profile] eager_workers`).
    pub fn effective_eager_workers(&self) -> bool {
        self.eager_workers
            || self
                .swarm_config
                .as_ref()
                .is_some_and(|c| c.profile.eager_workers)
    }

    /// Resolve whether baseline reuse is enabled (explicit flag or `[gate] reuse_landed_baseline`).
    pub fn effective_reuse_landed_baseline(&self) -> bool {
        self.reuse_landed_baseline
            || self
                .swarm_config
                .as_ref()
                .is_some_and(|c| c.gate.reuse_landed_baseline)
    }

    /// Resolve the effective fast-tier test command (explicit option > `swarm.toml`).
    pub fn effective_fast_test(&self) -> Option<&str> {
        self.fast_test.filter(|s| !s.trim().is_empty()).or_else(|| {
            self.swarm_config
                .as_ref()
                .and_then(|c| c.gate.fast_cmd.as_deref())
                .filter(|s| !s.trim().is_empty())
        })
    }

    /// True when group-commit gate trains (or tiered trains) are enabled.
    pub fn effective_train_mode(&self) -> bool {
        self.train
            || self.effective_fast_test().is_some()
            || self.exclusive_gate
            || self.swarm_config.as_ref().is_some_and(|c| {
                matches!(c.profile.landing_mode.as_str(), "train" | "tiered-train")
            })
    }

    /// Effective concurrent build limit for the broker and governor.
    pub fn effective_max_builds(&self) -> usize {
        if self.exclusive_gate {
            return 1;
        }
        self.max_builds
            .or_else(|| {
                self.swarm_config
                    .as_ref()
                    .map(|c| c.profile.max_concurrent_builds)
            })
            .unwrap_or(1)
            .max(1)
    }

    /// Effective maximum riders per gate train.
    pub fn effective_max_train_size(&self) -> usize {
        self.max_train_size
            .or_else(|| {
                self.swarm_config
                    .as_ref()
                    .map(|c| c.profile.train_max_batch)
            })
            .unwrap_or(DEFAULT_MAX_TRAIN_SIZE)
            .max(1)
    }

    /// Effective hard disk floor in GiB.
    pub fn effective_disk_floor_gb(&self) -> f64 {
        self.disk_floor_gb
            .or_else(|| self.swarm_config.as_ref().map(|c| c.slots.disk_floor_gb))
            .unwrap_or(DEFAULT_DISK_FLOOR_GB)
    }

    /// Effective fast-tier gate timeout (from `swarm.toml` `[gate] fast_timeout_s`,
    /// falling back to `test_timeout`).
    pub fn effective_fast_test_timeout(&self) -> Option<Duration> {
        self.swarm_config
            .as_ref()
            .filter(|c| c.gate.fast_timeout_s > 0)
            .map(|c| Duration::from_secs(c.gate.fast_timeout_s))
            .or(self.test_timeout)
    }

    /// Effective `preserve_tmpdir` flag.
    pub fn effective_preserve_tmpdir(&self) -> bool {
        self.preserve_tmpdir
    }
}

impl<'a> From<Run<'a>> for RunOptions<'a> {
    fn from(run: Run<'a>) -> Self {
        Self {
            repo: run.repo,
            branch: run.branch,
            directory: run.directory,
            test: run.test,
            tasks: run.tasks,
            runner: run.runner,
            union: run.union,
            union_mode: if run.union {
                UnionMode::All
            } else {
                UnionMode::Off
            },
            repair: run.repair,
            protect: run.protect,
            land: run.land,
            timeout: run.timeout,
            test_timeout: run.test_timeout,
            jobs: run.jobs,
            cold_gate: run.cold_gate,
            ..Self::default()
        }
    }
}

/// Default `preserve_tmpdir` policy: `true` on macOS so CoreSimulator/XPC/104-byte
/// Unix domain sockets do not break under deep `<run-dir>/.../*.tmp` paths,
/// overridable via `SWARM_PRESERVE_TMPDIR=0|1`.
pub(super) fn default_preserve_tmpdir() -> bool {
    if let Ok(raw) = std::env::var("SWARM_PRESERVE_TMPDIR") {
        match raw.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" | "on" => return true,
            "0" | "false" | "no" | "off" => return false,
            _ => {}
        }
    }
    cfg!(target_os = "macos")
}

/// Optionally point a child command's `TMPDIR`/`TMP`/`TEMP` at a private
/// per-invocation temp directory. When `preserve_tmpdir` is `true`, leaves the
/// host environment's `TMPDIR` untouched (critical on macOS for CoreSimulator,
/// XPC, and 104-byte `sun_path` Unix sockets).
pub(super) fn with_temp(
    mut command: Command,
    temp: &Path,
    preserve_tmpdir: bool,
) -> io::Result<Command> {
    if preserve_tmpdir {
        return Ok(command);
    }
    fs::create_dir(temp)?;
    for key in ["TMPDIR", "TMP", "TEMP"] {
        command.env(key, temp);
    }
    Ok(command)
}

/// The private port range and service names of one worker or gate lane.
#[derive(Clone, Copy)]
pub(super) struct SlotEnv {
    /// 1-based. Workers come first, then gate lanes, then hedge rescues, so
    /// processes that run at the same time never share a range.
    pub index: usize,
    pub port_base: u16,
    pub port_stride: u16,
}

impl SlotEnv {
    pub(super) fn at(self, index: usize) -> Self {
        Self { index, ..self }
    }

    pub(super) fn port_base_for_slot(self) -> u16 {
        let offset = (self.index as u64)
            .saturating_sub(1)
            .saturating_mul(u64::from(self.port_stride));
        u16::try_from(u64::from(self.port_base).saturating_add(offset)).unwrap_or(u16::MAX)
    }

    pub(super) fn apply(self, command: &mut Command, id: &str) {
        let port =
            u64::from(self.port_base) + (self.index as u64 - 1) * u64::from(self.port_stride);
        command
            .env("SWARM_WORKER_ID", id)
            .env("SWARM_WORKER_INDEX", self.index.to_string())
            .env("SWARM_PORT_BASE", port.to_string())
            .env("SWARM_PORT_STRIDE", self.port_stride.to_string())
            .env("SWARM_TEST_DB", format!("swarm_test_{}", self.index));
    }
}

/// Where a rescue worker finds the hint given with a manual rescue request.
pub(super) const RESCUE_HINT: &str = ".swarm/rescue-hint.txt";

/// The file in the run directory that marks a run stopped by its cost cap.
pub(super) const BUDGET_MARKER: &str = "budget-exceeded";

/// The file in an agent's directory that says its task's `budget_usd` stopped it.
pub(super) const TASK_BUDGET_MARKER: &str = "task-budget-exceeded";

/// The file in the run directory that says a cost cap could not be enforced.
pub(super) const COST_UNENFORCED_MARKER: &str = "cost-cap-unenforced";

/// The `--max-cost-usd` cap and the per-task `budget_usd` caps.
pub(super) struct Budget<'a> {
    pub limit: Option<f64>,
    pub directory: &'a Path,
    pub exceeded: AtomicBool,
    /// `budget_usd` from each task's frontmatter, by task index.
    pub task_limits: Mutex<Vec<Option<f64>>>,
    /// Model/runner pricing hints per task index for token-to-USD enforcement.
    pub task_models: Mutex<Vec<Option<String>>>,
    /// Token-to-USD rate table (built-ins + `swarm.toml` `[pricing.*]` + env).
    pub pricing: crate::cost::PricingTable,
    /// What has been read of each cost log so far.
    pub logs: Mutex<CostLogs>,
    /// Set once the "cannot be enforced" warning has been printed.
    pub warned_unenforced: AtomicBool,
}

impl<'a> Budget<'a> {
    #[cfg(test)]
    pub(super) fn new(limit: Option<f64>, directory: &'a Path) -> Self {
        Self::with_pricing(limit, directory, crate::cost::PricingTable::default())
    }

    pub(super) fn with_pricing(
        limit: Option<f64>,
        directory: &'a Path,
        pricing: crate::cost::PricingTable,
    ) -> Self {
        Self {
            limit,
            directory,
            exceeded: AtomicBool::new(false),
            task_limits: Mutex::new(Vec::new()),
            task_models: Mutex::new(Vec::new()),
            pricing,
            logs: Mutex::new(CostLogs::default()),
            warned_unenforced: AtomicBool::new(false),
        }
    }

    pub(super) fn set_task_limits(&self, limits: Vec<Option<f64>>) {
        *self.task_limits.lock().unwrap_or_else(|p| p.into_inner()) = limits;
    }

    pub(super) fn set_task_models(&self, models: Vec<Option<String>>) {
        *self.task_models.lock().unwrap_or_else(|p| p.into_inner()) = models;
    }

    pub(super) fn set_task_budget_and_model(
        &self,
        task: usize,
        limit_usd: Option<f64>,
        model: Option<String>,
    ) {
        let mut limits = self.task_limits.lock().unwrap_or_else(|p| p.into_inner());
        if limits.len() <= task {
            limits.resize(task + 1, None);
        }
        limits[task] = limit_usd;
        drop(limits);

        let mut models = self.task_models.lock().unwrap_or_else(|p| p.into_inner());
        if models.len() <= task {
            models.resize(task + 1, None);
        }
        if model.is_some() {
            models[task] = model;
        }
    }

    pub(super) fn task_models_snapshot(&self) -> Vec<Option<String>> {
        self.task_models
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    pub(super) fn task_limit(&self, task: usize) -> Option<f64> {
        self.task_limits
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(task)
            .copied()
            .flatten()
    }

    /// True when any cap, for the run or for one task, is in force.
    pub(super) fn active(&self) -> bool {
        self.limit.is_some()
            || self
                .task_limits
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .iter()
                .any(Option::is_some)
    }

    /// Stop the run if the spend reported so far is over the limit, and stop
    /// any task whose own spend is over its `budget_usd`.
    pub(super) fn check(&self, ctx: &RunContext) {
        if !self.active() || self.exceeded() || ctx.stopped() {
            return;
        }
        let models = self.task_models_snapshot();
        let (spent, per_agent) = {
            let mut logs = self.logs.lock().unwrap_or_else(|p| p.into_inner());
            logs.refresh_with(self.directory, &self.pricing, &models, |_| false);
            (logs.total(), logs.per_agent())
        };
        for (agent, cost) in per_agent {
            let Some(task) = agent
                .strip_prefix("agent-")
                .and_then(|n| n.parse::<usize>().ok())
                .and_then(|n| n.checked_sub(1))
            else {
                continue;
            };
            let Some(cap) = self.task_limit(task) else {
                continue;
            };
            let marker = self.directory.join(&agent).join(TASK_BUDGET_MARKER);
            if cost > cap && !marker.exists() {
                eprintln!(
                    "swarm: {agent} spent ${cost:.4}, over its budget_usd of ${cap:.4}; stopping that task"
                );
                let _ = crate::worker_git::write_no_follow(
                    &marker,
                    format!("spent ${cost:.4}, over the task's budget_usd of ${cap:.4}\n"),
                );
                let _ = crate::control::kill_worker(self.directory, &agent);
            }
        }
        let Some(limit) = self.limit else { return };
        if spent > limit && !self.exceeded.swap(true, Ordering::SeqCst) {
            eprintln!("swarm: spent ${spent:.4}, over the ${limit:.4} budget; stopping the run");
            // The marker comes first, so every row written after the stop sees it.
            let _ = fs::write(self.directory.join(BUDGET_MARKER), format!("{spent:.6}\n"));
            ctx.request_stop();
        }
    }

    pub(super) fn exceeded(&self) -> bool {
        self.exceeded.load(Ordering::SeqCst)
    }

    /// Keep the completed attempt's charges when the same slot opens a new log.
    pub(super) fn archive_parked_log(&self, workspace: &Path) -> io::Result<()> {
        let path = workspace.join("agent.log");
        let mut archive = workspace.join("parked-agent.log");
        let mut number = 2usize;
        loop {
            match fs::symlink_metadata(&archive) {
                Ok(_) => {
                    archive = workspace.join(format!("parked-agent-{number}.log"));
                    number = number
                        .checked_add(1)
                        .ok_or_else(|| io::Error::other("too many parked agent logs"))?;
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => break,
                Err(error) => return Err(error),
            }
        }
        let mut costs = self.logs.lock().unwrap_or_else(|p| p.into_inner());
        match fs::rename(&path, &archive) {
            Ok(()) => {
                if let Some(log) = costs.logs.remove(&path) {
                    costs.logs.insert(archive, log);
                }
                Ok(())
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(io::Error::new(
                error.kind(),
                format!("archiving {}: {error}", path.display()),
            )),
        }
    }

    /// Bring reported charges forward before any worker starts in the new run.
    pub(super) fn inherit_plan_spend(&self, from: &Path, to: &Path) -> io::Result<()> {
        if !self.active() {
            return Ok(());
        }
        let mut previous = CostLogs::default();
        if let Some(raw) = crate::lifecycle::load_manifest_extra(from, "plan_prior_cost") {
            for field in raw.split(',').filter(|field| !field.is_empty()) {
                let (agent, amount) = field
                    .split_once(':')
                    .ok_or_else(|| invalid_plan_cost(from))?;
                let amount: f64 = amount.parse().map_err(|_| invalid_plan_cost(from))?;
                if !amount.is_finite() || amount < 0.0 {
                    return Err(invalid_plan_cost(from));
                }
                previous.prior.insert(agent.to_owned(), amount);
            }
        }
        previous.refresh_with(from, &self.pricing, &self.task_models_snapshot(), |_| true);
        let prior: BTreeMap<_, _> = previous
            .per_agent()
            .into_iter()
            .filter(|(agent, amount)| {
                *amount > 0.0
                    && agent
                        .strip_prefix("agent-")
                        .is_some_and(|id| id.trim_end_matches("-rescue").parse::<usize>().is_ok())
            })
            .collect();
        let record = prior
            .iter()
            .map(|(agent, amount)| format!("{agent}:{amount}"))
            .collect::<Vec<_>>()
            .join(",");
        crate::lifecycle::save_manifest_extra(to, "plan_prior_cost", &record)?;
        self.logs.lock().unwrap_or_else(|p| p.into_inner()).prior = prior;
        Ok(())
    }

    pub(super) fn plan_limit_refusal(&self, task: usize) -> Option<String> {
        if !self.active() {
            return None;
        }
        let models = self.task_models_snapshot();
        let mut costs = self.logs.lock().unwrap_or_else(|p| p.into_inner());
        costs.refresh_with(self.directory, &self.pricing, &models, |_| false);
        if self.limit.is_some_and(|cap| costs.total() >= cap) {
            return Some("run cost limit is exhausted".into());
        }
        let agent = format!("agent-{}", task + 1);
        if let Some(cap) = self.task_limit(task) {
            if costs
                .per_agent()
                .iter()
                .any(|(name, amount)| name == &agent && *amount >= cap)
            {
                return Some(format!("{agent} cost limit is exhausted"));
            }
        }
        None
    }

    /// Why `task`'s runner was stopped, if its `budget_usd` did it.
    pub(super) fn task_stop_reason(&self, workspace: &Path) -> Option<String> {
        crate::worker_git::read_control_file(&workspace.join(TASK_BUDGET_MARKER))
            .map(|reason| reason.trim().to_owned())
    }

    /// An agent finished. If a cap applies to it and its log never reported a
    /// cost, the cap is not being enforced for that runner: say so, once.
    pub(super) fn note_finished(&self, task: usize, workspace: &Path) {
        if self.limit.is_none() && self.task_limit(task).is_none() {
            return;
        }
        // Log keys use the caller's run directory, which can be relative or
        // reached through a symlink. Submissions use the canonical directory.
        let Some(agent) = workspace.file_name() else {
            return;
        };
        let workspace = self.directory.join(agent);
        let models = self.task_models_snapshot();
        let reported = {
            let mut logs = self.logs.lock().unwrap_or_else(|p| p.into_inner());
            logs.refresh_with(self.directory, &self.pricing, &models, |dir| {
                dir == workspace
            });
            logs.reported(&workspace)
        };
        if !reported
            && workspace.join("agent.log").is_file()
            && !self.warned_unenforced.swap(true, Ordering::SeqCst)
        {
            let agent = agent.to_string_lossy();
            let message = format!(
                "the cost cap cannot be enforced for this runner: the log of {agent} reports neither dollar cost nor recognizable token usage, so its spend counts as $0"
            );
            eprintln!("swarm: warning: {message}");
            let _ = fs::write(
                self.directory.join(COST_UNENFORCED_MARKER),
                format!("{message}\n"),
            );
        }
    }
}

fn invalid_plan_cost(directory: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("invalid prior plan cost in {}", directory.display()),
    )
}

/// One agent or repair log, read incrementally.
#[derive(Default)]
struct CostLog {
    /// Bytes consumed so far.
    offset: u64,
    tracker: crate::cost::TokenCostTracker,
}

impl CostLog {
    fn cost(&self) -> f64 {
        self.tracker.cost()
    }

    fn reported(&self) -> bool {
        self.tracker.reported()
    }

    fn read_more(
        &mut self,
        path: &Path,
        pricing: &crate::cost::PricingTable,
        runner_hint: Option<&str>,
        flush_eof: bool,
    ) {
        use std::io::{Read, Seek, SeekFrom};
        if self.tracker.runner_hint.is_none() {
            self.tracker.runner_hint = runner_hint.map(str::to_owned);
        }
        // The log sits in the agent directory, which the worker can write:
        // a symlink or a FIFO in its place is never opened.
        let Ok(mut file) = crate::worker_git::open_regular_no_follow(path) else {
            return;
        };
        let Ok(len) = file.metadata().map(|meta| meta.len()) else {
            return;
        };
        if len < self.offset {
            // The log was replaced (a requeued or resumed task).
            *self = Self {
                offset: 0,
                tracker: crate::cost::TokenCostTracker::with_runner_hint(
                    runner_hint.map(str::to_owned),
                ),
            };
        }
        if len == self.offset || file.seek(SeekFrom::Start(self.offset)).is_err() {
            return;
        }
        let mut bytes = Vec::new();
        if file
            .take(len - self.offset)
            .read_to_end(&mut bytes)
            .is_err()
        {
            return;
        }
        let consume_len = match bytes.iter().rposition(|&b| b == b'\n') {
            Some(end) if !flush_eof || end + 1 == bytes.len() => end + 1,
            Some(_) => bytes.len(),
            None if flush_eof && !bytes.is_empty() => bytes.len(),
            None => return,
        };
        let text = String::from_utf8_lossy(&bytes[..consume_len]);
        for line in text.lines() {
            self.tracker.feed_line(line.trim_end_matches('\r'), pricing);
        }
        self.offset += consume_len as u64;
    }
}

/// The cost logs of a run, each read from where the last read stopped rather
/// than from the start every time.
#[derive(Default)]
pub(super) struct CostLogs {
    logs: BTreeMap<PathBuf, CostLog>,
    prior: BTreeMap<String, f64>,
}

impl CostLogs {
    #[cfg(test)]
    fn refresh(&mut self, directory: &Path) {
        self.refresh_with(
            directory,
            &crate::cost::PricingTable::default(),
            &[],
            |_| false,
        );
    }

    fn refresh_with(
        &mut self,
        directory: &Path,
        pricing: &crate::cost::PricingTable,
        task_models: &[Option<String>],
        is_finished: impl Fn(&Path) -> bool,
    ) {
        let Ok(entries) = fs::read_dir(directory) else {
            return;
        };
        for entry in entries.flatten() {
            let dir_name = entry.file_name();
            let dir_str = dir_name.to_string_lossy();
            if !dir_str.starts_with("agent-") {
                continue;
            }
            let hint = crate::cost::agent_model(&dir_str, task_models);
            // Only a finished workspace can treat EOF as a record boundary.
            let workspace = entry.path();
            let flush_eof = is_finished(&workspace);
            let mut paths = vec![workspace.join("agent.log"), workspace.join("repair.log")];
            if let Ok(entries) = fs::read_dir(&workspace) {
                for saved in entries.flatten() {
                    if crate::cost::is_parked_cost_log(&saved.file_name().to_string_lossy())
                        && saved.file_type().is_ok_and(|kind| kind.is_file())
                    {
                        paths.push(saved.path());
                    }
                }
            }
            for path in paths {
                if fs::symlink_metadata(&path).is_ok_and(|meta| meta.file_type().is_file()) {
                    self.logs
                        .entry(path.clone())
                        .or_default()
                        .read_more(&path, pricing, hint, flush_eof);
                }
            }
        }
    }

    fn total(&self) -> f64 {
        self.logs.values().map(CostLog::cost).sum::<f64>() + self.prior.values().sum::<f64>()
    }

    /// The spend of each agent directory, by its name.
    fn per_agent(&self) -> Vec<(String, f64)> {
        let mut by_agent = self.prior.clone();
        for (path, log) in &self.logs {
            if let Some(agent) = path.parent().and_then(Path::file_name) {
                *by_agent
                    .entry(agent.to_string_lossy().into_owned())
                    .or_default() += log.cost();
            }
        }
        by_agent.into_iter().collect()
    }

    /// True if the agent's own log has reported a dollar or token cost.
    fn reported(&self, workspace: &Path) -> bool {
        self.logs
            .get(&workspace.join("agent.log"))
            .is_some_and(CostLog::reported)
    }
}

/// The total cost reported in the logs of every agent and repair of a run.
#[cfg(test)]
pub(super) fn spent_usd(directory: &Path) -> f64 {
    let mut logs = CostLogs::default();
    logs.refresh_with(
        directory,
        &crate::cost::PricingTable::default(),
        &[],
        |_| true,
    );
    logs.total()
}

pub(super) fn stop_note(budget: &Budget<'_>) -> &'static str {
    if budget.exceeded() {
        "# budget_exceeded\tthe cost cap stopped agents and tests. Publication is limited to verified commits."
    } else {
        "# interrupted\tagents and tests stopped. Publication is limited to verified commits."
    }
}

pub(super) struct Policy<'a> {
    pub test: Gate<'a>,
    pub union_mode: UnionMode,
    pub repair: Option<Repair<'a>>,
    pub protect: Option<&'a str>,
    pub protect_mode: ProtectMode,
    pub task_path: &'a Path,
    pub warm_manager: Option<&'a RwLock<WarmCheckpointManager>>,
    /// Disjoint connected file components within this worker's assignment,
    /// used to salvage passing components when a multi-component gate fails.
    pub components: &'a [Vec<String>],
    pub adaptive_paths: Option<&'a [String]>,
}

pub(super) struct Repair<'a> {
    pub options: &'a RunOptions<'a>,
    pub integration: &'a Path,
    pub env: SlotEnv,
    pub runner: &'a [String],
    pub task: &'a str,
    pub timeout: Option<Duration>,
    pub preserve_tmpdir: bool,
    pub mail: Option<(&'a std::sync::Mutex<super::messaging::RunMailbox>, usize)>,
}

pub(super) const REPAIR_PROMPT: &str = "\
You are the integrator for a group of coding agents. Their commits are applied
one after another to this checkout. The latest one did not go in cleanly. The
checkout holds the half-applied result: work that already landed from other
agents, plus this agent's change.

Make the checkout correct so that BOTH the already-landed work and this
agent's task are fully present. Resolve any conflict markers by keeping both
sides' intent. If the tests fail because the two changes disagree (a renamed
or moved name, a changed layout), adapt this agent's change to the landed
code. Never delete or weaken landed work or tests to get a pass. Do not commit
and do not run Git commands that change state. Work only in the current
directory.
";

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn scratch_dir(label: &str) -> std::path::PathBuf {
        static NONCE: AtomicU64 = AtomicU64::new(0);
        std::env::temp_dir().join(format!(
            "swarm-run-cfg-{}-{}-{label}",
            std::process::id(),
            NONCE.fetch_add(1, Ordering::Relaxed)
        ))
    }

    #[test]
    fn cost_logs_are_read_incrementally_and_only_whole_lines_count() {
        use std::io::Write;
        let dir = scratch_dir("cost");
        let agent = dir.join("agent-1");
        fs::create_dir_all(&agent).unwrap();
        let log_path = agent.join("agent.log");
        let mut log = fs::File::create(&log_path).unwrap();
        writeln!(log, "{{\"cost_usd\": 0.25}}").unwrap();
        // A line that is still being written.
        write!(log, "{{\"cost_usd\": 0.5").unwrap();
        log.flush().unwrap();

        let mut logs = CostLogs::default();
        logs.refresh(&dir);
        assert_eq!(logs.total(), 0.25);
        let offset = logs.logs[&log_path].offset;
        assert_eq!(offset, 19, "only the finished line is consumed");

        writeln!(log, "0}}").unwrap();
        log.flush().unwrap();
        logs.refresh(&dir);
        assert_eq!(
            logs.total(),
            0.75,
            "the finished line counts once, as 0.500"
        );
        assert!(logs.logs[&log_path].offset > offset);
        logs.refresh(&dir);
        assert_eq!(logs.total(), 0.75, "nothing is counted twice");

        // `total_cost_usd` supersedes the itemised costs of the same log.
        writeln!(log, "{{\"total_cost_usd\": 2.0}}").unwrap();
        log.flush().unwrap();
        logs.refresh(&dir);
        assert_eq!(logs.total(), 2.0);
        assert_eq!(spent_usd(&dir), 2.0);
        assert!(logs.reported(&agent));
        assert_eq!(logs.per_agent(), vec![("agent-1".to_owned(), 2.0)]);

        // A replaced log starts again from its beginning.
        fs::write(&log_path, "{\"cost_usd\": 0.1}\n").unwrap();
        logs.refresh(&dir);
        assert_eq!(logs.total(), 0.1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn repeated_parking_keeps_every_attempts_cost() {
        let dir = scratch_dir("repeated-parking");
        let agent = dir.join("agent-1");
        fs::create_dir_all(&agent).unwrap();
        let budget = Budget::new(None, &dir);
        for (name, cost) in [("parked-agent.log", 0.5), ("parked-agent-2.log", 0.75)] {
            fs::write(
                agent.join("agent.log"),
                format!("{{\"total_cost_usd\":{cost}}}\n"),
            )
            .unwrap();
            budget.archive_parked_log(&agent).unwrap();
            assert!(agent.join(name).is_file());
        }
        fs::write(agent.join("agent.log"), "{\"total_cost_usd\":0.25}\n").unwrap();
        assert_eq!(spent_usd(&dir), 1.5);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn completion_and_plan_checks_preserve_a_live_peers_partial_charge() {
        use std::io::Write;
        let dir = scratch_dir("concurrent-cost");
        let first = dir.join("agent-1");
        let second = dir.join("agent-2");
        fs::create_dir_all(&first).unwrap();
        fs::create_dir_all(&second).unwrap();
        // The finished worker's final record has no trailing newline.
        fs::write(first.join("agent.log"), r#"{"cost_usd":0.25}"#).unwrap();
        let mut log = fs::File::create(second.join("agent.log")).unwrap();
        log.write_all(b"{\"cost_usd\":0.25}\n{\"cost_usd\":")
            .unwrap();

        let budget = Budget::new(Some(1.0), &dir);
        budget.note_finished(0, &first);
        assert!(budget.plan_limit_refusal(0).is_none());
        assert_eq!(budget.logs.lock().unwrap().total(), 0.5);

        log.write_all(b"0.75}\n").unwrap();
        drop(log);
        budget.note_finished(1, &second);
        assert!(budget.plan_limit_refusal(1).is_some());
        assert_eq!(budget.logs.lock().unwrap().total(), 1.25);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_cap_that_cannot_be_enforced_is_reported_once() {
        let dir = scratch_dir("unenforced");
        for agent in ["agent-1", "agent-2"] {
            fs::create_dir_all(dir.join(agent)).unwrap();
            fs::write(dir.join(agent).join("agent.log"), "did the work\n").unwrap();
        }
        let uncapped = Budget::new(None, &dir);
        uncapped.note_finished(0, &dir.join("agent-1"));
        assert!(!dir.join(COST_UNENFORCED_MARKER).exists());

        let capped = Budget::new(Some(1.0), &dir);
        capped.note_finished(0, &dir.join("agent-1"));
        let first = fs::read_to_string(dir.join(COST_UNENFORCED_MARKER)).unwrap();
        assert!(
            first.contains("agent-1") && first.contains("cannot be enforced"),
            "{first}"
        );
        capped.note_finished(1, &dir.join("agent-2"));
        assert_eq!(
            fs::read_to_string(dir.join(COST_UNENFORCED_MARKER)).unwrap(),
            first
        );

        // A per-task cap alone is enough to warn, and a log with a cost is fine.
        let other = scratch_dir("task-cap");
        fs::create_dir_all(other.join("agent-1")).unwrap();
        fs::write(other.join("agent-1/agent.log"), "{\"cost_usd\": 0.1}\n").unwrap();
        let per_task = Budget::new(None, &other);
        per_task.set_task_limits(vec![Some(5.0)]);
        assert!(per_task.active());
        per_task.note_finished(0, &other.join("agent-1"));
        assert!(!other.join(COST_UNENFORCED_MARKER).exists());
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&other);
    }

    /// A run with no `swarm.toml` and a run whose `swarm.toml` leaves a key
    /// out must behave the same for every setting that has both a
    /// configuration key and a command-line default.
    #[test]
    fn config_defaults_match_the_defaults_of_a_run_without_a_config_file() {
        use crate::config::SwarmConfig;
        let none = RunOptions::default();
        let file = RunOptions {
            swarm_config: Some(SwarmConfig::default()),
            ..RunOptions::default()
        };
        let cfg = SwarmConfig::default();

        // (setting, without a file, with a file that sets nothing)
        let agree: [(&str, String, String); 9] = [
            (
                "[profile] train_max_batch / --max-train-size",
                none.effective_max_train_size().to_string(),
                file.effective_max_train_size().to_string(),
            ),
            (
                "[profile] max_concurrent_builds / --max-builds",
                none.effective_max_builds().to_string(),
                file.effective_max_builds().to_string(),
            ),
            (
                "[slots] disk_floor_gb / --disk-floor-gb",
                none.effective_disk_floor_gb().to_string(),
                file.effective_disk_floor_gb().to_string(),
            ),
            (
                "[profile] gate_lanes / --gate-lanes",
                none.gate_lanes.to_string(),
                cfg.profile.gate_lanes.max(1).to_string(),
            ),
            (
                "[profile] landing_mode / --train",
                none.effective_train_mode().to_string(),
                file.effective_train_mode().to_string(),
            ),
            (
                "[gate] fast_cmd / --fast-test",
                format!("{:?}", none.effective_fast_test()),
                format!("{:?}", file.effective_fast_test()),
            ),
            (
                "[gate] wrapper / --gate-wrapper",
                format!("{:?}", none.effective_gate_wrapper()),
                format!("{:?}", file.effective_gate_wrapper()),
            ),
            (
                "[gate] flake_retries / --flake-retry",
                AssistOptions::default().flake_retries.to_string(),
                cfg.gate.flake_retries.to_string(),
            ),
            (
                "[worker] max_spawn / --max-spawn",
                AssistOptions::default().max_spawn.to_string(),
                cfg.worker.max_spawn.to_string(),
            ),
        ];
        for (setting, without_file, with_file) in agree {
            assert_eq!(without_file, with_file, "{setting}");
        }
        assert_eq!(
            cfg.profile.train_max_batch,
            crate::train::DEFAULT_MAX_TRAIN_SIZE
        );
        assert_eq!(
            cfg.slots.disk_floor_gb,
            crate::config::DEFAULT_DISK_FLOOR_GB
        );
        assert_eq!(cfg.gate.check_cmd, None);
        assert_eq!(cfg.gate.flake_rerun_cmd, None);
        assert!(!AssistOptions::default().shared_notes());
        if std::env::var_os("SWARM_PRESERVE_TMPDIR").is_none() {
            assert_eq!(none.preserve_tmpdir, cfg.profile.preserve_tmpdir);
        }

        // These differ on purpose: a `swarm.toml` opts the repository into the
        // calibrated profile. A change to either side must be a decision.
        assert_eq!(none.test_timeout, None, "--test-timeout: no limit");
        assert_eq!(cfg.gate.timeout_s, 300, "[gate] timeout_s");
        assert_eq!(none.jobs, None, "--jobs: one worker per task");
        assert_eq!(cfg.profile.max_concurrent_agents, 4);
        assert_eq!(none.protect_mode, ProtectMode::Lines);
        assert_eq!(cfg.protect.mode, "identity");
        assert_eq!(none.publish_policy, None);
        assert_eq!(cfg.profile.publish_policy, "ff-clean");
    }

    #[test]
    fn with_temp_preserves_tmpdir_when_enabled_and_overrides_when_disabled() {
        let dir = scratch_dir("preserve");
        let cmd = with_temp(Command::new("sh"), &dir, true).unwrap();
        assert!(!dir.exists(), "preserve_tmpdir must not create temp dir");
        assert!(cmd.get_envs().next().is_none());

        let dir2 = scratch_dir("override");
        let cmd2 = with_temp(Command::new("sh"), &dir2, false).unwrap();
        assert!(dir2.is_dir(), "non-preserving mode must create temp dir");
        let envs: Vec<(&std::ffi::OsStr, Option<&std::ffi::OsStr>)> = cmd2.get_envs().collect();
        for key in ["TMPDIR", "TMP", "TEMP"] {
            assert!(
                envs.iter()
                    .any(|(k, v)| *k == std::ffi::OsStr::new(key) && *v == Some(dir2.as_os_str())),
                "missing env {key}"
            );
        }
        let _ = fs::remove_dir_all(&dir2);
    }

    #[test]
    fn budget_enforces_token_only_codex_logs_without_total_cost_usd() {
        let dir = scratch_dir("codex-tokens");
        let agent = dir.join("agent-1");
        fs::create_dir_all(&agent).unwrap();
        let log_path = agent.join("agent.log");
        // 100k uncached input ($0.125) + 30k output ($0.30) at default codex rates = $0.425
        fs::write(
            &log_path,
            "{\"type\":\"turn.completed\",\"model\":\"gpt-5\",\"usage\":{\"input_tokens\":100000,\"cached_input_tokens\":0,\"output_tokens\":30000}}\n",
        )
        .unwrap();

        let budget = Budget::new(Some(0.25), &dir);
        budget.set_task_models(vec![Some("codex".to_owned())]);
        let ctx = RunContext::new(false, false);
        assert!(!ctx.stopped());
        budget.check(&ctx);
        assert!(
            budget.exceeded(),
            "codex token cost ($0.425) must trigger $0.25 budget"
        );
        assert!(ctx.stopped());
        assert!(dir.join(BUDGET_MARKER).exists());
        budget.note_finished(0, &agent);
        assert!(!dir.join(COST_UNENFORCED_MARKER).exists());
        let _ = fs::remove_dir_all(&dir);
    }
}
