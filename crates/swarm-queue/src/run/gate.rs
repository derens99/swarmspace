//! Test-gate execution, structured `GateOutcome` / `GateTier` seam, `GateCache`
//! integration, trunk synchronization, and concurrent gate-lane spawning.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::{self, Write};
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Mutex, RwLock};
use std::thread::Scope;
use std::time::{Duration, Instant};

use swarm_coord::{AcquireRequest, BuildPriority, DepCone};
use swarm_workspace::CheckpointStore;

use crate::affected::select_affected_test_cmd_with_memory;
use crate::assist::{failing_test_ids, AssistRuntime};
#[cfg(unix)]
use crate::broker::{AcquireResult, BrokerClient, ENV_BROKER_SOCK, ENV_HEAVY_TOKEN_HELD};
use crate::delegated::{
    build_delegated_env, cone_fingerprint_for, is_escalation_exit_code, select_gate_command,
    write_changed_files_file, DelegatedEnvInputs, DelegatedGateConfig, DelegatedTier,
};
use crate::events::EventLog;
use crate::gate_cache::{GateCache, GateCacheEntry, GateCacheKeyV2, MAX_LOG_EXCERPT};
use crate::gate_pool::WarmCheckpointManager;
use crate::intent::{build_peer_delta_brief, extract_blamed_paths, extract_diagnostic_from_file};
use crate::process::{
    gate_command, gate_command_with_writable, git, spawn_in_group, wait_limited, RunContext,
};
use crate::publish::RebasedCandidate;
use crate::test_manifest::{parse_auto, TestId, TestManifest, TestOutcome};
use crate::trunk::{self, TrunkSyncConfig, TrunkSyncOutcome};
use crate::worker_git;

use super::config::{with_temp, RunOptions, SlotEnv};
use super::report::record;
use super::state::{Event, GateLaneDone, LandRequest};
use super::workspace::{publish_tip, setup_worker_tree, Integration};

static LANE_NONCE: AtomicU64 = AtomicU64::new(1);

/// While a test command runs in a persistent slot's checkout, the slot
/// records its process group, so that a later run can stop it if this
/// coordinator dies without doing so.
struct SlotOwnerRecord(Option<(std::path::PathBuf, u32)>);

impl SlotOwnerRecord {
    fn new(tree: &Path, pid: u32) -> Self {
        Self(
            swarm_workspace::slot_dir_of_tree(tree).and_then(|slot_dir| {
                swarm_workspace::record_slot_owner(&slot_dir, pid)
                    .ok()
                    .map(|()| (slot_dir, pid))
            }),
        )
    }
}

impl Drop for SlotOwnerRecord {
    fn drop(&mut self) {
        if let Some((slot_dir, pid)) = self.0.take() {
            swarm_workspace::clear_slot_owner(&slot_dir, pid);
        }
    }
}

pub(super) fn next_lane_nonce() -> u64 {
    LANE_NONCE.fetch_add(1, Ordering::Relaxed)
}

/// Which verification tier a gate execution ran at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum GateTier {
    Baseline,
    Fast,
    Full,
    Train,
}

impl GateTier {
    pub(super) fn as_delegated(self) -> DelegatedTier {
        match self {
            Self::Baseline => DelegatedTier::Baseline,
            Self::Fast => DelegatedTier::Fast,
            Self::Full => DelegatedTier::Full,
            Self::Train => DelegatedTier::Train,
        }
    }

    fn timing_tier_str(self) -> &'static str {
        match self {
            Self::Fast => "fast",
            Self::Baseline | Self::Full | Self::Train => "full",
        }
    }
}

/// Shared live gate latency EWMA & OOM kill counter feeding `ResourceGovernor`.
#[derive(Default)]
pub(super) struct GateTelemetry {
    inner: Mutex<GateTelemetryInner>,
}

#[derive(Default)]
struct GateTelemetryInner {
    ewma_s: Option<f64>,
    oom_kills: u32,
}

impl GateTelemetry {
    pub(super) fn record(&self, elapsed: Duration, oom: bool) {
        let s = elapsed.as_secs_f64();
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        if s.is_finite() && s >= 0.0 {
            guard.ewma_s = Some(match guard.ewma_s {
                Some(prev) => 0.3 * s + 0.7 * prev,
                None => s,
            });
        }
        if oom {
            guard.oom_kills = guard.oom_kills.saturating_add(1);
        }
    }

    pub(super) fn snapshot(&self) -> (Option<f64>, u32) {
        let guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        (guard.ewma_s, guard.oom_kills)
    }
}

/// Broker handle & telemetry sink attached to `Gate` when `use_broker` is active.
pub(super) struct GateBroker<'a> {
    #[cfg(unix)]
    pub client: &'a BrokerClient,
    pub run_id: &'a str,
    pub telemetry: &'a GateTelemetry,
}

/// Structured outcome of a single test-gate execution, feeding cache storage,
/// latency telemetry, and downstream integrity checks without re-running tests.
#[derive(Clone, Debug)]
pub(super) struct GateOutcome {
    pub passed: bool,
    pub exit_code: Option<i32>,
    pub elapsed: Duration,
    /// The selected test command was answered from the gate cache.
    pub cache_hit: bool,
    pub tier: GateTier,
    pub escalated_to_full: bool,
    pub narrowed: bool,
    pub changed_files: Vec<String>,
    pub manifest: Option<TestManifest>,
    /// Tests that failed and then passed on a rerun of the same tree.
    pub flaky: Vec<String>,
    /// Tasks whose acceptance check failed before or after the test gate.
    pub accept_failed: Vec<usize>,
    /// First failing acceptance command's status, absent on timeout or signal.
    pub accept_failure_code: Option<i32>,
    /// Extra diagnostic shown to the agent ahead of the log excerpt.
    pub note: String,
}

/// Which tasks' acceptance checks run after a gate passes.
#[derive(Clone, Copy, Debug, Default)]
pub(super) enum AcceptSel<'a> {
    #[default]
    None,
    One(usize),
    Many(&'a [usize]),
}

impl AcceptSel<'_> {
    fn tasks(&self) -> &[usize] {
        match self {
            Self::None => &[],
            Self::One(task) => std::slice::from_ref(task),
            Self::Many(tasks) => tasks,
        }
    }
}

/// The test command and how long it may run.
#[derive(Clone, Copy)]
pub(super) struct Gate<'a> {
    pub script: &'a str,
    pub timeout: Option<Duration>,
    /// Optional separate timeout for `GateTier::Fast` invocations (`gate.fast_timeout_s`).
    pub fast_timeout: Option<Duration>,
    /// Environment of the lane the gate runs in.
    pub env: SlotEnv,
    pub affected: bool,
    /// The commit a candidate is compared with to select affected tests.
    pub tip: Option<&'a str>,
    pub cache: Option<&'a GateCache>,
    pub reuse_landed_baseline: bool,
    /// Preserve the host `TMPDIR` instead of pointing it at `<log>.tmp`.
    pub preserve_tmpdir: bool,
    /// Verification tier for this gate invocation.
    pub tier: GateTier,
    /// Optional delegated affected-test contract (`fast_cmd`, `full_cmd`, `always_full`).
    pub delegated: Option<&'a DelegatedGateConfig>,
    /// Toolchain version fingerprint for `GateCacheKeyV2`.
    pub toolchain_fingerprint: &'a str,
    /// Expanded `[cache.env]` variables (`SWARM_DERIVED_DATA`, etc.).
    pub cache_env: Option<&'a BTreeMap<String, String>>,
    /// Optional build broker client & telemetry sink.
    pub broker: Option<&'a GateBroker<'a>>,
    /// Optional structured event log for broker events.
    pub event_log: Option<&'a EventLog>,
    /// Flake ledger, acceptance table and counters.
    pub assist: Option<&'a AssistRuntime>,
    /// Tasks whose acceptance checks run after this gate passes.
    pub accept_tasks: AcceptSel<'a>,
    /// Managed ephemeral service sidecars provisioned per gate slot.
    pub sidecars: &'a [crate::sidecar::SidecarSpec],
    /// Run-wide directory under which per-gate sidecar files/daemons are created.
    pub sidecars_root: Option<&'a Path>,
    /// Force the full test suite (bypass narrowed affected/fast tiers and fast
    /// cache verdicts), e.g. when `SsiMode::Escalate` detects a concurrency hazard.
    pub force_full: bool,
}

impl<'a> Gate<'a> {
    pub(super) fn has_acceptance(&self) -> bool {
        self.assist.is_some_and(|assist| {
            let checks = assist.accept.read().unwrap_or_else(|p| p.into_inner());
            self.accept_tasks
                .tasks()
                .iter()
                .any(|task| checks.contains_key(task))
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn from_run(
        options: &'a RunOptions<'a>,
        cache: Option<&'a GateCache>,
        slot_env: SlotEnv,
        task_count: usize,
        preserve_tmpdir: bool,
        delegated: Option<&'a DelegatedGateConfig>,
        toolchain_fingerprint: &'a str,
        cache_env: Option<&'a BTreeMap<String, String>>,
        broker: Option<&'a GateBroker<'a>>,
        event_log: Option<&'a EventLog>,
        assist: Option<&'a AssistRuntime>,
    ) -> Self {
        Self {
            cache,
            reuse_landed_baseline: options.effective_reuse_landed_baseline(),
            script: options.test,
            timeout: options.test_timeout,
            fast_timeout: options.effective_fast_test_timeout(),
            env: slot_env.at(task_count + 1),
            affected: options.affected_tests,
            tip: None,
            preserve_tmpdir,
            tier: GateTier::Full,
            delegated,
            toolchain_fingerprint,
            cache_env,
            broker,
            event_log,
            assist,
            accept_tasks: AcceptSel::None,
            sidecars: &[],
            sidecars_root: None,
            force_full: false,
        }
    }
}

pub(super) fn test(
    tree: &Path,
    commit: &str,
    gate: Gate<'_>,
    path: &Path,
    ctx: &RunContext,
) -> io::Result<GateOutcome> {
    // An out-of-scope submission must not even enter the project gate.
    if let Some(goal) = &ctx.goal {
        if gate.tip.is_some() && !goal.paths.is_empty() {
            crate::autopilot::check_paths(tree, &goal.base, commit, &goal.paths)?;
        }
    }
    if let Some(pilot) = &ctx.pilot {
        if gate.tip.is_some() {
            pilot.check_diff(tree, &pilot.base, commit)?;
        } else if pilot.base != commit {
            return Err(io::Error::other("autopilot baseline changed"));
        }
    }
    let changed_files: Vec<String> = if let Some(tip) = gate.tip {
        let diff = git(
            tree,
            &["diff", "--name-only", "--no-renames", "-z", tip, commit],
        )?;
        nul_separated_paths(&diff)
    } else {
        Vec::new()
    };

    let requested_tier = if gate.force_full && gate.tip.is_some() {
        GateTier::Full
    } else {
        requested_gate_tier(gate.tip.is_some(), gate.tier)
    };
    let effective_gate = if gate.force_full {
        Gate {
            cache: None,
            affected: false,
            tier: requested_tier,
            ..gate
        }
    } else {
        gate
    };

    let (script, effective_tier, cone, narrowed, forced_full) = if effective_gate.force_full {
        let full_cmd = effective_gate
            .delegated
            .map_or(effective_gate.script, |dcfg| dcfg.full_cmd.as_str());
        (
            full_cmd.to_owned(),
            GateTier::Full,
            String::new(),
            false,
            true,
        )
    } else if let Some(dcfg) = effective_gate.delegated {
        let selected = select_gate_command(dcfg, requested_tier.as_delegated(), &changed_files);
        let eff_tier = gate_tier_of(selected.effective_tier);
        let cone = cone_fingerprint_for(selected.effective_tier, &changed_files);
        let (narrowed, escalated) =
            delegated_selection_flags(requested_tier, eff_tier, selected.forced_full);
        (selected.command, eff_tier, cone, narrowed, escalated)
    } else if effective_gate.affected && effective_gate.tip.is_some() {
        let memory_dir = effective_gate.assist.and_then(|a| a.memory_dir.as_deref());
        let selection = select_affected_test_cmd_with_memory(
            tree,
            &changed_files,
            effective_gate.script,
            memory_dir,
        );
        let selection = if std::env::var_os("SWARM_NATIVE_CHECKS").as_deref()
            == Some(std::ffi::OsStr::new("1"))
        {
            crate::affected::native::refine(
                ctx,
                tree,
                &changed_files,
                effective_gate.script,
                selection,
            )
        } else {
            selection
        };
        if selection.narrowed {
            (
                selection.command,
                GateTier::Fast,
                affected_cone(&changed_files),
                true,
                false,
            )
        } else {
            (
                effective_gate.script.to_owned(),
                requested_tier,
                String::new(),
                false,
                false,
            )
        }
    } else {
        (
            effective_gate.script.to_owned(),
            requested_tier,
            String::new(),
            false,
            false,
        )
    };

    let preflight = acceptance_before_gate(tree, commit, effective_gate, path, ctx)?;
    if !preflight.failed.is_empty() {
        return Ok(GateOutcome {
            passed: false,
            exit_code: None,
            elapsed: preflight.elapsed,
            cache_hit: false,
            tier: effective_tier,
            escalated_to_full: false,
            narrowed: false,
            changed_files,
            manifest: None,
            flaky: Vec::new(),
            accept_failed: preflight.failed,
            accept_failure_code: preflight.failure_code,
            note: preflight.note,
        });
    }

    let first = execute_single_gate(
        tree,
        commit,
        effective_gate,
        path,
        &script,
        effective_tier,
        &cone,
        narrowed,
        forced_full,
        &changed_files,
        &[],
        false,
        ctx,
    )?;

    // Dedicated exit code 86 from a delegated fast script -> immediate escalation to full_cmd.
    let escalate = escalates_to_full(
        effective_tier,
        first.exit_code,
        ctx.stopped(),
        effective_gate.delegated.is_some(),
    );
    let (mut outcome, final_script, final_tier, final_cone) =
        match (escalate, effective_gate.delegated) {
            (true, Some(dcfg)) => {
                let full_script = dcfg.full_cmd.clone();
                let mut escalated = execute_single_gate(
                    tree,
                    commit,
                    effective_gate,
                    path,
                    &full_script,
                    GateTier::Full,
                    "",
                    false,
                    true,
                    &changed_files,
                    &[],
                    false,
                    ctx,
                )?;
                escalated.elapsed += first.elapsed;
                escalated.cache_hit = false;
                escalated.escalated_to_full = true;
                (escalated, full_script, GateTier::Full, String::new())
            }
            _ => (first, script, effective_tier, cone),
        };

    if !outcome.passed {
        outcome = rerun_if_flaky(
            tree,
            commit,
            effective_gate,
            path,
            &final_script,
            final_tier,
            &final_cone,
            &changed_files,
            outcome,
            ctx,
        )?;
    }
    if !outcome.passed && !ctx.stopped() && !changed_files.is_empty() {
        if let Some(assist) = effective_gate.assist {
            let log_text = crate::worker_git::read_text_no_follow(path).unwrap_or_default();
            let failed_ids = failing_test_ids(outcome.manifest.as_ref(), &log_text);
            if !failed_ids.is_empty() {
                for file in &changed_files {
                    assist.record_sensitivity(file, &failed_ids, "gate_fail");
                }
            }
        }
    }
    // Do not charge preflight time to cached test results or flake reruns.
    outcome.elapsed += preflight.elapsed;
    if outcome.passed && effective_gate.tip.is_some() {
        let accepted = run_acceptance(tree, effective_gate, path, ctx)?;
        outcome.passed = accepted.failed.is_empty();
        outcome.elapsed += accepted.elapsed;
        outcome.accept_failed = accepted.failed;
        outcome.accept_failure_code = accepted.failure_code;
        if !accepted.note.is_empty() {
            if !outcome.note.is_empty() {
                outcome.note.push('\n');
            }
            outcome.note.push_str(&accepted.note);
        }
    }
    if let Some(assist) = effective_gate.assist {
        assist.record_gate(
            outcome.tier.timing_tier_str(),
            outcome.elapsed.as_secs_f64(),
            outcome.passed,
        );
    }
    Ok(outcome)
}

/// The paths of `git diff --name-only -z` output.
fn nul_separated_paths(diff: &str) -> Vec<String> {
    diff.split('\0')
        .filter(|p| !p.is_empty())
        .map(str::to_owned)
        .collect()
}

/// A gate with no tip to compare against verifies the base itself.
fn requested_gate_tier(has_tip: bool, tier: GateTier) -> GateTier {
    if has_tip {
        tier
    } else {
        GateTier::Baseline
    }
}

fn gate_tier_of(tier: DelegatedTier) -> GateTier {
    match tier {
        DelegatedTier::Baseline => GateTier::Baseline,
        DelegatedTier::Fast => GateTier::Fast,
        DelegatedTier::Full => GateTier::Full,
        DelegatedTier::Train => GateTier::Train,
    }
}

/// The tiers whose passing verdict also answers a baseline gate for the same
/// tree, command and toolchain.
///
/// A run's baseline is very often the tree an earlier run landed: that tree
/// already passed the complete command as the head of a train or as a full
/// verification, and the queue published it as verified on that evidence. A
/// narrowed gate has a cone and a fast gate has its own tier, so neither is
/// ever carried over.
fn carried_baseline_tiers(tier: GateTier, cone: &str) -> &'static [GateTier] {
    if tier == GateTier::Baseline && cone.is_empty() {
        &[GateTier::Train, GateTier::Full]
    } else {
        &[]
    }
}

/// `(narrowed, escalated)` for a delegated gate command: it is narrowed when
/// the fast command really runs, and escalated when a fast request was
/// forced to the full command (an always-full path, too many files).
fn delegated_selection_flags(
    requested: GateTier,
    effective: GateTier,
    forced_full: bool,
) -> (bool, bool) {
    (
        effective == GateTier::Fast && !forced_full,
        requested == GateTier::Fast && forced_full,
    )
}

/// The gate cache cone of an affected-tests run: the changed paths, sorted
/// and without repeats.
fn affected_cone(changed_files: &[String]) -> String {
    let mut paths = changed_files.to_vec();
    paths.sort();
    paths.dedup();
    paths.join("\n")
}

/// A delegated fast command that exits with the escalation code asks for
/// the full command, unless the run is stopping.
fn escalates_to_full(
    effective: GateTier,
    exit_code: Option<i32>,
    stopped: bool,
    delegated: bool,
) -> bool {
    effective == GateTier::Fast && is_escalation_exit_code(exit_code) && !stopped && delegated
}

/// The fast tier has its own limit when one is configured.
fn gate_timeout(
    tier: GateTier,
    fast_timeout: Option<Duration>,
    timeout: Option<Duration>,
) -> Option<Duration> {
    if tier == GateTier::Fast {
        fast_timeout.or(timeout)
    } else {
        timeout
    }
}

/// What flake detection does about one red gate execution.
#[derive(Clone, Debug, PartialEq, Eq)]
enum RerunPlan {
    /// Rerun only these tests through `flake_rerun_cmd`. Chosen only when
    /// they account for the whole failure.
    Targeted(Vec<String>),
    /// Rerun the complete original test command.
    Full,
    /// Believe the failure.
    Keep,
}

/// What one red gate execution left behind.
#[derive(Clone, Copy)]
struct FailureEvidence<'a> {
    exit_code: Option<i32>,
    manifest: Option<&'a TestManifest>,
    /// The failing tests the run names (`failing_test_ids`).
    ids: &'a [String],
    log: &'a str,
}

/// Log lines that report a build that did not finish. A build error is not
/// the failure of any one test, whichever tests the log also names.
const BUILD_FAILURE_MARKERS: &[&str] = &[
    "error: could not compile",
    "error[E",
    "error: aborting due to",
    "** BUILD FAILED **",
    "** TEST BUILD FAILED **",
    "Testing cancelled because the build failed",
    "[build failed]",
    "[setup failed]",
    "linker command failed",
    "error: linking with",
    "clang: error:",
    "collect2: error:",
    "compilation terminated",
    "error: emit-module command failed",
    "error TS",
    "SyntaxError:",
    "ERROR collecting",
    "ImportError while importing test module",
    "Interrupted: ",
];

/// Log lines that report a process dying rather than a test failing.
const CRASH_MARKERS: &[&str] = &[
    "(signal: ",
    "process didn't exit successfully",
    "Segmentation fault",
    "core dumped",
    "Abort trap",
    "Bus error",
    "Illegal instruction",
    "SIGSEGV",
    "SIGABRT",
    "SIGKILL",
    "SIGBUS",
    "SIGILL",
    "stack overflow",
    "fatal runtime error",
    "fatal error:",
    "Fatal error:",
    "FATAL ERROR:",
    "thread 'main' panicked",
    "Restarting after unexpected exit",
    "Exited with signal code",
    "Exited with unexpected signal code",
    "Program crashed",
    "Test crashed",
    "INTERNALERROR",
    "out of memory",
    "Out of memory",
];

/// Decide how to rerun a red gate. A build error names no tests and is never
/// rerun, and neither is a timeout, a signal kill or an OOM kill. The targeted
/// command reruns only the named tests, so it may clear a failure only when
/// those tests are all that failed; anything else is rerun in full.
fn plan_flake_rerun(evidence: &FailureEvidence<'_>, targeted_cmd: bool) -> RerunPlan {
    // A timeout or signal kill has no exit code; exit 137 is an OOM kill.
    if evidence.exit_code.is_none() || evidence.exit_code == Some(137) || evidence.ids.is_empty() {
        return RerunPlan::Keep;
    }
    if targeted_cmd && unexplained_failure(evidence).is_none() {
        RerunPlan::Targeted(evidence.ids.to_vec())
    } else {
        RerunPlan::Full
    }
}

/// Why the failing tests a red gate names do not account for its whole
/// failure, or `None` when they do. Errs towards "unexplained": that costs a
/// complete rerun, while the opposite mistake turns a red gate green.
fn unexplained_failure(evidence: &FailureEvidence<'_>) -> Option<&'static str> {
    match evidence.exit_code {
        None => return Some("the test command was killed or timed out"),
        // 124 and 125 are `timeout` giving up, 126 and 127 the shell failing
        // to run a command, and anything above a signal death it reports.
        Some(code) if !(1..=123).contains(&code) => {
            return Some("the exit status is not an ordinary test failure");
        }
        Some(_) => {}
    }
    if evidence.ids.is_empty() {
        return Some("the failure names no test");
    }
    if let Some(manifest) = evidence.manifest.filter(|m| !m.is_empty()) {
        if manifest.failed_count() == 0 {
            return Some("the test manifest records no failed test");
        }
        if manifest
            .entries
            .values()
            .any(|record| record.outcome == TestOutcome::Unknown)
        {
            return Some("the test manifest has tests with no known outcome");
        }
    }
    unexplained_in_log(evidence.log, evidence.ids)
}

/// Scan a failed gate's log for a failure that the rerun IDs cannot
/// account for: a build error, a crash, or a runner summary that counts more
/// failures or failed test binaries than the log names.
fn unexplained_in_log(log: &str, ids: &[String]) -> Option<&'static str> {
    // Failed tests counted by Cargo, pytest and unittest summaries.
    let mut reported = 0usize;
    let mut cargo_started = 0usize;
    let mut cargo_finished = 0usize;
    let mut cargo_failed_suites = 0usize;
    let mut cargo_failed_target_lines = 0usize;
    let mut cargo_failed_targets = 0usize;
    let mut go_failures = Vec::new();
    // The manifest qualifies Go names by package, the log fallback does not.
    let covers_go_test = |pkg: &str, name: &str| {
        let qualified = TestId::canonical(pkg, name);
        ids.iter().any(|id| id == name || id == qualified.as_str())
    };
    for raw in log.lines() {
        let line = raw.trim();
        if BUILD_FAILURE_MARKERS.iter().any(|m| line.contains(m)) {
            return Some("the log reports a build error");
        }
        if CRASH_MARKERS.iter().any(|m| line.contains(m))
            || matches!(line, "Killed" | "Terminated" | "Aborted")
            || line.starts_with("Killed: ")
            || line.starts_with("panic: ")
        {
            return Some("the log reports a crash outside a test");
        }

        // Cargo: `running 3 tests` ... `test result: FAILED. 1 passed; 2 failed; ...`
        if let Some(rest) = line.strip_prefix("running ") {
            let mut words = rest.split_whitespace();
            if words.next().is_some_and(|n| n.parse::<usize>().is_ok())
                && matches!(words.next(), Some("test" | "tests"))
                && words.next().is_none()
            {
                cargo_started += 1;
            }
        } else if let Some(rest) = line.strip_prefix("test result: ") {
            cargo_finished += 1;
            if rest.starts_with("FAILED") {
                cargo_failed_suites += 1;
                reported = reported.saturating_add(number_before(rest, " failed").unwrap_or(0));
            }
        } else if line.starts_with("error: test failed, to rerun pass") {
            cargo_failed_target_lines += 1;
        } else if let Some(rest) = line.strip_prefix("error: ") {
            // `error: 2 targets failed:` under `--no-fail-fast`.
            let mut words = rest.split_whitespace();
            if let (Some(count), Some("target" | "targets"), Some("failed:")) =
                (words.next(), words.next(), words.next())
            {
                cargo_failed_targets =
                    cargo_failed_targets.saturating_add(count.parse().unwrap_or(0));
            }
        } else if line.starts_with('{') {
            // libtest JSON: `{ "type": "suite", "event": "failed", "failed": 2, ... }`
            let compact: String = line.chars().filter(|c| !c.is_whitespace()).collect();
            if compact.contains("\"type\":\"suite\"") {
                if compact.contains("\"event\":\"started\"") {
                    cargo_started += 1;
                } else if compact.contains("\"event\":\"failed\"") {
                    cargo_finished += 1;
                    cargo_failed_suites += 1;
                    reported =
                        reported.saturating_add(number_after(&compact, "\"failed\":").unwrap_or(0));
                } else if compact.contains("\"event\":\"ok\"") {
                    cargo_finished += 1;
                }
            }
        }

        // Quiet pytest omits the surrounding '=' from its summary.
        let quiet_pytest = line.starts_with(|c: char| c.is_ascii_digit())
            && line.split_once(" in ").is_some_and(|(_, tail)| {
                tail.split_whitespace()
                    .next()
                    .and_then(|duration| duration.strip_suffix('s'))
                    .is_some_and(|seconds| seconds.parse::<f64>().is_ok())
            });
        if quiet_pytest || (line.starts_with('=') && line.ends_with('=')) {
            let inner = line.trim_matches('=').trim();
            if inner.contains(" in ") {
                for part in inner.split(", ") {
                    let mut words = part.split_whitespace();
                    if let (Some(count), Some("failed" | "error" | "errors")) =
                        (words.next(), words.next())
                    {
                        reported = reported.saturating_add(count.parse().unwrap_or(0));
                    }
                }
            }
        }
        // unittest: `FAILED (failures=2, errors=1)`
        if let Some(inner) = line
            .strip_prefix("FAILED (")
            .and_then(|rest| rest.strip_suffix(')'))
        {
            for part in inner.split(", ") {
                if let Some(("failures" | "errors" | "unexpected successes", count)) =
                    part.split_once('=')
                {
                    reported = reported.saturating_add(count.parse().unwrap_or(0));
                }
            }
        }

        // Go: every failed package (`FAIL\tpkg\t0.01s`) follows the `--- FAIL:`
        // lines of its own tests, unless it died outside them.
        if let Some(rest) = line.strip_prefix("--- FAIL: ") {
            let name = rest.rsplit_once(" (").map_or(rest, |(name, _)| name).trim();
            go_failures.push(name);
            reported = reported.saturating_add(1);
        } else if raw.starts_with("FAIL\t") || raw.starts_with("ok  \t") {
            if raw.starts_with("FAIL\t") && go_failures.is_empty() {
                return Some("a Go package failed without naming a test");
            }
            let pkg = raw.split_whitespace().nth(1).unwrap_or_default();
            if go_failures.drain(..).any(|name| !covers_go_test(pkg, name)) {
                return Some("a failed Go test is missing from the rerun");
            }
        }
    }
    if go_failures
        .into_iter()
        .any(|name| !covers_go_test("", name))
    {
        return Some("a failed Go test is missing from the rerun");
    }
    if cargo_started > cargo_finished {
        return Some("a test binary started and never reported a result");
    }
    if cargo_failed_target_lines.max(cargo_failed_targets) > cargo_failed_suites {
        return Some("a test target failed without reporting a failed test");
    }
    if reported > ids.len() {
        return Some("the test runner counts more failures than the log names");
    }
    None
}

/// The unsigned number written directly before `word` (`"2 failed"`).
fn number_before(text: &str, word: &str) -> Option<usize> {
    let head = text[..text.find(word)?].trim_end();
    let digits = head
        .rfind(|c: char| !c.is_ascii_digit())
        .map_or(head, |at| &head[at + 1..]);
    digits.parse().ok()
}

/// The unsigned number written directly after `key` (`"failed":2`).
fn number_after(text: &str, key: &str) -> Option<usize> {
    let tail = &text[text.find(key)? + key.len()..];
    let end = tail
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(tail.len());
    tail[..end].parse().ok()
}

/// Rerun a red gate that names failing tests on the same tree. Tests that
/// pass the rerun are recorded as flaky and the gate counts as green; a
/// failure that repeats is believed, and is not rerun again in this run.
///
/// With `flake_rerun_cmd`, only the named tests are rerun, and only while
/// they account for the whole failure (`plan_flake_rerun`). A failure with an
/// unexplained part, such as a build error or a crash next to the failing
/// tests, is rerun with the complete command instead: a targeted rerun never
/// ran whatever else failed, so it cannot show that it passes.
#[allow(clippy::too_many_arguments)]
fn rerun_if_flaky(
    tree: &Path,
    commit: &str,
    gate: Gate<'_>,
    path: &Path,
    script: &str,
    tier: GateTier,
    cone: &str,
    changed_files: &[String],
    first: GateOutcome,
    ctx: &RunContext,
) -> io::Result<GateOutcome> {
    let Some(assist) = gate.assist else {
        return Ok(first);
    };
    if assist.flake_retries == 0 || ctx.stopped() {
        return Ok(first);
    }
    let read_log = || crate::worker_git::read_text_no_follow(path).unwrap_or_default();
    let rerun_cmd = assist.flake_rerun_cmd.as_deref();
    // The plan for the next attempt, and why it is not a targeted one.
    let assess = |failed: &GateOutcome, ids: &[String], log: &str| {
        let evidence = FailureEvidence {
            exit_code: failed.exit_code,
            manifest: failed.manifest.as_ref(),
            ids,
            log,
        };
        let plan = plan_flake_rerun(&evidence, rerun_cmd.is_some());
        let unexplained = rerun_cmd.and_then(|_| unexplained_failure(&evidence));
        (plan, unexplained)
    };
    let first_log = read_log();
    let mut ids = failing_test_ids(first.manifest.as_ref(), &first_log);
    let (mut plan, mut unexplained) = assess(&first, &ids, &first_log);
    if plan == RerunPlan::Keep {
        return Ok(first);
    }
    let worth = assist
        .flakes
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .worth_rerun(&ids);
    if !worth {
        return Ok(first);
    }

    let rerun_gate = Gate {
        cache: None,
        ..gate
    };
    // Later targeted attempts can cover progressively fewer tests. Only the
    // newest run of the complete command has the complete evidence for
    // identity verification, and names every test a green rerun cleared.
    let mut complete_manifest = first.manifest.clone();
    let mut complete_ids = ids.clone();
    let mut last = first;
    let mut spent = Duration::ZERO;
    for attempt in 1..=assist.flake_retries {
        let kept = path.with_extension(format!("flake-{attempt}.log"));
        let _ = crate::worker_git::copy_no_follow(path, &kept);
        assist.counters.flake_reruns.fetch_add(1, Ordering::Relaxed);
        spent += last.elapsed;
        let targeted = match (&plan, rerun_cmd) {
            (RerunPlan::Targeted(targets), Some(rerun_cmd)) => Some((targets, rerun_cmd)),
            _ => None,
        };
        let was_targeted = targeted.is_some();
        let rerun = match targeted {
            Some((targets, rerun_cmd)) => {
                let ids_file = path.with_extension("rerun-tests");
                crate::worker_git::write_no_follow(&ids_file, targets.join("\n") + "\n")?;
                let extra = [("SWARM_RERUN_TESTS", ids_file.display().to_string())];
                let result = execute_single_gate(
                    tree,
                    commit,
                    rerun_gate,
                    path,
                    rerun_cmd,
                    tier,
                    cone,
                    last.narrowed,
                    last.escalated_to_full,
                    changed_files,
                    &extra,
                    true,
                    ctx,
                );
                let _ = fs::remove_file(&ids_file);
                result?
            }
            None => {
                if let Some(reason) = unexplained {
                    // The gate log is rewritten by the rerun; the kept copy is not.
                    if let Ok(mut log) = crate::worker_git::append_no_follow(&kept) {
                        let _ = writeln!(
                            log,
                            "swarm: the {} failing test(s) named here do not account for the whole failure ({reason}); rerunning the complete test command instead of the targeted rerun command",
                            ids.len()
                        );
                    }
                }
                execute_single_gate(
                    tree,
                    commit,
                    rerun_gate,
                    path,
                    script,
                    tier,
                    cone,
                    last.narrowed,
                    last.escalated_to_full,
                    changed_files,
                    &[],
                    true,
                    ctx,
                )?
            }
        };
        if ctx.stopped() {
            let mut stopped = rerun;
            stopped.elapsed += spent;
            return Ok(stopped);
        }
        if rerun.passed {
            let mut green = rerun;
            green.elapsed += spent;
            let ids = complete_ids;
            if was_targeted {
                if let Some(manifest) = complete_manifest.as_mut() {
                    for id in &ids {
                        if let Some(record) = manifest.entries.get_mut(&TestId::from(id.as_str())) {
                            record.outcome = TestOutcome::Passed;
                        }
                    }
                }
                green.manifest = complete_manifest;
            }
            assist
                .flakes
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .record_flaky(&ids);
            assist
                .counters
                .flakes_caught
                .fetch_add(1, Ordering::Relaxed);
            assist.log_flake_event(path, &ids);
            if let Ok(mut log) = crate::worker_git::append_no_follow(path) {
                let _ = writeln!(
                    log,
                    "swarm: {} test(s) failed and then passed on a rerun of the same tree; recorded as flaky (first failure kept in {}): {}",
                    ids.len(),
                    kept.file_name().unwrap_or_default().to_string_lossy(),
                    ids.join(", ")
                );
            }
            green.flaky = ids;
            return Ok(green);
        }
        let rerun_log = read_log();
        let again = failing_test_ids(rerun.manifest.as_ref(), &rerun_log);
        let same = again == ids;
        last = rerun;
        if same || again.is_empty() {
            break;
        }
        // A targeted rerun narrows the next one only when the tests it names
        // are all that failed in it; otherwise the rest of what it was asked
        // to run is unaccounted for, and the complete command runs next.
        (plan, unexplained) = assess(&last, &again, &rerun_log);
        if !was_targeted {
            complete_manifest = last.manifest.clone();
            complete_ids = again.clone();
        }
        ids = again;
        if plan == RerunPlan::Keep {
            break;
        }
    }
    assist
        .flakes
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .record_real(&ids);
    last.elapsed += spent;
    Ok(last)
}

#[derive(Default)]
pub(super) struct AcceptanceOutcome {
    pub failed: Vec<usize>,
    failure_code: Option<i32>,
    pub elapsed: Duration,
    pub note: String,
}

/// Check only opted-in riders. Use a fresh checkout per check so even ignored
/// files from a check cannot satisfy another check or change the tested tree.
fn acceptance_before_gate(
    tree: &Path,
    commit: &str,
    gate: Gate<'_>,
    path: &Path,
    ctx: &RunContext,
) -> io::Result<AcceptanceOutcome> {
    let Some(assist) = gate.assist.filter(|_| gate.tip.is_some()) else {
        return Ok(AcceptanceOutcome::default());
    };
    let mut elapsed = Duration::ZERO;
    for &task in gate.accept_tasks.tasks() {
        if !assist.accept_first.contains(&task) {
            continue;
        }
        let start = Instant::now();
        let scratch = assist
            .run_dir
            .join(format!("accept-first-{}", next_lane_nonce()));
        crate::worker_git::create_no_follow(path)?;
        fs::create_dir(&scratch)?;
        let result =
            crate::worker_git::create_detached_checkout(tree, &scratch, commit).and_then(|()| {
                acceptance_checks(
                    &scratch,
                    Gate {
                        accept_tasks: AcceptSel::One(task),
                        ..gate
                    },
                    path,
                    ctx,
                    true,
                )
            });
        let cleanup = crate::worker_git::remove_checkout(&scratch);
        let mut check = result?;
        cleanup?;
        elapsed += start.elapsed();
        if !check.failed.is_empty() {
            check.elapsed = elapsed;
            return Ok(check);
        }
    }
    Ok(AcceptanceOutcome {
        elapsed,
        ..Default::default()
    })
}

/// Run the acceptance check of every selected task in the gate's tree.
pub(super) fn run_acceptance(
    tree: &Path,
    gate: Gate<'_>,
    path: &Path,
    ctx: &RunContext,
) -> io::Result<AcceptanceOutcome> {
    acceptance_checks(tree, gate, path, ctx, false)
}

fn acceptance_checks(
    tree: &Path,
    gate: Gate<'_>,
    path: &Path,
    ctx: &RunContext,
    early: bool,
) -> io::Result<AcceptanceOutcome> {
    let mut outcome = AcceptanceOutcome::default();
    let Some(assist) = gate.assist else {
        return Ok(outcome);
    };
    let tasks = gate.accept_tasks.tasks();
    if tasks.is_empty() {
        return Ok(outcome);
    }
    for &task in tasks {
        let Some(accept_cmd) = assist.accept_for(task) else {
            continue;
        };
        if ctx.stopped() {
            outcome.failed.push(task);
            continue;
        }
        let counters = &assist.counters;
        let (runs, failures) = if early {
            (&counters.accept_first_runs, &counters.accept_first_failures)
        } else {
            (&counters.accept_runs, &counters.accept_failures)
        };
        runs.fetch_add(1, Ordering::Relaxed);
        let agent = format!("agent-{}", task + 1);
        let mut log = crate::worker_git::append_no_follow(path)?;
        writeln!(log, "\nswarm: acceptance check for {agent}: {accept_cmd}")?;
        let started = Instant::now();
        let mut cmd = gate_command(ctx, "sh", tree);
        gate.env.apply(&mut cmd, &agent);
        if let Some(cenv) = gate.cache_env {
            for (k, v) in cenv {
                cmd.env(k, v);
            }
        }
        if early {
            cmd.env("SWARM_ACCEPT_PREFLIGHT", "1");
        } else {
            cmd.env_remove("SWARM_ACCEPT_PREFLIGHT");
        }
        cmd.env("SWARM_ACCEPT_TASK", &agent)
            .args(["-c", &accept_cmd])
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log.try_clone()?);
        let mut child = spawn_in_group(&mut cmd)?;
        let slot_owner = SlotOwnerRecord::new(tree, child.id());
        let _activity = crate::progress::span(gate.event_log, "Acceptance", &agent);
        let status = wait_limited(&mut child, gate.timeout, ctx);
        drop(slot_owner);
        let status = status?;
        outcome.elapsed += started.elapsed();
        if status.is_some_and(|s| s.success()) {
            writeln!(log, "swarm: acceptance check for {agent} passed")?;
            continue;
        }
        failures.fetch_add(1, Ordering::Relaxed);
        let how = match status {
            Some(status) => status.to_string(),
            None => "timed out".to_owned(),
        };
        let phase = if early { "project gate skipped, " } else { "" };
        let message = format!(
            "ACCEPTANCE CHECK FAILED for {agent}: {phase}the task's acceptance check `{accept_cmd}` did not succeed ({how}). The task is not done until that command exits 0."
        );
        writeln!(log, "{message}")?;
        if outcome.failed.is_empty() {
            outcome.failure_code = status.and_then(|status| status.code());
        }
        outcome.failed.push(task);
        if !outcome.note.is_empty() {
            outcome.note.push('\n');
        }
        outcome.note.push_str(&message);
    }
    // An acceptance command may write files; leave the tree as the gate left it.
    if !early
        && !git(tree, &["status", "--porcelain", "--untracked-files=no"])
            .unwrap_or_default()
            .is_empty()
    {
        let _ = git(tree, &["checkout", "--quiet", "--force", "HEAD", "--", "."]);
    }
    Ok(outcome)
}

/// A detached HEAD in a coordinator-owned Git directory contains the exact
/// object ID. Never consult the stand-in .git that gate code can rewrite.
fn detached_at(tree: &Path, commit: &str) -> io::Result<bool> {
    if let Some(shadow) = worker_git::redirect_for(tree).filter(|r| r.gate_checkout) {
        worker_git::open_checkout(&shadow)?;
        if let Some(head) = worker_git::read_control_file(&shadow.git_dir.join("HEAD")) {
            if let Some(id) = head
                .strip_suffix('\n')
                .filter(|id| worker_git::is_object_id(id))
            {
                return Ok(id == commit);
            }
        }
    }
    // Let Git interpret other ref formats and ordinary checkouts.
    Ok(
        git(tree, &["symbolic-ref", "--quiet", "--short", "HEAD"]).is_err()
            && git(tree, &["rev-parse", "HEAD"])? == commit,
    )
}

#[allow(clippy::too_many_arguments)]
fn execute_single_gate(
    tree: &Path,
    commit: &str,
    gate: Gate<'_>,
    path: &Path,
    script: &str,
    tier: GateTier,
    cone: &str,
    narrowed: bool,
    escalated_to_full: bool,
    changed_files: &[String],
    extra_env: &[(&str, String)],
    retry: bool,
    ctx: &RunContext,
) -> io::Result<GateOutcome> {
    // The log usually lives in the agent directory, which the worker can
    // write to: never truncate or write through what it left at this name.
    let mut log = crate::worker_git::create_no_follow(path)?;
    if narrowed {
        writeln!(log, "affected tests: {script}")?;
    }
    let flake_detection = gate.assist.is_some_and(|a| a.flake_retries > 0);
    let fingerprint = || {
        crate::gate_cache::execution_fingerprint(
            gate.toolchain_fingerprint,
            gate.cache_env,
            extra_env,
            ctx,
            gate.sidecars,
        )
    };
    let cached = match gate
        .cache
        .and_then(|cache| fingerprint().map(|fp| (cache, fp)))
    {
        Some((cache, fingerprint)) => {
            let key = GateCacheKeyV2::new(
                GateCache::git_tree_hash(tree, commit)?,
                script,
                tier.as_delegated().as_str(),
                cone,
                &fingerprint,
            );
            let hit = cache.lookup_test(&key, !flake_detection).or_else(|| {
                // Gates can use SWARM_TIER, SWARM_BASE_SHA or changed paths.
                // The same script can therefore do different work on a baseline.
                if !gate.reuse_landed_baseline {
                    return None;
                }
                carried_baseline_tiers(tier, cone)
                    .iter()
                    .find_map(|landed| {
                        let landed_key = GateCacheKeyV2::new(
                            key.tree_hash.clone(),
                            script,
                            landed.as_delegated().as_str(),
                            cone,
                            &fingerprint,
                        );
                        cache.lookup_test(&landed_key, false)
                    })
            });
            if let Some((entry, manifest)) = hit {
                let verdict = if entry.passed { "passed" } else { "failed" };
                writeln!(
                    log,
                    "gate cache hit: {verdict} (saved {:.3}s)\n{}",
                    entry.elapsed_s, entry.log_excerpt
                )?;
                return Ok(GateOutcome {
                    passed: entry.passed,
                    exit_code: Some(entry.exit_code),
                    elapsed: Duration::ZERO,
                    cache_hit: true,
                    tier,
                    escalated_to_full,
                    narrowed,
                    changed_files: changed_files.to_vec(),
                    manifest,
                    flaky: Vec::new(),
                    accept_failed: Vec::new(),
                    accept_failure_code: None,
                    note: String::new(),
                });
            }
            Some((cache, key))
        }
        None => None,
    };

    let tasks = gate.accept_tasks.tasks();
    let agent = tasks
        .iter()
        .map(|n| format!("agent-{}", n + 1))
        .collect::<Vec<_>>()
        .join(", ");
    let gate_id = format!("gate-{}", next_lane_nonce());
    #[cfg(unix)]
    let mut broker_lease = if let Some(gb) = gate.broker {
        let priority = if tier == GateTier::Fast {
            BuildPriority::GateFast
        } else {
            BuildPriority::GateFull
        };
        let req = AcquireRequest {
            priority,
            cost: 1,
            worker: gate_id.clone(),
            run_id: gb.run_id.to_owned(),
            // Broker completions lack the manifest required by identity checks.
            key: None,
            preemptable: false,
            pid: std::process::id(),
        };
        let waiting = crate::progress::span(gate.event_log, "Build slot", &agent);
        let acquired = gb.client.acquire_with_context(&req, None, ctx);
        drop(waiting);
        match acquired {
            Ok(AcquireResult::Granted(lease)) => {
                if let Some(el) = gate.event_log {
                    el.broker_event("grant", priority.as_str(), &gate_id, "");
                }
                Some(lease)
            }
            Ok(AcquireResult::Coalesced { .. }) => {
                return Err(io::Error::other(
                    "broker coalesced an unkeyed verification gate",
                ));
            }
            Ok(AcquireResult::Shed { reason, .. }) => {
                if let Some(el) = gate.event_log {
                    el.broker_event("shed", priority.as_str(), &gate_id, reason.as_str());
                }
                None
            }
            Err(err) if ctx.stopped() => return Err(err),
            Err(err) => {
                if let Some(el) = gate.event_log {
                    el.broker_event("error", priority.as_str(), &gate_id, &err.to_string());
                }
                None
            }
        }
    } else {
        None
    };

    ctx.record_gate();
    let started = Instant::now();
    let temp = path.with_extension("tmp");
    let changed_file_path = path.with_extension("changed-files");
    // Bubblewrap can bind a directory before a test creates its outputs.
    // Never grant its parent, which also contains coordinator records.
    #[cfg(target_os = "linux")]
    let manifest_path = {
        if gate.preserve_tmpdir {
            fs::create_dir(&temp)?;
        }
        temp.join("test.manifest")
    };
    #[cfg(not(target_os = "linux"))]
    let manifest_path = path.with_extension("manifest");
    let result_bundle_path = path.with_extension("xcresult");
    let _ = fs::remove_file(&changed_file_path);
    let _ = fs::remove_file(&manifest_path);
    if result_bundle_path.exists() {
        let _ = fs::remove_dir_all(&result_bundle_path);
        let _ = fs::remove_file(&result_bundle_path);
    }

    let changed_file_opt = if !changed_files.is_empty() {
        write_changed_files_file(&changed_file_path, changed_files)?;
        Some(changed_file_path.as_path())
    } else {
        None
    };

    let delegated_env = build_delegated_env(&DelegatedEnvInputs {
        tier: tier.as_delegated(),
        base_sha: gate.tip.unwrap_or(commit),
        candidate_sha: commit,
        changed_files,
        changed_files_file: changed_file_opt,
        test_manifest: Some(manifest_path.as_path()),
        result_bundle: Some(result_bundle_path.as_path()),
    });

    let auto_junit_path = manifest_path.with_file_name("pytest-junit.xml");
    let _ = fs::remove_file(&auto_junit_path);
    let sidecar_lease = if !gate.sidecars.is_empty() {
        if let Some(root) = gate.sidecars_root {
            let run_tok = root
                .parent()
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str())
                .unwrap_or("run");
            let lease = crate::sidecar::provision_sidecars(
                gate.sidecars,
                root,
                run_tok,
                &gate_id,
                gate.env.port_base_for_slot(),
            )?;
            Some(lease)
        } else {
            None
        }
    } else {
        None
    };
    let client_dirs = sidecar_lease
        .as_ref()
        .map(|lease| lease.writable_paths())
        .unwrap_or_default();
    let mut writable = vec![
        temp.as_path(),
        manifest_path.as_path(),
        auto_junit_path.as_path(),
        result_bundle_path.as_path(),
    ];
    writable.extend(client_dirs.iter().map(|dir| dir.as_path()));
    let mut cmd = with_temp(
        gate_command_with_writable(ctx, "sh", tree, &writable),
        &temp,
        gate.preserve_tmpdir,
    )?;
    gate.env.apply(&mut cmd, &gate_id);
    if let Some(cenv) = gate.cache_env {
        for (k, v) in cenv {
            cmd.env(k, v);
        }
    }
    for (k, v) in &delegated_env {
        cmd.env(k, v);
    }
    // Out-of-the-box test-identity manifest instrumentation (zero repo wrappers needed).
    if script.contains("pytest") {
        let existing = std::env::var("PYTEST_ADDOPTS").unwrap_or_default();
        if !existing.contains("--junit-xml") {
            let added = format!(
                "{} --junit-xml={} -o junit_family=xunit2",
                existing,
                auto_junit_path.display()
            );
            cmd.env("PYTEST_ADDOPTS", added.trim());
        }
    }
    if script.contains("unittest") || script.contains("python") {
        if let Ok(hook_dir) = crate::test_trace::install_python_trace_hook(&temp) {
            let existing = std::env::var("PYTHONPATH").unwrap_or_default();
            let combined = if existing.is_empty() {
                format!("{}:.", hook_dir.display())
            } else {
                format!("{}:{existing}", hook_dir.display())
            };
            cmd.env("PYTHONPATH", combined)
                .env("SWARM_AUTO_UNITTEST_MANIFEST", "1");
        }
    }
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    if let Some(flaky_file) = gate.assist.and_then(AssistRuntime::write_flaky_file) {
        cmd.env("SWARM_FLAKY_TESTS", flaky_file);
    }
    // Export learned file->test sensitivity list in a coordinator-owned temp
    // file (outside the checkout) that is removed automatically on drop.
    struct RemoveFileOnDrop(Option<std::path::PathBuf>);
    impl Drop for RemoveFileOnDrop {
        fn drop(&mut self) {
            if let Some(ref p) = self.0 {
                let _ = fs::remove_file(p);
            }
        }
    }
    let _learned_file_guard = if !changed_files.is_empty() {
        gate.assist.and_then(|assist| {
            let learned = assist.learned_tests(changed_files, 32);
            if learned.is_empty() {
                return None;
            }
            let learned_path = assist.run_dir.join(format!("learned-tests-{gate_id}.txt"));
            let body = format!("{}\n", learned.join("\n"));
            crate::worker_git::write_no_follow(&learned_path, body).ok()?;
            cmd.env("SWARM_LEARNED_TESTS", &learned_path);
            Some(RemoveFileOnDrop(Some(learned_path)))
        })
    } else {
        None
    };
    #[cfg(unix)]
    if let Some(gb) = gate.broker {
        cmd.env(ENV_HEAVY_TOKEN_HELD, "1")
            .env(ENV_BROKER_SOCK, gb.client.socket_path());
    }
    #[cfg(unix)]
    if let Some(ref lease) = broker_lease {
        let threads = lease.allocated_threads().to_string();
        cmd.env("SWARM_ALLOCATED_THREADS", &threads)
            .env("CARGO_BUILD_JOBS", &threads)
            .env("RAYON_NUM_THREADS", &threads);
    }
    if let Some(lease) = &sidecar_lease {
        lease.apply(&mut cmd);
    }
    cmd.args(["-c", script])
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log.try_clone()?);
    let mut child = spawn_in_group(&mut cmd)?;
    #[cfg(unix)]
    if let Some(ref mut lease) = broker_lease {
        let _ = lease.register_pgid(child.id());
    }
    let effective_timeout = gate_timeout(tier, gate.fast_timeout, gate.timeout);
    let slot_owner = SlotOwnerRecord::new(tree, child.id());
    let label = if retry {
        "Test retry"
    } else if gate.tip.is_none() {
        "Baseline tests"
    } else {
        "Project tests"
    };
    let checking = crate::progress::span(gate.event_log, label, &agent);
    let waited = wait_limited(&mut child, effective_timeout, ctx);
    drop(checking);
    drop(slot_owner);
    let Some(status) = waited? else {
        let elapsed = started.elapsed();
        #[cfg(unix)]
        if let Some(lease) = broker_lease.take() {
            let wall_ms = elapsed.as_millis().min(u64::MAX as u128) as u64;
            let _ = lease.release(124, wall_ms, false);
        }
        if let Some(gb) = gate.broker {
            gb.telemetry.record(elapsed, false);
        }
        let _ = fs::remove_dir_all(&temp);
        let _ = fs::remove_file(&changed_file_path);
        let _ = fs::remove_file(&manifest_path);
        if result_bundle_path.exists() {
            let _ = fs::remove_dir_all(&result_bundle_path);
            let _ = fs::remove_file(&result_bundle_path);
        }
        match ctx.stopped() {
            true => writeln!(log, "the run was interrupted and the test command killed")?,
            false => writeln!(log, "test command timed out and was killed")?,
        }
        return Ok(GateOutcome {
            passed: false,
            exit_code: None,
            elapsed,
            cache_hit: false,
            tier,
            escalated_to_full,
            narrowed,
            changed_files: changed_files.to_vec(),
            manifest: None,
            flaky: Vec::new(),
            accept_failed: Vec::new(),
            accept_failure_code: None,
            note: String::new(),
        });
    };
    let elapsed = started.elapsed();
    let exit_code = status.code();
    let oom = exit_code == Some(137);
    #[cfg(unix)]
    if let Some(lease) = broker_lease.take() {
        let wall_ms = elapsed.as_millis().min(u64::MAX as u128) as u64;
        let _ = lease.release_with_summary(
            exit_code.unwrap_or(1),
            wall_ms,
            oom,
            if exit_code == Some(0) {
                "passed"
            } else {
                "failed"
            },
        );
        if let Some(el) = gate.event_log {
            let priority = if tier == GateTier::Fast {
                BuildPriority::GateFast
            } else {
                BuildPriority::GateFull
            };
            el.broker_event(
                "release",
                priority.as_str(),
                &gate_id,
                &format!("exit={} wall_ms={wall_ms}", exit_code.unwrap_or(1)),
            );
        }
    }
    if let Some(gb) = gate.broker {
        gb.telemetry.record(elapsed, oom);
    }

    let log_text = crate::worker_git::read_text_no_follow(path).unwrap_or_default();
    let manifest = parse_auto(
        Some(manifest_path.as_path()),
        Some(result_bundle_path.as_path()),
        Some(&log_text),
    );
    // If the gate command was invoked with an explicit caller-provided SWARM_TEST_MANIFEST
    // and no repo script wrote to it directly, emit canonical SwarmJsonl there.
    if let Some(ref m) = manifest {
        let caller_manifest = extra_env
            .iter()
            .map(|(k, v)| (*k, v.as_str()))
            .chain(
                gate.cache_env
                    .into_iter()
                    .flat_map(|c| c.iter().map(|(k, v)| (k.as_str(), v.as_str()))),
            )
            .find(|(k, _)| *k == "SWARM_TEST_MANIFEST")
            .map(|(_, v)| std::path::PathBuf::from(v));
        if let Some(ext_path) = caller_manifest {
            if !ext_path.exists() || fs::metadata(&ext_path).map_or(true, |md| md.len() == 0) {
                if let Some(parent) = ext_path.parent() {
                    let _ = fs::create_dir_all(parent);
                }
                let _ = fs::write(&ext_path, m.to_swarm_jsonl());
            }
        }
    }

    let _ = fs::remove_dir_all(&temp);
    let _ = fs::remove_file(&auto_junit_path);
    let _ = fs::remove_file(&changed_file_path);
    let _ = fs::remove_file(&manifest_path);
    if result_bundle_path.exists() {
        let _ = fs::remove_dir_all(&result_bundle_path);
        let _ = fs::remove_file(&result_bundle_path);
    }

    if !detached_at(tree, commit)? {
        return Err(io::Error::other(
            "test command changed the integration checkout's HEAD",
        ));
    }
    if status.success()
        && !git(tree, &["status", "--porcelain", "--untracked-files=no"])?.is_empty()
    {
        writeln!(log, "test command left tracked files modified")?;
        return Ok(GateOutcome {
            passed: false,
            exit_code,
            elapsed,
            cache_hit: false,
            tier,
            escalated_to_full,
            narrowed,
            changed_files: changed_files.to_vec(),
            manifest,
            flaky: Vec::new(),
            accept_failed: Vec::new(),
            accept_failure_code: None,
            note: String::new(),
        });
    }
    // Never cache an exit-86 escalation request or a signal kill. With flake
    // detection on, a red verdict is not final until its rerun. Train
    // isolation also needs the complete failure log for blame partitioning.
    if let (Some((cache, key)), Some(code)) = (cached, exit_code) {
        if !(tier == GateTier::Fast && is_escalation_exit_code(Some(code)))
            && (status.success() || (!flake_detection && log_text.len() <= MAX_LOG_EXCERPT))
            // A template can be replaced while the gate waits for a broker slot.
            && (gate.sidecars.is_empty()
                || fingerprint().as_deref() == Some(key.toolchain_fingerprint.as_str()))
        {
            let entry = GateCacheEntry {
                passed: status.success(),
                exit_code: code,
                elapsed_s: elapsed.as_secs_f64(),
                created_unix: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |since| since.as_secs()),
                log_excerpt: log_text,
            };
            if let Err(error) = cache.store_test(&key, &entry, manifest.as_ref()) {
                eprintln!("swarm: could not store gate verdict: {error}");
            }
        }
    }
    Ok(GateOutcome {
        passed: status.success(),
        exit_code,
        elapsed,
        cache_hit: false,
        tier,
        escalated_to_full,
        narrowed,
        changed_files: changed_files.to_vec(),
        manifest,
        flaky: Vec::new(),
        accept_failed: Vec::new(),
        accept_failure_code: None,
        note: String::new(),
    })
}

/// Parameters for spawning a disjoint parallel CoW gate lane.
pub(super) struct LaneSpawn<'a> {
    pub lane_id: usize,
    pub task_count: usize,
    pub request: LandRequest,
    pub verification_base: String,
    pub merged_commit: String,
    pub lane_base_tip: String,
    pub cone: DepCone,
    pub merge_elapsed: Duration,
    pub gate: Gate<'a>,
    pub accept_tasks: Vec<usize>,
    pub repo: &'a Path,
    pub objects_dir: &'a Path,
    pub integration_path: &'a Path,
    pub directory: &'a Path,
    pub warm_manager: Option<&'a RwLock<WarmCheckpointManager>>,
    pub sender: mpsc::Sender<Event>,
    pub ctx: &'a RunContext,
}

/// Spawn a scoped worker thread that checks out `merged_commit` in an isolated
/// gate lane, executes `test()`, and reports `Event::GateLaneDone`.
pub(super) fn spawn_gate_lane<'scope, 'env>(
    scope: &'scope Scope<'scope, 'env>,
    params: LaneSpawn<'env>,
) {
    scope.spawn(move || {
        let LaneSpawn {
            lane_id,
            task_count,
            request,
            verification_base,
            merged_commit,
            lane_base_tip,
            cone,
            merge_elapsed,
            gate,
            accept_tasks,
            repo,
            objects_dir,
            integration_path,
            directory,
            warm_manager,
            sender,
            ctx,
        } = params;
        let lane_dir = directory.join(format!("gate-lane-{lane_id}-{}", next_lane_nonce()));
        let lane_tree = lane_dir.join("tree");
        let setup_res = setup_worker_tree(
            repo,
            objects_dir,
            integration_path,
            warm_manager,
            &merged_commit,
            &lane_tree,
            ctx,
        )
        // The lane runs test code: from here on the coordinator's Git for it
        // goes through its own directory, never through `<lane>/tree/.git`.
        .and_then(|()| crate::worker_git::shadow_checkout(&lane_tree, objects_dir, &merged_commit));
        let test_started = Instant::now();
        let log = request.workspace.join("test.log");
        let lane_gate = Gate {
            tip: Some(&verification_base),
            env: gate.env.at(task_count + 1 + lane_id),
            accept_tasks: AcceptSel::Many(&accept_tasks),
            ..gate
        };
        let result =
            setup_res.and_then(|()| test(&lane_tree, &merged_commit, lane_gate, &log, ctx));
        let outcome = match result {
            Ok(outcome) if outcome.passed => Ok(outcome),
            Ok(outcome) => Err(lane_failure_detail(
                &request.workspace,
                &lane_tree,
                &lane_base_tip,
                &outcome,
            )),
            Err(error) => Err(format!("{error}\n")),
        };
        let test_elapsed = test_started.elapsed();
        crate::worker_git::discard_checkout(&lane_tree);
        let _ = CheckpointStore::discard_checkout(&lane_dir);
        let _ = sender.send(Event::GateLaneDone(Box::new(GateLaneDone {
            lane_id,
            request,
            verification_base,
            lane_base_tip,
            merged_commit,
            cone,
            outcome,
            merge_elapsed,
            test_elapsed,
        })));
    });
}

pub(super) fn lane_failure_detail(
    workspace: &Path,
    tree: &Path,
    tip: &str,
    outcome: &GateOutcome,
) -> String {
    let mut detail = extract_diagnostic_from_file(&workspace.join("test.log"), 3000)
        .unwrap_or_default()
        .replace(&format!("{}/", tree.display()), "");
    if !outcome.note.is_empty() {
        detail = format!("{}\n\n{detail}", outcome.note);
    }
    let init_base = super::workspace::initial_base(workspace);
    let mut focus = extract_blamed_paths(&detail);
    focus.extend(outcome.changed_files.iter().cloned());
    if let Ok(peer_brief) = build_peer_delta_brief(tree, init_base.trim(), tip, &focus) {
        if !peer_brief.is_empty() {
            if !detail.ends_with('\n') {
                detail.push('\n');
            }
            detail.push('\n');
            detail.push_str(&peer_brief);
            detail.push('\n');
        }
    }
    detail
}

/// Move the integration commits onto a trunk that advanced during the run.
/// On failure `tip` is left alone, so the verified work is still published on
/// its original base, and the run reports failure.
#[allow(clippy::too_many_arguments)]
pub(super) fn sync_with_trunk(
    repo: &Path,
    integration: &Integration,
    base: &str,
    tip: &mut String,
    cfg: &TrunkSyncConfig,
    verify: impl FnOnce(RebasedCandidate<'_>, &Path) -> io::Result<bool>,
    directory: &Path,
    report: &mut super::report::Report,
    rewrites: &mut HashMap<String, String>,
    ctx: &RunContext,
) -> io::Result<bool> {
    let synced = trunk::sync_integration_onto_trunk_with_verifier(
        repo,
        &integration.objects_repo,
        &integration.path,
        base,
        tip,
        cfg,
        directory,
        ctx,
        verify,
    );
    let failure = match synced {
        Ok(TrunkSyncOutcome::UpToDate { .. }) => return Ok(true),
        Ok(TrunkSyncOutcome::Advanced {
            new_trunk,
            rebased_tip,
            commits_replayed,
            rewritten_commits,
            ..
        }) => {
            record(
                report,
                &format!("# trunk_synced\t{new_trunk}\t{rebased_tip}\tcommits={commits_replayed}"),
            )?;
            publish_tip(&directory.join("tip"), &rebased_tip)?;
            *tip = rebased_tip;
            *rewrites = rewritten_commits;
            return Ok(true);
        }
        Ok(TrunkSyncOutcome::Conflict { new_trunk, detail }) => {
            format!("conflict with trunk {new_trunk}: {detail}")
        }
        Ok(TrunkSyncOutcome::TestsFailed {
            new_trunk,
            log_path,
        }) => format!(
            "tests failed on trunk {new_trunk}; see {}",
            log_path.display()
        ),
        Err(error) => error.to_string(),
    };
    let failure = failure.replace(['\n', '\t'], " ");
    record(report, &format!("# trunk_sync_failed\t{failure}"))?;
    eprintln!("swarm: trunk sync failed, publishing on the original base: {failure}");
    Ok(false)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use crate::assist::AssistOptions;
    use crate::test_manifest::{ManifestFormat, TestRecord};

    use super::*;

    #[test]
    fn diff_paths_are_split_on_nul_and_keep_odd_names() {
        assert_eq!(nul_separated_paths(""), Vec::<String>::new());
        assert_eq!(nul_separated_paths("a.rs\0"), ["a.rs"]);
        assert_eq!(
            nul_separated_paths("src/a b.rs\0docs/n\new.md\0"),
            ["src/a b.rs", "docs/n\new.md"]
        );
        assert_eq!(nul_separated_paths("\0\0x\0"), ["x"]);
    }

    #[test]
    fn the_requested_tier_is_baseline_without_a_tip() {
        for tier in [GateTier::Fast, GateTier::Full, GateTier::Train] {
            assert_eq!(requested_gate_tier(false, tier), GateTier::Baseline);
            assert_eq!(requested_gate_tier(true, tier), tier);
        }
        for (delegated, tier) in [
            (DelegatedTier::Baseline, GateTier::Baseline),
            (DelegatedTier::Fast, GateTier::Fast),
            (DelegatedTier::Full, GateTier::Full),
            (DelegatedTier::Train, GateTier::Train),
        ] {
            assert_eq!(gate_tier_of(delegated), tier);
            assert_eq!(tier.as_delegated(), delegated);
        }
    }

    #[test]
    fn a_delegated_gate_is_narrowed_or_escalated_never_both() {
        use GateTier::{Baseline, Fast, Full, Train};
        // (requested, effective, forced full) -> (narrowed, escalated)
        let cases = [
            ((Fast, Fast, false), (true, false)),
            // An always-full path turned a fast request into the full command.
            ((Fast, Full, true), (false, true)),
            ((Full, Full, false), (false, false)),
            ((Full, Full, true), (false, false)),
            ((Train, Train, false), (false, false)),
            ((Baseline, Baseline, false), (false, false)),
        ];
        for ((requested, effective, forced), expected) in cases {
            assert_eq!(
                delegated_selection_flags(requested, effective, forced),
                expected,
                "{requested:?} {effective:?} forced={forced}"
            );
        }
    }

    #[test]
    fn the_affected_cone_is_sorted_and_deduplicated() {
        let files = |names: &[&str]| names.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>();
        assert_eq!(affected_cone(&[]), "");
        assert_eq!(affected_cone(&files(&["b.rs", "a.rs"])), "a.rs\nb.rs");
        assert_eq!(
            affected_cone(&files(&["a.rs", "b.rs", "a.rs"])),
            "a.rs\nb.rs"
        );
        // The same set in another order is the same cache cone.
        assert_eq!(
            affected_cone(&files(&["x", "y", "z"])),
            affected_cone(&files(&["z", "x", "y"]))
        );
    }

    #[test]
    fn only_a_live_delegated_fast_gate_escalates_on_the_escalation_code() {
        let code = Some(crate::delegated::ESCALATE_FULL_EXIT_CODE);
        // (effective tier, exit code, run stopped, delegated)
        let cases = [
            ((GateTier::Fast, code, false, true), true),
            ((GateTier::Fast, Some(1), false, true), false),
            ((GateTier::Fast, Some(0), false, true), false),
            ((GateTier::Fast, None, false, true), false),
            ((GateTier::Full, code, false, true), false),
            ((GateTier::Train, code, false, true), false),
            ((GateTier::Fast, code, true, true), false),
            ((GateTier::Fast, code, false, false), false),
        ];
        for ((tier, exit, stopped, delegated), expected) in cases {
            assert_eq!(
                escalates_to_full(tier, exit, stopped, delegated),
                expected,
                "{tier:?} {exit:?} stopped={stopped} delegated={delegated}"
            );
        }
    }

    #[test]
    fn the_fast_tier_uses_its_own_timeout_when_one_is_set() {
        let (fast, full) = (Duration::from_secs(90), Duration::from_secs(300));
        // (tier, fast timeout, timeout) -> limit
        let cases = [
            ((GateTier::Fast, Some(fast), Some(full)), Some(fast)),
            ((GateTier::Fast, None, Some(full)), Some(full)),
            ((GateTier::Fast, Some(fast), None), Some(fast)),
            ((GateTier::Fast, None, None), None),
            ((GateTier::Full, Some(fast), Some(full)), Some(full)),
            ((GateTier::Train, Some(fast), Some(full)), Some(full)),
            ((GateTier::Baseline, Some(fast), None), None),
        ];
        for ((tier, fast_timeout, timeout), expected) in cases {
            assert_eq!(
                gate_timeout(tier, fast_timeout, timeout),
                expected,
                "{tier:?}"
            );
        }
    }

    const ID: &str = "test_total (tests.CartTest.test_total)";

    fn plan_for(
        exit_code: Option<i32>,
        manifest: Option<&TestManifest>,
        ids: &[&str],
        log: &str,
        targeted_cmd: bool,
    ) -> RerunPlan {
        let ids: Vec<String> = ids.iter().map(|id| (*id).to_owned()).collect();
        plan_flake_rerun(
            &FailureEvidence {
                exit_code,
                manifest,
                ids: &ids,
                log,
            },
            targeted_cmd,
        )
    }

    fn targeted(ids: &[&str]) -> RerunPlan {
        RerunPlan::Targeted(ids.iter().map(|id| (*id).to_owned()).collect())
    }

    fn manifest(entries: &[(&str, TestOutcome)]) -> TestManifest {
        let mut manifest = TestManifest::new(ManifestFormat::SwarmJsonl);
        for (id, outcome) in entries {
            manifest.insert(TestId::from(*id), TestRecord::new(*outcome));
        }
        manifest
    }

    #[test]
    fn one_failed_test_that_explains_the_failure_is_rerun_targeted() {
        let unittest = format!("FAIL: {ID}\nRan 3 tests in 0.01s\n\nFAILED (failures=1)\n");
        assert_eq!(
            plan_for(Some(1), None, &[ID], &unittest, true),
            targeted(&[ID])
        );
        let cargo = "\
running 2 tests
test cart::total ... FAILED
test cart::empty ... ok

failures:

---- cart::total stdout ----
thread 'cart::total' panicked at src/cart.rs:9:5:
assertion failed

test result: FAILED. 1 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s

error: test failed, to rerun pass `--lib`
";
        assert_eq!(
            plan_for(Some(101), None, &["cart::total"], cargo, true),
            targeted(&["cart::total"])
        );
        let pytest = "\
FAILED tests/test_a.py::test_b - AssertionError
========== 1 failed, 4 passed in 0.12s ==========
";
        assert_eq!(
            plan_for(Some(1), None, &["tests/test_a.py::test_b"], pytest, true),
            targeted(&["tests/test_a.py::test_b"])
        );
        let go = "--- FAIL: TestParse (0.00s)\nFAIL\nFAIL\texample.com/parse\t0.01s\n";
        assert_eq!(
            plan_for(Some(1), None, &["TestParse"], go, true),
            targeted(&["TestParse"])
        );
        let recorded = manifest(&[("one", TestOutcome::Failed), ("two", TestOutcome::Passed)]);
        assert_eq!(
            plan_for(Some(1), Some(&recorded), &["one"], "", true),
            targeted(&["one"])
        );
    }

    #[test]
    fn without_a_targeted_command_named_failures_rerun_the_complete_command() {
        let log = format!("FAIL: {ID}\n");
        assert_eq!(plan_for(Some(1), None, &[ID], &log, false), RerunPlan::Full);
        let broken = format!("FAIL: {ID}\nerror: could not compile `app`\n");
        assert_eq!(
            plan_for(Some(1), None, &[ID], &broken, false),
            RerunPlan::Full
        );
    }

    #[test]
    fn a_failed_test_next_to_a_build_error_is_not_rerun_targeted() {
        for marker in [
            "error: could not compile `app` (lib test) due to 1 previous error",
            "error[E0425]: cannot find value `x` in this scope",
            "** BUILD FAILED **",
            "FAIL\texample.com/other [build failed]",
            "ERROR collecting tests/test_b.py",
        ] {
            let log = format!("FAIL: {ID}\n{marker}\n");
            assert_eq!(
                plan_for(Some(1), None, &[ID], &log, true),
                RerunPlan::Full,
                "{marker}"
            );
        }
    }

    #[test]
    fn a_failed_test_next_to_a_kill_or_crash_is_not_rerun_targeted() {
        let log = format!("FAIL: {ID}\n");
        // A timeout or signal kill, and an OOM kill, are never rerun at all.
        assert_eq!(plan_for(None, None, &[ID], &log, true), RerunPlan::Keep);
        assert_eq!(plan_for(None, None, &[ID], &log, false), RerunPlan::Keep);
        assert_eq!(
            plan_for(Some(137), None, &[ID], &log, true),
            RerunPlan::Keep
        );
        // A shell reporting a signal death, a missing command or a timeout.
        for code in [0, 124, 126, 127, 134, 139, 143] {
            assert_eq!(
                plan_for(Some(code), None, &[ID], &log, true),
                RerunPlan::Full,
                "exit {code}"
            );
        }
        for marker in [
            "Segmentation fault (core dumped)",
            "thread 'main' panicked at src/main.rs:3:5:",
            "  process didn't exit successfully: `target/debug/deps/app-1a2b3c4d` (signal: 6, SIGABRT: process abort signal)",
            "fatal runtime error: stack overflow",
            "panic: runtime error: index out of range [recovered]",
            "Killed",
        ] {
            let log = format!("FAIL: {ID}\n{marker}\n");
            assert_eq!(
                plan_for(Some(1), None, &[ID], &log, true),
                RerunPlan::Full,
                "{marker}"
            );
        }
    }

    #[test]
    fn a_failure_that_names_no_test_is_never_rerun() {
        let build_error = "error: could not compile `app`\n";
        for targeted_cmd in [false, true] {
            assert_eq!(
                plan_for(Some(101), None, &[], build_error, targeted_cmd),
                RerunPlan::Keep
            );
            assert_eq!(
                plan_for(Some(1), None, &[], "", targeted_cmd),
                RerunPlan::Keep
            );
        }
        let evidence = FailureEvidence {
            exit_code: Some(1),
            manifest: None,
            ids: &[],
            log: "",
        };
        assert!(unexplained_failure(&evidence).is_some());
    }

    #[test]
    fn a_runner_that_counts_more_failures_than_are_named_is_not_rerun_targeted() {
        let cargo = "\
running 3 tests
test cart::total ... FAILED
test result: FAILED. 1 passed; 2 failed; 0 ignored; 0 measured; 0 filtered out
";
        assert_eq!(
            plan_for(Some(101), None, &["cart::total"], cargo, true),
            RerunPlan::Full
        );
        let pytest = "\
FAILED tests/test_a.py::test_b - AssertionError
========== 1 failed, 4 passed, 1 error in 0.12s ==========
";
        assert_eq!(
            plan_for(Some(1), None, &["tests/test_a.py::test_b"], pytest, true),
            RerunPlan::Full
        );
        let unittest = format!("FAIL: {ID}\nFAILED (failures=1, errors=1)\n");
        assert_eq!(
            plan_for(Some(1), None, &[ID], &unittest, true),
            RerunPlan::Full
        );
    }

    #[test]
    fn quiet_pytest_requires_every_failure_and_error_to_be_accounted_for() {
        let id = "tests/test_cart.py::test_total";
        let failed = format!("FAILED {id} - AssertionError\n");
        for (summary, expected) in [
            ("1 failed, 4 passed in 0.12s", targeted(&[id])),
            (
                "ERROR tests/test_db.py::test_save - RuntimeError: setup failed\n\
                 1 failed, 4 passed, 1 error in 0.12s",
                RerunPlan::Full,
            ),
            ("1 passed, 2 failed in 65.00s (0:01:05)", RerunPlan::Full),
        ] {
            let log = format!("{failed}{summary}\n");
            let ids = failing_test_ids(None, &log);
            assert_eq!(ids, [id]);
            let evidence = FailureEvidence {
                exit_code: Some(1),
                manifest: None,
                ids: &ids,
                log: &log,
            };
            assert_eq!(plan_flake_rerun(&evidence, true), expected, "{summary}");
        }
    }

    #[test]
    fn a_test_binary_that_fails_without_naming_a_test_is_not_rerun_targeted() {
        // A second target failed and printed no result of its own.
        let second_target = "\
running 1 test
test cart::total ... FAILED
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out
error: test failed, to rerun pass `--lib`
error: test failed, to rerun pass `--test api`
";
        assert_eq!(
            plan_for(Some(101), None, &["cart::total"], second_target, true),
            RerunPlan::Full
        );
        let no_fail_fast = "\
running 1 test
test cart::total ... FAILED
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out
error: 2 targets failed:
    `--lib`
    `--test api`
";
        assert_eq!(
            plan_for(Some(101), None, &["cart::total"], no_fail_fast, true),
            RerunPlan::Full
        );
        // A binary that started and exited before its summary.
        let cut_short = "\
running 1 test
test cart::total ... FAILED
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out
running 4 tests
test api::get ... ok
";
        assert_eq!(
            plan_for(Some(101), None, &["cart::total"], cut_short, true),
            RerunPlan::Full
        );
        // A Go package that failed outside its tests.
        let go = "\
--- FAIL: TestParse (0.00s)
FAIL\texample.com/parse\t0.01s
FAIL\texample.com/server\t0.02s
";
        assert_eq!(
            plan_for(Some(1), None, &["TestParse"], go, true),
            RerunPlan::Full
        );
    }

    #[test]
    fn targeted_reruns_must_cover_go_failures_alongside_cargo() {
        let cargo = "running 1 test\ntest cart::total ... FAILED\ntest result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out\n";
        let go = "--- FAIL: TestDecode (0.00s)\nFAIL\nFAIL\texample.org/codec\t0.01s\n";
        let passing = "--- PASS: TestDecode (0.00s)\nPASS\nok  \texample.org/codec\t0.01s\n";
        for (prefix, suffix, expected) in [
            (cargo, go, RerunPlan::Full),
            (cargo, passing, targeted(&["cart::total"])),
            ("", go, targeted(&["example.org/codec::TestDecode"])),
        ] {
            let log = format!("{prefix}{suffix}");
            let manifest = parse_auto(None, None, Some(&log));
            let ids = failing_test_ids(manifest.as_ref(), &log);
            let evidence = FailureEvidence {
                exit_code: Some(1),
                manifest: manifest.as_ref(),
                ids: &ids,
                log: &log,
            };
            assert_eq!(plan_flake_rerun(&evidence, true), expected, "{log}");
        }
        assert_eq!(
            plan_for(Some(1), None, &["other::TestDecode"], go, true),
            RerunPlan::Full
        );
    }

    #[test]
    fn a_manifest_that_does_not_account_for_the_failure_is_not_rerun_targeted() {
        // The log names a test, the manifest of the same run says none failed.
        let all_passed = manifest(&[("one", TestOutcome::Passed)]);
        let log = format!("FAIL: {ID}\n");
        assert_eq!(
            plan_for(Some(1), Some(&all_passed), &[ID], &log, true),
            RerunPlan::Full
        );
        let unknown = manifest(&[("one", TestOutcome::Failed), ("two", TestOutcome::Unknown)]);
        assert_eq!(
            plan_for(Some(1), Some(&unknown), &["one"], "", true),
            RerunPlan::Full
        );
    }

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(label: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "swarm-gate-flake-{label}-{}-{}",
                std::process::id(),
                next_lane_nonce()
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir.canonicalize().unwrap())
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn git_ok(repo: &Path, args: &[&str]) -> String {
        let out = crate::process::git_command(repo)
            .args(args)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_COMMON_DIR")
            .env_remove("GIT_INDEX_FILE")
            .output()
            .expect("spawn git");
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    struct GateRun {
        outcome: GateOutcome,
        reruns: usize,
        caught: usize,
        /// The targeted rerun command ran.
        targeted_ran: bool,
        first_failure: String,
    }

    /// Run the gate `script` on a one-commit tree with a targeted rerun
    /// command. `{state}` in either script is a directory outside the tree.
    fn run_gate(label: &str, script: &str, rerun_cmd: &str) -> GateRun {
        let scratch = Scratch::new(label);
        let tree = scratch.0.join("tree");
        let state = scratch.0.join("state");
        let run_dir = scratch.0.join("run");
        for dir in [&tree, &state, &run_dir] {
            fs::create_dir_all(dir).unwrap();
        }
        git_ok(&tree, &["init", "--quiet", "-b", "main"]);
        git_ok(&tree, &["config", "user.name", "Swarm Test"]);
        git_ok(&tree, &["config", "user.email", "test@localhost"]);
        git_ok(&tree, &["config", "commit.gpgsign", "false"]);
        fs::write(tree.join("base.txt"), "base\n").unwrap();
        git_ok(&tree, &["add", "--all"]);
        git_ok(&tree, &["commit", "--quiet", "-m", "initial"]);
        git_ok(&tree, &["checkout", "--quiet", "--detach"]);
        let commit = git_ok(&tree, &["rev-parse", "HEAD"]);

        let state_text = state.display().to_string();
        let script = script.replace("{state}", &state_text);
        let rerun_cmd = format!(
            "touch '{state_text}/targeted-ran'\n{}",
            rerun_cmd.replace("{state}", &state_text)
        );
        let assist = AssistRuntime::new(
            &run_dir,
            &AssistOptions {
                flake_retries: 1,
                flake_rerun_cmd: Some(&rerun_cmd),
                ..AssistOptions::default()
            },
        );
        let gate = Gate {
            script: &script,
            timeout: Some(Duration::from_secs(60)),
            fast_timeout: None,
            env: SlotEnv {
                index: 1,
                port_base: 20_000,
                port_stride: 10,
            },
            affected: false,
            tip: None,
            cache: None,
            reuse_landed_baseline: false,
            preserve_tmpdir: false,
            tier: GateTier::Full,
            delegated: None,
            toolchain_fingerprint: "",
            cache_env: None,
            broker: None,
            event_log: None,
            assist: Some(&assist),
            accept_tasks: AcceptSel::None,
            sidecars: &[],
            sidecars_root: None,
            force_full: false,
        };
        let log = run_dir.join("test.log");
        let outcome = test(&tree, &commit, gate, &log, &RunContext::isolated(true)).unwrap();
        GateRun {
            outcome,
            reruns: assist.counters.flake_reruns.load(Ordering::Relaxed),
            caught: assist.counters.flakes_caught.load(Ordering::Relaxed),
            targeted_ran: state.join("targeted-ran").exists(),
            first_failure: fs::read_to_string(run_dir.join("test.flake-1.log")).unwrap_or_default(),
        }
    }

    #[test]
    fn a_passing_targeted_rerun_does_not_clear_an_unexplained_failure() {
        // The named test would pass a targeted rerun; the build error would not.
        for (label, unexplained) in [
            ("build-error", "echo 'error: could not compile `app`'"),
            ("crash", "echo 'Segmentation fault (core dumped)'"),
            ("shell-status", "exit 139"),
        ] {
            let run = run_gate(
                label,
                &format!("echo 'FAIL: {ID}'\n{unexplained}\nexit 1"),
                "true",
            );
            assert!(!run.outcome.passed, "{label}: the gate must stay red");
            assert!(run.outcome.flaky.is_empty(), "{label}");
            assert_eq!(run.caught, 0, "{label}");
            assert_eq!(run.reruns, 1, "{label}: the complete command is rerun");
            assert!(
                !run.targeted_ran,
                "{label}: the targeted command must not run"
            );
            assert!(
                run.first_failure
                    .contains("do not account for the whole failure"),
                "{label}: {}",
                run.first_failure
            );
        }
    }

    #[test]
    fn a_fully_explained_failure_is_cleared_by_a_passing_targeted_rerun() {
        let run = run_gate(
            "explained",
            &format!("echo 'FAIL: {ID}'\nexit 1"),
            "grep -q 'test_total' \"$SWARM_RERUN_TESTS\"",
        );
        assert!(run.outcome.passed);
        assert_eq!(run.outcome.flaky, vec![ID.to_owned()]);
        assert_eq!((run.reruns, run.caught), (1, 1));
        assert!(run.targeted_ran);
    }

    #[test]
    fn an_unexplained_failure_is_cleared_only_by_the_complete_command() {
        // The crash is the flake: the complete rerun passes, and the targeted
        // command, which would fail, is never asked.
        let run = run_gate(
            "flaky-crash",
            &format!(
                "if [ ! -f '{{state}}/seen' ]; then touch '{{state}}/seen'\n\
                 echo 'FAIL: {ID}'\necho 'Segmentation fault'\nexit 1\nfi\necho ok"
            ),
            "exit 1",
        );
        assert!(run.outcome.passed);
        assert_eq!(run.outcome.flaky, vec![ID.to_owned()]);
        assert_eq!((run.reruns, run.caught), (1, 1));
        assert!(!run.targeted_ran);
    }

    #[test]
    fn a_signal_kill_next_to_a_failed_test_is_not_rerun() {
        let run = run_gate("signal", &format!("echo 'FAIL: {ID}'\nkill -9 $$"), "true");
        assert!(!run.outcome.passed);
        assert_eq!(run.outcome.exit_code, None);
        assert_eq!((run.reruns, run.caught), (0, 0));
        assert!(!run.targeted_ran);
    }

    #[test]
    fn gate_requires_a_detached_coordinator_head_at_the_expected_commit() {
        let scratch = Scratch::new("gate-head");
        let repo = scratch.0.join("source");
        fs::create_dir(&repo).unwrap();
        git_ok(&repo, &["init", "--quiet"]);
        git_ok(&repo, &["commit", "--quiet", "--allow-empty", "-m", "base"]);
        let base = git_ok(&repo, &["rev-parse", "HEAD"]);
        git_ok(&repo, &["commit", "--quiet", "--allow-empty", "-m", "next"]);
        let tip = git_ok(&repo, &["rev-parse", "HEAD"]);
        let tree = scratch.0.join("integration");
        worker_git::create_detached_checkout(&repo, &tree, &tip).unwrap();
        assert!(detached_at(&tree, &tip).unwrap());
        assert!(!detached_at(&tree, &base).unwrap());
        git_ok(&tree, &["checkout", "--quiet", "-b", "same-tip"]);
        assert!(!detached_at(&tree, &tip).unwrap());
        worker_git::remove_checkout(&tree).unwrap();
    }

    /// Gate `script` on the second of two commits, against the first as its
    /// tip (`landed_as`) or as a baseline (`None`), with one shared cache.
    fn cached_gate(
        scratch: &Scratch,
        cache: &GateCache,
        script: &str,
        landed_as: Option<GateTier>,
    ) -> GateOutcome {
        cached_gate_with_inputs(scratch, cache, script, landed_as, None, None)
    }

    fn cached_gate_with_inputs(
        scratch: &Scratch,
        cache: &GateCache,
        script: &str,
        landed_as: Option<GateTier>,
        cache_env: Option<&BTreeMap<String, String>>,
        assist: Option<&AssistRuntime>,
    ) -> GateOutcome {
        let tree = scratch.0.join("tree");
        let run_dir = scratch.0.join("run");
        if !tree.exists() {
            fs::create_dir_all(&tree).unwrap();
            fs::create_dir_all(&run_dir).unwrap();
            git_ok(&tree, &["init", "--quiet", "-b", "main"]);
            git_ok(&tree, &["config", "user.name", "Swarm Test"]);
            git_ok(&tree, &["config", "user.email", "test@localhost"]);
            git_ok(&tree, &["config", "commit.gpgsign", "false"]);
            for name in ["base.txt", "landed.txt"] {
                fs::write(tree.join(name), "text\n").unwrap();
                git_ok(&tree, &["add", "--all"]);
                git_ok(&tree, &["commit", "--quiet", "-m", name]);
            }
            git_ok(&tree, &["checkout", "--quiet", "--detach"]);
        }
        let commit = git_ok(&tree, &["rev-parse", "HEAD"]);
        let tip = git_ok(&tree, &["rev-parse", "HEAD~1"]);
        let gate = Gate {
            script,
            timeout: Some(Duration::from_secs(60)),
            fast_timeout: None,
            env: SlotEnv {
                index: 1,
                port_base: 20_000,
                port_stride: 10,
            },
            affected: false,
            tip: landed_as.map(|_| tip.as_str()),
            cache: Some(cache),
            reuse_landed_baseline: true,
            preserve_tmpdir: false,
            tier: landed_as.unwrap_or(GateTier::Baseline),
            delegated: None,
            toolchain_fingerprint: "",
            cache_env,
            broker: None,
            event_log: None,
            assist,
            accept_tasks: AcceptSel::Many(&[0, 1]),
            sidecars: &[],
            sidecars_root: None,
            force_full: false,
        };
        let log = run_dir.join("test.log");
        test(&tree, &commit, gate, &log, &RunContext::isolated(true)).unwrap()
    }

    #[test]
    fn p1_cache_train_hit_rechecks_each_rider_and_env_change_misses() {
        let scratch = Scratch::new("cache-riders");
        let cache = GateCache::open(scratch.0.join("cache")).unwrap();
        let assist = AssistRuntime::new(&scratch.0, &AssistOptions::default());
        let run = |mode: &str| {
            let env = BTreeMap::from([("MODE".to_owned(), mode.to_owned())]);
            cached_gate_with_inputs(
                &scratch,
                &cache,
                r#"test "$MODE" = good"#,
                Some(GateTier::Train),
                Some(&env),
                Some(&assist),
            )
        };
        let first = run("good");
        assert!(first.passed && !first.cache_hit);
        assist.set_accept(0, "true");
        assist.set_accept(1, "exit 7");
        let hit = run("good");
        assert!(hit.cache_hit && !hit.passed);
        assert_eq!(hit.accept_failed, [1]);
        assert_eq!(assist.counters.accept_runs.load(Ordering::Relaxed), 2);
        let changed = run("bad");
        assert!(!changed.cache_hit && !changed.passed);
        assert!(changed.accept_failed.is_empty());
    }

    #[test]
    fn a_baseline_reuses_the_verdict_the_same_tree_landed_with() {
        for landed_as in [GateTier::Train, GateTier::Full] {
            let scratch = Scratch::new("carried-baseline");
            let cache = GateCache::open(scratch.0.join("cache")).unwrap();
            let runs = scratch.0.join("runs");
            let script = format!("echo run >> '{}'", runs.display());

            let landed = cached_gate(&scratch, &cache, &script, Some(landed_as));
            assert!(landed.passed && !landed.cache_hit);
            let baseline = cached_gate(&scratch, &cache, &script, None);
            assert!(baseline.passed && baseline.cache_hit, "{landed_as:?}");
            assert_eq!(baseline.tier, GateTier::Baseline);
            assert_eq!(fs::read_to_string(&runs).unwrap(), "run\n");
        }
    }

    #[test]
    fn a_baseline_does_not_reuse_a_fast_or_a_failed_verdict() {
        let scratch = Scratch::new("uncarried-baseline");
        let cache = GateCache::open(scratch.0.join("cache")).unwrap();
        let runs = scratch.0.join("runs");

        let quick = format!("echo quick >> '{}'", runs.display());
        assert!(cached_gate(&scratch, &cache, &quick, Some(GateTier::Fast)).passed);
        let baseline = cached_gate(&scratch, &cache, &quick, None);
        assert!(baseline.passed && !baseline.cache_hit);

        // A red train says nothing lasting about the tree: the baseline runs.
        let red = format!("echo red >> '{}'\nexit 1", runs.display());
        assert!(!cached_gate(&scratch, &cache, &red, Some(GateTier::Train)).passed);
        let baseline = cached_gate(&scratch, &cache, &red, None);
        assert!(!baseline.passed && !baseline.cache_hit);
        assert_eq!(
            fs::read_to_string(&runs).unwrap(),
            "quick\nquick\nred\nred\n"
        );
    }
}
