//! Pillar 3: WAL-style continuous group-commit gate trains.
//!
//! Replaces static wait-for-all batching with an adaptive coalescing train state
//! machine (`Idle -> Coalescing -> Assembling -> Gating -> Committing | Isolating`)
//! and deterministic failure isolation combining:
//!
//! 1. Split by failing task acceptance first, then by paths from diagnostics
//!    and test manifests. Try the remaining submissions together.
//! 2. Explicit **parent-cone Tree-OID `GateCache` short-circuiting**, so
//!    re-checking a disjoint suspect against the updated tip hits a 0s cached
//!    `FAIL` even when the suspect's narrow cone differs from the parent train's
//!    broader cone.
//! 3. Binary-split fallback with remainder coalescing and the same Tree-OID
//!    short-circuit.

use std::collections::{BTreeSet, VecDeque};
use std::io;
use std::path::Path;
use std::time::{Duration, Instant};

use crate::intent::{extract_blamed_paths, path_matches_blame};

/// Default upper bound on riders per gate train.
pub const DEFAULT_MAX_TRAIN_SIZE: usize = 8;
/// Default minimum AIMD train size cap (when `configured_max >= 2`).
pub const MIN_AIMD_TRAIN_SIZE: usize = 2;
/// Gate latency threshold below which adaptive coalescing departs immediately (`0ms`).
pub const FAST_GATE_THRESHOLD_S: f64 = 2.0;

/// Configuration for [`AdaptiveCoalescer`] and [`GateTrain`].
#[derive(Debug, Clone, PartialEq)]
pub struct TrainConfig {
    /// Configured maximum riders per train (default `8`).
    pub configured_max: usize,
    /// EWMA smoothing factor in `(0.0, 1.0]` for observed gate durations (default `0.3`).
    pub ewma_alpha: f64,
    /// Gate duration threshold (seconds) below which `W_coalesce == 0ms` (default `2.0`).
    pub fast_threshold_s: f64,
    /// Fraction of EWMA gate latency used as coalescing wait (default `0.05`).
    pub coalesce_fraction: f64,
    /// Lower bound of non-zero coalescing wait (default `250ms`).
    pub min_coalesce: Duration,
    /// Upper bound of coalescing wait (default `3000ms`).
    pub max_coalesce: Duration,
    /// Optional baseline gate duration (seconds) to seed the EWMA.
    pub initial_gate_s: Option<f64>,
}

impl Default for TrainConfig {
    fn default() -> Self {
        Self {
            configured_max: DEFAULT_MAX_TRAIN_SIZE,
            ewma_alpha: 0.3,
            fast_threshold_s: FAST_GATE_THRESHOLD_S,
            coalesce_fraction: 0.05,
            min_coalesce: Duration::from_millis(250),
            max_coalesce: Duration::from_secs(3),
            initial_gate_s: None,
        }
    }
}

/// Lifecycle state of a [`GateTrain`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrainState {
    Idle,
    Coalescing,
    Assembling,
    Gating,
    Committing,
    Isolating,
}

/// One submission boarding a gate train (either a completed worker or a parked
/// `.swarm/land` request).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrainRider {
    /// Stable task or worker identifier (e.g. `"agent-3"`).
    pub id: String,
    /// Submission commit SHA.
    pub commit: String,
    /// Repository-relative paths touched by this submission.
    pub files: Vec<String>,
    /// True when this rider originated from `.swarm/land`.
    pub is_land_request: bool,
    /// Monotonic arrival timestamp.
    pub arrived_at: Instant,
}

impl TrainRider {
    /// Create a rider arriving at `Instant::now()`.
    pub fn new(id: impl Into<String>, commit: impl Into<String>, files: Vec<String>) -> Self {
        Self {
            id: id.into(),
            commit: commit.into(),
            files,
            is_land_request: false,
            arrived_at: Instant::now(),
        }
    }

    /// Create a `.swarm/land` rider arriving at `Instant::now()`.
    pub fn land_request(
        id: impl Into<String>,
        commit: impl Into<String>,
        files: Vec<String>,
    ) -> Self {
        Self {
            id: id.into(),
            commit: commit.into(),
            files,
            is_land_request: true,
            arrived_at: Instant::now(),
        }
    }
}

/// A train batch ready for assembly and gating.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrainDeparture {
    pub train_id: u64,
    pub riders: Vec<TrainRider>,
}

/// Adaptive coalescing window + AIMD train-size controller.
///
/// - Tracks an EWMA of observed gate duration (`ewma_gate_s`).
/// - Computes `W_coalesce = if ewma < 2.0 { 0ms } else { clamp(0.05 * ewma, 250ms, 3000ms) }`.
/// - Departs early whenever `staging_len >= max_train_size` or `active_workers == 0`.
/// - Applies AIMD to `max_train_size`: `+1` on a clean pass (up to `configured_max`),
///   `max(2, cap / 2)` on a failure requiring isolation.
#[derive(Debug, Clone, PartialEq)]
pub struct AdaptiveCoalescer {
    configured_max: usize,
    min_train_size: usize,
    max_train_size: usize,
    ewma_gate_s: Option<f64>,
    ewma_alpha: f64,
    fast_threshold_s: f64,
    coalesce_fraction: f64,
    min_coalesce: Duration,
    max_coalesce: Duration,
}

impl AdaptiveCoalescer {
    pub fn new(config: TrainConfig) -> Self {
        let configured_max = config.configured_max.max(1);
        let min_train_size = MIN_AIMD_TRAIN_SIZE.min(configured_max);
        let ewma_alpha = if config.ewma_alpha.is_finite() {
            config.ewma_alpha.clamp(0.01, 1.0)
        } else {
            0.3
        };
        let initial = config.initial_gate_s.filter(|v| v.is_finite() && *v >= 0.0);
        let min_coalesce = config.min_coalesce.min(config.max_coalesce);
        let max_coalesce = config.max_coalesce.max(config.min_coalesce);
        Self {
            configured_max,
            min_train_size,
            max_train_size: configured_max,
            ewma_gate_s: initial,
            ewma_alpha,
            fast_threshold_s: config.fast_threshold_s.max(0.0),
            coalesce_fraction: config.coalesce_fraction.max(0.0),
            min_coalesce,
            max_coalesce,
        }
    }

    /// Current EWMA gate duration in seconds, if at least one sample (or baseline) exists.
    pub fn ewma_gate_s(&self) -> Option<f64> {
        self.ewma_gate_s
    }

    /// Current AIMD maximum riders per train.
    pub fn max_train_size(&self) -> usize {
        self.max_train_size
    }

    /// Configured ceiling for `max_train_size`.
    pub fn configured_max(&self) -> usize {
        self.configured_max
    }

    /// Observe a real gate duration and update the EWMA.
    pub fn record_gate_duration(&mut self, elapsed: Duration) {
        let sample = elapsed.as_secs_f64();
        if !sample.is_finite() || sample < 0.0 {
            return;
        }
        self.ewma_gate_s = Some(match self.ewma_gate_s {
            Some(prev) => self.ewma_alpha * sample + (1.0 - self.ewma_alpha) * prev,
            None => sample,
        });
    }

    /// AIMD additive increase after a train passes cleanly without isolation.
    pub fn record_clean_pass(&mut self) {
        self.max_train_size = self
            .max_train_size
            .saturating_add(1)
            .min(self.configured_max);
    }

    /// AIMD multiplicative decrease after a train fails and requires isolation.
    pub fn record_isolation(&mut self) {
        self.max_train_size = (self.max_train_size / 2).max(self.min_train_size);
    }

    /// Adaptive wait window `W_coalesce` before departing from `Idle`.
    ///
    /// - Fast gates (`ewma < 2.0s`, or unknown before first sample): `0ms`
    /// - Slow gates (`ewma >= 2.0s`): `clamp(0.05 * ewma, 250ms, 3000ms)`
    pub fn coalesce_window(&self) -> Duration {
        let Some(ewma) = self.ewma_gate_s else {
            return Duration::ZERO;
        };
        if ewma < self.fast_threshold_s {
            return Duration::ZERO;
        }
        let target_s = ewma * self.coalesce_fraction;
        let target = Duration::from_secs_f64(target_s.max(0.0));
        target.clamp(self.min_coalesce, self.max_coalesce)
    }

    /// True when the train should depart `Coalescing` and enter `Assembling`.
    pub fn should_depart(
        &self,
        staging_len: usize,
        active_workers: usize,
        waited: Duration,
    ) -> bool {
        if staging_len == 0 {
            return false;
        }
        if staging_len >= self.max_train_size || active_workers == 0 {
            return true;
        }
        waited >= self.coalesce_window()
    }
}

/// Continuous WAL-style group-commit gate train state machine.
#[derive(Debug)]
pub struct GateTrain {
    state: TrainState,
    coalescer: AdaptiveCoalescer,
    staging_queue: VecDeque<TrainRider>,
    active_riders: Vec<TrainRider>,
    coalescing_since: Option<Instant>,
    next_train_id: u64,
    current_train_id: Option<u64>,
    paused: bool,
}

impl GateTrain {
    pub fn new(config: TrainConfig) -> Self {
        Self {
            state: TrainState::Idle,
            coalescer: AdaptiveCoalescer::new(config),
            staging_queue: VecDeque::new(),
            active_riders: Vec::new(),
            coalescing_since: None,
            next_train_id: 1,
            current_train_id: None,
            paused: false,
        }
    }

    pub fn state(&self) -> TrainState {
        self.state
    }

    pub fn coalescer(&self) -> &AdaptiveCoalescer {
        &self.coalescer
    }

    pub fn staging_len(&self) -> usize {
        self.staging_queue.len()
    }

    pub fn is_staging_empty(&self) -> bool {
        self.staging_queue.is_empty()
    }

    pub fn max_train_size(&self) -> usize {
        self.coalescer.max_train_size()
    }

    pub fn current_train_id(&self) -> Option<u64> {
        self.current_train_id
    }

    pub fn active_riders(&self) -> &[TrainRider] {
        &self.active_riders
    }

    /// Pause or resume departures (used to pause fast trains while Pillar 4
    /// runs `FullBisect`). Riders continue accumulating safely in `staging_queue`.
    pub fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
    }

    /// Enqueue a rider into `staging_queue`. Transitions `Idle -> Coalescing`.
    pub fn enqueue(&mut self, rider: TrainRider, now: Instant) {
        self.staging_queue.push_back(rider);
        if self.state == TrainState::Idle {
            self.state = TrainState::Coalescing;
            self.coalescing_since = Some(now);
        }
    }

    /// Push deferred riders (e.g. symbol-mutators or retried commits) back to
    /// the front of `staging_queue`, preserving their relative order.
    pub fn requeue_front(&mut self, riders: Vec<TrainRider>, now: Instant) {
        if riders.is_empty() {
            return;
        }
        for rider in riders.into_iter().rev() {
            self.staging_queue.push_front(rider);
        }
        if self.state == TrainState::Idle {
            self.state = TrainState::Coalescing;
            self.coalescing_since = Some(now);
        }
    }

    /// True if the train is ready to depart right now.
    pub fn ready_to_depart(&self, active_workers: usize, now: Instant) -> bool {
        if self.paused || self.staging_queue.is_empty() {
            return false;
        }
        match self.state {
            TrainState::Coalescing => {
                let waited = self
                    .coalescing_since
                    .map_or(Duration::ZERO, |since| now.saturating_duration_since(since));
                self.coalescer
                    .should_depart(self.staging_queue.len(), active_workers, waited)
            }
            // Directly looped from a finished train while staging was non-empty.
            TrainState::Assembling if self.active_riders.is_empty() => true,
            _ => false,
        }
    }

    /// Remaining time before `Coalescing` expires, or `None` if not waiting on a timer.
    pub fn time_until_departure(&self, active_workers: usize, now: Instant) -> Option<Duration> {
        if self.paused || self.staging_queue.is_empty() {
            return None;
        }
        if self.ready_to_depart(active_workers, now) {
            return Some(Duration::ZERO);
        }
        if self.state == TrainState::Coalescing {
            let waited = self
                .coalescing_since
                .map_or(Duration::ZERO, |since| now.saturating_duration_since(since));
            return Some(self.coalescer.coalesce_window().saturating_sub(waited));
        }
        None
    }

    /// Depart if ready, draining up to `max_train_size` riders into `Assembling`.
    pub fn try_depart(&mut self, active_workers: usize, now: Instant) -> Option<TrainDeparture> {
        if !self.ready_to_depart(active_workers, now) {
            return None;
        }
        let take = self
            .coalescer
            .max_train_size()
            .min(self.staging_queue.len());
        let riders: Vec<TrainRider> = self.staging_queue.drain(..take).collect();
        let train_id = self.next_train_id;
        self.next_train_id += 1;
        self.current_train_id = Some(train_id);
        self.active_riders = riders.clone();
        self.coalescing_since = None;
        self.state = TrainState::Assembling;
        Some(TrainDeparture { train_id, riders })
    }

    /// Transition `Assembling -> Gating` after a cache miss.
    pub fn enter_gating(&mut self) -> Result<(), &'static str> {
        if self.state != TrainState::Assembling {
            return Err("enter_gating requires TrainState::Assembling");
        }
        self.state = TrainState::Gating;
        Ok(())
    }

    /// Transition `Assembling -> Committing` (cache PASS hit) or
    /// `Gating -> Committing` (gate PASS).
    pub fn enter_committing(&mut self) -> Result<(), &'static str> {
        if !matches!(self.state, TrainState::Assembling | TrainState::Gating) {
            return Err("enter_committing requires TrainState::Assembling or Gating");
        }
        self.state = TrainState::Committing;
        Ok(())
    }

    /// Transition `Gating -> Isolating` (or `Assembling -> Isolating` on cached FAIL).
    pub fn enter_isolating(&mut self) -> Result<(), &'static str> {
        if !matches!(self.state, TrainState::Assembling | TrainState::Gating) {
            return Err("enter_isolating requires TrainState::Assembling or Gating");
        }
        self.state = TrainState::Isolating;
        Ok(())
    }

    /// Complete the active train from `Committing` or `Isolating`.
    ///
    /// - Updates EWMA if `gate_elapsed` is `Some` (cache hits pass `None`).
    /// - Updates AIMD (`record_isolation` if `isolated`, else `record_clean_pass`).
    /// - If `staging_queue` is non-empty and not paused, loops directly to
    ///   `Assembling` (zero coalescing delay for Train `N+1`).
    /// - If `staging_queue` is non-empty while paused, enters `Coalescing`.
    /// - Otherwise returns to `Idle`.
    pub fn complete_train(
        &mut self,
        gate_elapsed: Option<Duration>,
        isolated: bool,
        now: Instant,
    ) -> Result<(), &'static str> {
        if !matches!(self.state, TrainState::Committing | TrainState::Isolating) {
            return Err("complete_train requires TrainState::Committing or Isolating");
        }
        if let Some(elapsed) = gate_elapsed {
            self.coalescer.record_gate_duration(elapsed);
        }
        if isolated {
            self.coalescer.record_isolation();
        } else {
            self.coalescer.record_clean_pass();
        }
        self.active_riders.clear();
        self.current_train_id = None;
        if self.staging_queue.is_empty() {
            self.state = TrainState::Idle;
            self.coalescing_since = None;
        } else if self.paused {
            self.state = TrainState::Coalescing;
            self.coalescing_since = Some(now);
        } else {
            // Immediate departure for Train N+1 with no artificial barrier.
            self.state = TrainState::Assembling;
            self.coalescing_since = None;
        }
        Ok(())
    }
}

impl GateTrain {
    /// Give up on the active train from any state, without recording a gate
    /// duration or an isolation. Used when the train could not be verified at
    /// all (the queue itself failed), so its riders were rejected.
    pub fn abort_train(&mut self, now: Instant) {
        self.active_riders.clear();
        self.current_train_id = None;
        if self.staging_queue.is_empty() {
            self.state = TrainState::Idle;
            self.coalescing_since = None;
        } else if self.paused {
            self.state = TrainState::Coalescing;
            self.coalescing_since = Some(now);
        } else {
            self.state = TrainState::Assembling;
            self.coalescing_since = None;
        }
    }
}

/// Canonical sorted cone fingerprint for a subset of riders (sorted unique file
/// paths joined by `'\n'`). Matches the fast-tier cone format without `base_sha`.
pub fn canonical_cone(riders: &[TrainRider], indices: &[usize]) -> String {
    let mut files = BTreeSet::new();
    for &idx in indices {
        if let Some(rider) = riders.get(idx) {
            for f in &rider.files {
                let norm = f.trim_start_matches("./").trim_start_matches('/');
                if !norm.is_empty() {
                    files.insert(norm);
                }
            }
        }
    }
    files.into_iter().collect::<Vec<_>>().join("\n")
}

/// Result of assembling a candidate subset of riders onto the current tip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssembledSubset {
    /// Head commit SHA of the assembled candidate.
    pub head: String,
    /// Git tree OID of `head` (content-addressed key for `GateCache`).
    pub tree_hash: String,
    /// Indices (into the original train slice) that applied cleanly.
    pub applied_indices: Vec<usize>,
    /// Indices that conflicted textually and could not be applied.
    pub conflict_indices: Vec<usize>,
}

/// Verdict returned by either a cache lookup or a real gate execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GateCheckResult {
    pub passed: bool,
    /// Diagnostic output used for blame extraction on failure.
    pub log: String,
    /// Optional explicit failing test-file paths (e.g. from test-manifest parsing).
    pub failing_test_files: Vec<String>,
}

impl GateCheckResult {
    pub fn pass() -> Self {
        Self {
            passed: true,
            log: String::new(),
            failing_test_files: Vec::new(),
        }
    }

    pub fn fail(log: impl Into<String>, failing_test_files: Vec<String>) -> Self {
        Self {
            passed: false,
            log: log.into(),
            failing_test_files,
        }
    }
}

/// Why a rider was rejected during train isolation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RejectionReason {
    /// Could not be cherry-picked / merged cleanly onto the current tip.
    Conflict,
    /// Failed the test gate (either directly or via a Tree-OID cache hit).
    GateFailed { log: String, from_cache: bool },
}

/// Record of a rider rejected during isolation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RejectedRider {
    pub index: usize,
    pub reason: RejectionReason,
}

/// Initial failure context passed into [`TrainIsolator::isolate`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InitialTrainFailure {
    /// Git tree OID of the full train that already failed.
    pub tree_hash: String,
    /// Cone fingerprint under which the full train's FAIL verdict was cached.
    pub parent_cone: String,
    /// Diagnostic log from the failed full-train gate run.
    pub log: String,
    /// Optional explicit failing test-file hints from the failed run.
    pub failing_test_files: Vec<String>,
}

/// Complete deterministic outcome of isolating a failed gate train.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IsolationOutcome {
    /// Final tip commit SHA after landing all clean riders.
    pub final_tip: String,
    /// Original rider indices that passed and landed on `final_tip`.
    pub landed: Vec<usize>,
    /// Riders rejected due to gate failure or merge conflict.
    pub rejected: Vec<RejectedRider>,
    /// Number of actual (non-cached) gate executions performed during isolation.
    pub gate_runs: usize,
    /// Number of cache hits used during isolation (including parent-cone hits).
    pub cache_hits: usize,
    /// Number of cache hits specifically satisfied by a parent/ancestor cone lookup.
    pub parent_cone_cache_hits: usize,
}

/// Deterministic failure-isolation planner and executor for a failed gate train.
#[derive(Debug, Default)]
pub struct TrainIsolator;

impl TrainIsolator {
    /// Partition `indices` into `(suspects, clean_complement)` using
    /// [`crate::intent::extract_blamed_paths`] on `log` plus optional
    /// `failing_test_files` hints (including sibling source stem matching such
    /// as `CombatTests.swift` -> `Combat*.swift`).
    ///
    /// Returns `None` when blame cannot split the set cleanly (either all or
    /// none of the riders match).
    pub fn partition_by_blame(
        riders: &[TrainRider],
        indices: &[usize],
        log: &str,
        failing_test_files: &[String],
    ) -> Option<(Vec<usize>, Vec<usize>)> {
        let mut blamed = extract_blamed_paths(log);
        for hint in failing_test_files {
            if !hint.is_empty() && !blamed.iter().any(|b| b == hint) {
                blamed.push(hint.clone());
            }
        }
        if blamed.is_empty() {
            return None;
        }

        // First try direct path matching against blamed paths and failing test files.
        let (mut suspects, mut clean): (Vec<usize>, Vec<usize>) =
            indices.iter().copied().partition(|&idx| {
                riders[idx].files.iter().any(|file| {
                    blamed
                        .iter()
                        .any(|blamed_path| path_matches_blame(file, blamed_path))
                })
            });

        // If direct matching implicated nobody, try sibling-module matching from
        // failing test file names (e.g. `CombatTests.swift` -> `Combat*.swift`).
        if suspects.is_empty() && !failing_test_files.is_empty() {
            let stems: Vec<(String, Option<String>)> = failing_test_files
                .iter()
                .filter_map(|path| test_subject_stem(path))
                .collect();
            if !stems.is_empty() {
                (suspects, clean) = indices.iter().copied().partition(|&idx| {
                    riders[idx]
                        .files
                        .iter()
                        .any(|file| file_matches_test_stem(file, &stems))
                });
            }
        }

        if suspects.is_empty() || clean.is_empty() {
            None
        } else {
            Some((suspects, clean))
        }
    }

    /// Isolate culprit rider(s) from a failed train starting at `base_tip`.
    ///
    /// Closures:
    /// - `assemble(tip, subset_indices) -> io::Result<AssembledSubset>`: builds a
    ///   candidate tree by applying `subset_indices` onto `tip`.
    /// - `cache_lookup(tree_hash, cone_fingerprint) -> Option<GateCheckResult>`:
    ///   probes the gate cache. `TrainIsolator` queries BOTH `(tree_hash, own_cone)`
    ///   AND `(tree_hash, parent_cone)` for failed ancestor trains (solving
    ///   Conflict #6 so disjoint suspects hit a 0s cached FAIL!).
    /// - `run_gate(assembled, own_cone) -> io::Result<GateCheckResult>`: executes
    ///   the real gate on a cache miss (caller should store verdicts in `GateCache`).
    pub fn isolate<A, C, G>(
        base_tip: &str,
        riders: &[TrainRider],
        initial: &InitialTrainFailure,
        assemble: A,
        mut cache_lookup: C,
        mut run_gate: G,
    ) -> io::Result<IsolationOutcome>
    where
        A: FnMut(&str, &[usize]) -> io::Result<AssembledSubset>,
        C: FnMut(&str, &str) -> Option<GateCheckResult>,
        G: FnMut(&AssembledSubset, &str) -> io::Result<GateCheckResult>,
    {
        Self::isolate_with_acceptance(
            base_tip,
            riders,
            initial,
            Vec::new(),
            assemble,
            Some(&mut cache_lookup),
            |subset, cone| run_gate(subset, cone).map(|result| (result, Vec::new(), false)),
        )
    }

    /// The queue knows which riders failed their own acceptance checks.
    /// Pass their indices separately from the log, which is untrusted.
    /// A hint only changes how we split a train, never a subset's verdict.
    pub(crate) fn isolate_with_acceptance<A, G>(
        base_tip: &str,
        riders: &[TrainRider],
        initial: &InitialTrainFailure,
        failed_acceptance: Vec<usize>,
        mut assemble: A,
        cache_lookup: Option<&mut LegacyLookup<'_>>,
        mut run_gate: G,
    ) -> io::Result<IsolationOutcome>
    where
        A: FnMut(&str, &[usize]) -> io::Result<AssembledSubset>,
        G: FnMut(&AssembledSubset, &str) -> io::Result<(GateCheckResult, Vec<usize>, bool)>,
    {
        let mut ctx = IsolationCtx {
            riders,
            tip: base_tip.to_owned(),
            landed: Vec::new(),
            rejected: Vec::new(),
            failed_cones: vec![(initial.tree_hash.clone(), initial.parent_cone.clone())],
            gate_runs: 0,
            cache_hits: 0,
            parent_cone_cache_hits: 0,
            assemble: &mut assemble,
            cache_lookup,
            run_gate: &mut run_gate,
        };

        let all_indices: Vec<usize> = (0..riders.len()).collect();
        if !all_indices.is_empty() {
            ctx.isolate_known_failing(
                all_indices,
                Failure {
                    log: initial.log.clone(),
                    failing_test_files: initial.failing_test_files.clone(),
                    failed_acceptance,
                    from_cache: false,
                },
                Vec::new(),
            )?;
        }

        Ok(IsolationOutcome {
            final_tip: ctx.tip,
            landed: ctx.landed,
            rejected: ctx.rejected,
            gate_runs: ctx.gate_runs,
            cache_hits: ctx.cache_hits,
            parent_cone_cache_hits: ctx.parent_cone_cache_hits,
        })
    }
}

// Only the public, verdict-only API permits an early return before the
// callback. Queue gates resolve their exact key inside the verified callback.
type LegacyLookup<'a> = dyn FnMut(&str, &str) -> Option<GateCheckResult> + 'a;

struct IsolationCtx<'a, 'lookup, 'callback, A, G> {
    riders: &'a [TrainRider],
    tip: String,
    landed: Vec<usize>,
    rejected: Vec<RejectedRider>,
    /// Stack of `(tree_hash, cone_fingerprint)` pairs known to have failed.
    failed_cones: Vec<(String, String)>,
    gate_runs: usize,
    cache_hits: usize,
    parent_cone_cache_hits: usize,
    assemble: &'a mut A,
    cache_lookup: Option<&'lookup mut LegacyLookup<'callback>>,
    run_gate: &'a mut G,
}

struct Failure {
    log: String,
    failing_test_files: Vec<String>,
    failed_acceptance: Vec<usize>,
    from_cache: bool,
}

enum EvalResult {
    /// All applicable commits passed and landed (tip already advanced).
    Landed,
    /// Subset failed with the given diagnostic log and failing test hints.
    Failed {
        applied: Vec<usize>,
        failure: Failure,
    },
}

impl<A, G> IsolationCtx<'_, '_, '_, A, G>
where
    A: FnMut(&str, &[usize]) -> io::Result<AssembledSubset>,
    G: FnMut(&AssembledSubset, &str) -> io::Result<(GateCheckResult, Vec<usize>, bool)>,
{
    /// Probe cache using the subset's own cone first, then explicitly probe
    /// every failed parent/ancestor train cone (`(tree_hash, parent_train_cone)`).
    fn lookup_with_parent_cones(
        &mut self,
        tree_hash: &str,
        own_cone: &str,
    ) -> Option<(GateCheckResult, bool)> {
        let lookup = self.cache_lookup.as_mut()?;
        if let Some(hit) = lookup(tree_hash, own_cone) {
            return Some((hit, false));
        }

        // First prioritize exact failed-tree matches (the hot O(1) short-circuit
        // when `clean_complement + suspect` reproduces the parent train's tree),
        // then check any other distinct ancestor cones.
        let mut tried: Vec<String> = vec![own_cone.to_owned()];

        for (failed_tree, parent_cone) in self.failed_cones.iter().rev() {
            if failed_tree == tree_hash && !tried.iter().any(|c| c == parent_cone) {
                tried.push(parent_cone.clone());
                if let Some(hit) = lookup(tree_hash, parent_cone) {
                    return Some((hit, true));
                }
            }
        }
        for (_, parent_cone) in self.failed_cones.iter().rev() {
            if !tried.iter().any(|c| c == parent_cone) {
                tried.push(parent_cone.clone());
                if let Some(hit) = lookup(tree_hash, parent_cone) {
                    return Some((hit, true));
                }
            }
        }
        None
    }

    fn evaluate_subset(&mut self, subset: &[usize]) -> io::Result<EvalResult> {
        if subset.is_empty() {
            return Ok(EvalResult::Landed);
        }
        let assembled = (self.assemble)(&self.tip, subset)?;
        for &conflict_idx in &assembled.conflict_indices {
            self.rejected.push(RejectedRider {
                index: conflict_idx,
                reason: RejectionReason::Conflict,
            });
        }
        if assembled.applied_indices.is_empty() {
            return Ok(EvalResult::Landed);
        }

        let own_cone = canonical_cone(self.riders, &assembled.applied_indices);
        if let Some((hit, via_parent_cone)) =
            self.lookup_with_parent_cones(&assembled.tree_hash, &own_cone)
        {
            self.cache_hits += 1;
            if via_parent_cone {
                self.parent_cone_cache_hits += 1;
            }
            if hit.passed {
                self.tip = assembled.head;
                self.landed.extend(assembled.applied_indices);
                return Ok(EvalResult::Landed);
            }
            return Ok(EvalResult::Failed {
                applied: assembled.applied_indices,
                failure: Failure {
                    log: hit.log,
                    failing_test_files: hit.failing_test_files,
                    failed_acceptance: Vec::new(),
                    from_cache: true,
                },
            });
        }

        let (result, failed_acceptance, from_cache) = (self.run_gate)(&assembled, &own_cone)?;
        if from_cache {
            self.cache_hits += 1;
        } else {
            self.gate_runs += 1;
        }
        if result.passed {
            self.tip = assembled.head;
            self.landed.extend(assembled.applied_indices);
            Ok(EvalResult::Landed)
        } else {
            self.failed_cones.push((assembled.tree_hash, own_cone));
            Ok(EvalResult::Failed {
                applied: assembled.applied_indices,
                failure: Failure {
                    log: result.log,
                    failing_test_files: result.failing_test_files,
                    failed_acceptance,
                    from_cache,
                },
            })
        }
    }

    /// Test `subset` (whose verdict is unknown) and isolate if it fails.
    /// `deferred_rest` holds untested sibling commits that should be coalesced
    /// into a single run after a culprit is rejected.
    fn test_and_isolate(
        &mut self,
        subset: Vec<usize>,
        deferred_rest: Vec<usize>,
    ) -> io::Result<()> {
        match self.evaluate_subset(&subset)? {
            EvalResult::Landed => {
                if !deferred_rest.is_empty() {
                    self.test_and_isolate(deferred_rest, Vec::new())?;
                }
                Ok(())
            }
            EvalResult::Failed { applied, failure } => {
                self.isolate_known_failing(applied, failure, deferred_rest)
            }
        }
    }

    /// Isolate `failing` (already known to fail with `fail_log`) while carrying
    /// any untested `deferred_rest` forward so it can be coalesced after a
    /// culprit is eliminated.
    fn isolate_known_failing(
        &mut self,
        failing: Vec<usize>,
        failure: Failure,
        deferred_rest: Vec<usize>,
    ) -> io::Result<()> {
        if failing.is_empty() {
            if !deferred_rest.is_empty() {
                return self.test_and_isolate(deferred_rest, Vec::new());
            }
            return Ok(());
        }
        if failing.len() == 1 {
            self.rejected.push(RejectedRider {
                index: failing[0],
                reason: RejectionReason::GateFailed {
                    log: failure.log,
                    from_cache: failure.from_cache,
                },
            });
            if !deferred_rest.is_empty() {
                return self.test_and_isolate(deferred_rest, Vec::new());
            }
            return Ok(());
        }

        // Keep the other riders together, even if a failed check printed
        // paths belonging to a peer. Re-evaluate the suspects on the new tip.
        let (suspects, others): (Vec<_>, Vec<_>) = failing
            .iter()
            .copied()
            .partition(|idx| failure.failed_acceptance.contains(idx));
        let (front, back) = if !suspects.is_empty() && !others.is_empty() {
            (others, suspects)
        } else if let Some((suspects, others)) = TrainIsolator::partition_by_blame(
            self.riders,
            &failing,
            &failure.log,
            &failure.failing_test_files,
        ) {
            (others, suspects)
        } else {
            let mid = failing.len() / 2;
            (failing[..mid].to_vec(), failing[mid..].to_vec())
        };

        match self.evaluate_subset(&front)? {
            EvalResult::Landed => self.test_and_isolate(back, deferred_rest),
            EvalResult::Failed { applied, failure } => {
                // Carry untested siblings forward to try together after
                // isolating the failing subset.
                let mut next_rest = back;
                next_rest.extend(deferred_rest);
                self.isolate_known_failing(applied, failure, next_rest)
            }
        }
    }
}

/// Extract `(subject_stem_lowercase, optional_extension_lowercase)` from a
/// test file path like `Tests/CombatTests.swift`, `test_combat.py`, or
/// `combat_test.rs`.
fn test_subject_stem(path: &str) -> Option<(String, Option<String>)> {
    let p = Path::new(path);
    let ext = p
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    let stem = p.file_stem()?.to_str()?;
    let lower = stem.to_ascii_lowercase();
    let subject = lower
        .strip_suffix("tests")
        .or_else(|| lower.strip_suffix("test"))
        .or_else(|| lower.strip_suffix("_tests"))
        .or_else(|| lower.strip_suffix("_test"))
        .or_else(|| lower.strip_suffix(".test"))
        .or_else(|| lower.strip_suffix(".spec"))
        .or_else(|| lower.strip_prefix("test_"))
        .map(|s| s.trim_matches(['_', '.', '-']))?;
    if subject.len() < 3 {
        return None;
    }
    Some((subject.to_owned(), ext))
}

fn file_matches_test_stem(file: &str, stems: &[(String, Option<String>)]) -> bool {
    let p = Path::new(file);
    let file_ext = p
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    let Some(file_stem) = p
        .file_stem()
        .and_then(|s| s.to_str())
        .map(str::to_ascii_lowercase)
    else {
        return false;
    };
    stems.iter().any(|(subject, ext)| {
        let ext_ok = ext.is_none() || file_ext.is_none() || *ext == file_ext;
        ext_ok && file_stem.starts_with(subject.as_str())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::{BTreeMap, HashMap};

    fn rider(id: &str, files: &[&str]) -> TrainRider {
        TrainRider::new(
            id,
            format!("commit-{id}"),
            files.iter().map(|s| (*s).to_owned()).collect(),
        )
    }

    #[test]
    fn adaptive_coalescing_fast_0_1s_vs_slow_5m() {
        // 0.1s gate -> 0ms wait (batch of 1 departs immediately).
        let mut fast = AdaptiveCoalescer::new(TrainConfig {
            initial_gate_s: Some(0.1),
            ..TrainConfig::default()
        });
        assert_eq!(fast.coalesce_window(), Duration::ZERO);
        assert!(fast.should_depart(1, 8, Duration::ZERO));
        fast.record_gate_duration(Duration::from_millis(120));
        assert_eq!(fast.coalesce_window(), Duration::ZERO);

        // 5m (300s) gate -> 0.05 * 300 = 15s clamped to 3000ms.
        let slow = AdaptiveCoalescer::new(TrainConfig {
            initial_gate_s: Some(300.0),
            ..TrainConfig::default()
        });
        assert_eq!(slow.coalesce_window(), Duration::from_secs(3));
        assert!(!slow.should_depart(1, 8, Duration::from_millis(500)));
        assert!(slow.should_depart(1, 8, Duration::from_secs(3)));
        // Early departure when staging hits max_train_size or active_workers == 0.
        assert!(slow.should_depart(8, 8, Duration::ZERO));
        assert!(slow.should_depart(1, 0, Duration::ZERO));

        // Moderate 10s gate -> 0.05 * 10 = 500ms (inside [250ms, 3000ms]).
        let medium = AdaptiveCoalescer::new(TrainConfig {
            initial_gate_s: Some(10.0),
            ..TrainConfig::default()
        });
        assert_eq!(medium.coalesce_window(), Duration::from_millis(500));

        // 2.5s gate -> 0.05 * 2.5 = 125ms clamped up to 250ms.
        let border = AdaptiveCoalescer::new(TrainConfig {
            initial_gate_s: Some(2.5),
            ..TrainConfig::default()
        });
        assert_eq!(border.coalesce_window(), Duration::from_millis(250));
    }

    #[test]
    fn aimd_train_sizing_halves_on_isolation_and_grows_on_clean_pass() {
        let mut c = AdaptiveCoalescer::new(TrainConfig {
            configured_max: 8,
            ..TrainConfig::default()
        });
        assert_eq!(c.max_train_size(), 8);
        c.record_isolation();
        assert_eq!(c.max_train_size(), 4);
        c.record_isolation();
        assert_eq!(c.max_train_size(), 2);
        // Never drops below 2.
        c.record_isolation();
        assert_eq!(c.max_train_size(), 2);
        // Additive increase +1 per clean pass up to configured_max.
        for expected in 3..=8 {
            c.record_clean_pass();
            assert_eq!(c.max_train_size(), expected);
        }
        c.record_clean_pass();
        assert_eq!(c.max_train_size(), 8);
    }

    #[test]
    fn clean_pass_preserves_train_size_at_usize_max() {
        let mut c = AdaptiveCoalescer::new(TrainConfig {
            configured_max: usize::MAX,
            ..TrainConfig::default()
        });
        c.record_clean_pass();
        assert_eq!(c.max_train_size(), usize::MAX);
    }

    #[test]
    fn gate_train_state_machine_coalesces_and_loops_immediately_for_train_2() {
        let t0 = Instant::now();
        let mut train = GateTrain::new(TrainConfig {
            configured_max: 4,
            initial_gate_s: Some(300.0),
            ..TrainConfig::default()
        });
        assert_eq!(train.state(), TrainState::Idle);

        train.enqueue(rider("c1", &["a.swift"]), t0);
        assert_eq!(train.state(), TrainState::Coalescing);
        assert!(!train.ready_to_depart(4, t0 + Duration::from_secs(1)));
        assert!(train.ready_to_depart(4, t0 + Duration::from_secs(3)));

        let dep1 = train
            .try_depart(4, t0 + Duration::from_secs(3))
            .expect("train 1 should depart");
        assert_eq!(dep1.train_id, 1);
        assert_eq!(dep1.riders.len(), 1);
        assert_eq!(train.state(), TrainState::Assembling);

        train.enter_gating().unwrap();
        assert_eq!(train.state(), TrainState::Gating);

        // While train 1 is gating, 5 more riders arrive.
        for i in 2..=6 {
            train.enqueue(
                rider(&format!("c{i}"), &[&format!("f{i}.swift")]),
                t0 + Duration::from_secs(60),
            );
        }
        assert_eq!(train.staging_len(), 5);

        train.enter_committing().unwrap();
        train
            .complete_train(
                Some(Duration::from_secs(240)),
                false,
                t0 + Duration::from_secs(243),
            )
            .unwrap();
        // Train 2 loops straight into Assembling and departs immediately with 4 riders!
        assert_eq!(train.state(), TrainState::Assembling);
        let dep2 = train
            .try_depart(4, t0 + Duration::from_secs(243))
            .expect("train 2 should depart immediately with 0 wait");
        assert_eq!(dep2.train_id, 2);
        assert_eq!(dep2.riders.len(), 4);
        assert_eq!(train.staging_len(), 1);

        // Pausing prevents departure of remaining rider until unpaused.
        train.enter_committing().unwrap();
        train.set_paused(true);
        train
            .complete_train(None, false, t0 + Duration::from_secs(244))
            .unwrap();
        assert_eq!(train.state(), TrainState::Coalescing);
        assert!(train.try_depart(0, t0 + Duration::from_secs(300)).is_none());
        train.set_paused(false);
        let dep3 = train
            .try_depart(0, t0 + Duration::from_secs(300))
            .expect("train 3 departs after unpause");
        assert_eq!(dep3.riders.len(), 1);
        train.enter_committing().unwrap();
        train
            .complete_train(None, false, t0 + Duration::from_secs(301))
            .unwrap();
        assert_eq!(train.state(), TrainState::Idle);
    }

    /// Simulated order-independent (disjoint-file) tree-hash model for testing
    /// `TrainIsolator` with exact Tree-OID `GateCache` behavior.
    struct MockTreeEnv {
        riders: Vec<TrainRider>,
        bad_indices: BTreeSet<usize>,
        /// `(tree_hash, cone_fingerprint) -> GateCheckResult`
        cache: HashMap<(String, String), GateCheckResult>,
        /// Maps `tip_sha -> sorted set of applied rider indices`.
        tips: HashMap<String, BTreeSet<usize>>,
        next_head: usize,
        emit_blame: bool,
        failing_test_hint: Option<String>,
    }

    impl MockTreeEnv {
        fn new(riders: Vec<TrainRider>, bad_indices: &[usize], emit_blame: bool) -> Self {
            let mut tips = HashMap::new();
            tips.insert("base".to_owned(), BTreeSet::new());
            Self {
                riders,
                bad_indices: bad_indices.iter().copied().collect(),
                cache: HashMap::new(),
                tips,
                next_head: 1,
                emit_blame,
                failing_test_hint: None,
            }
        }

        fn tree_oid_for(&self, applied: &BTreeSet<usize>) -> String {
            // Commutative disjoint-file tree hash: depends ONLY on the set of
            // applied riders (not application order), matching real Git tree OIDs!
            let mut entries = BTreeMap::new();
            for &idx in applied {
                for f in &self.riders[idx].files {
                    entries.insert(f.as_str(), idx);
                }
            }
            let encoded: Vec<String> = entries
                .into_iter()
                .map(|(f, i)| format!("{f}={i}"))
                .collect();
            format!("tree:[{}]", encoded.join(","))
        }

        fn assemble(&mut self, tip: &str, subset: &[usize]) -> AssembledSubset {
            let mut set = self.tips.get(tip).cloned().unwrap_or_default();
            for &idx in subset {
                set.insert(idx);
            }
            let tree_hash = self.tree_oid_for(&set);
            let head = format!("head-{}", self.next_head);
            self.next_head += 1;
            self.tips.insert(head.clone(), set);
            AssembledSubset {
                head,
                tree_hash,
                applied_indices: subset.to_vec(),
                conflict_indices: Vec::new(),
            }
        }

        fn eval_gate(&mut self, head: &str, tree_hash: &str, cone: &str) -> GateCheckResult {
            let applied = self.tips.get(head).cloned().unwrap_or_default();
            let bad_present: Vec<usize> = applied
                .iter()
                .copied()
                .filter(|idx| self.bad_indices.contains(idx))
                .collect();
            let res = if bad_present.is_empty() {
                GateCheckResult::pass()
            } else {
                let log = if self.emit_blame {
                    let bad_file = &self.riders[bad_present[0]].files[0];
                    format!("{bad_file}:42:10: error: broken invariant\n")
                } else {
                    "FAIL: generic failure without file path\n".to_owned()
                };
                let hints = self.failing_test_hint.clone().into_iter().collect();
                GateCheckResult::fail(log, hints)
            };
            self.cache
                .insert((tree_hash.to_owned(), cone.to_owned()), res.clone());
            res
        }
    }

    #[test]
    fn p1_cache_verified_subsets_still_reject_failed_acceptance() {
        let riders = [rider("a", &["a.rs"]), rider("b", &["b.rs"])];
        let mut env = MockTreeEnv::new(riders.to_vec(), &[], false);
        let initial = InitialTrainFailure {
            tree_hash: env.assemble("base", &[0, 1]).tree_hash,
            parent_cone: canonical_cone(&riders, &[0, 1]),
            log: String::new(),
            failing_test_files: Vec::new(),
        };
        let result = TrainIsolator::isolate_with_acceptance(
            "base",
            &riders,
            &initial,
            vec![1],
            |tip, subset| Ok(env.assemble(tip, subset)),
            None,
            |candidate, _| {
                if candidate.applied_indices.contains(&1) {
                    Ok((GateCheckResult::fail("accept", vec![]), vec![1], true))
                } else {
                    Ok((GateCheckResult::pass(), vec![], true))
                }
            },
        )
        .unwrap();
        assert_eq!(result.landed, [0]);
        assert_eq!(result.rejected[0].index, 1);
        assert_eq!((result.cache_hits, result.gate_runs), (2, 0));
        assert_eq!(result.parent_cone_cache_hits, 0);
    }

    #[test]
    fn acceptance_hints_do_not_reject_a_task_that_passes_without_a_broken_peer() {
        let riders = [
            rider("a", &["a.rs"]),
            rider("b", &["b.rs"]),
            rider("c", &["c.rs"]),
        ];
        // The first acceptance check broke because B broke the build.
        // After excluding B, A must be retested on top of the surviving C.
        let mut env = MockTreeEnv::new(riders.to_vec(), &[1], false);
        let initial = InitialTrainFailure {
            tree_hash: env.assemble("base", &[0, 1, 2]).tree_hash,
            parent_cone: canonical_cone(&riders, &[0, 1, 2]),
            log: "c.rs:1:1: error: misleading path".into(),
            failing_test_files: vec!["c.rs".into()],
        };
        let mut attempts = Vec::new();
        let outcome = TrainIsolator::isolate_with_acceptance(
            "base",
            &riders,
            &initial,
            vec![0],
            |tip, subset| Ok(env.assemble(tip, subset)),
            None,
            |candidate, _| {
                attempts.push(candidate.applied_indices.clone());
                if candidate.applied_indices.contains(&1) {
                    Ok((GateCheckResult::fail("B failed", vec![]), vec![1], false))
                } else {
                    Ok((GateCheckResult::pass(), vec![], false))
                }
            },
        )
        .unwrap();
        assert_eq!(attempts, [vec![1, 2], vec![2], vec![1], vec![0]]);
        assert_eq!(outcome.landed, [2, 0]);
        assert_eq!(outcome.rejected.len(), 1);
        assert_eq!(outcome.rejected[0].index, 1);
        assert_eq!(env.tips[&outcome.final_tip], BTreeSet::from([0, 2]));
    }

    #[test]
    fn blame_plus_parent_cone_tree_oid_cache_isolates_1_bad_in_6_in_2_total_runs() {
        let riders: Vec<TrainRider> = (1..=6)
            .map(|i| rider(&format!("c{i}"), &[&format!("Sources/Mod{i}.swift")]))
            .collect();
        // C4 (index 3) is bad!
        let mut env = MockTreeEnv::new(riders.clone(), &[3], true);

        // Run #1: full train [0..6] fails and caches under (T_123456, cone_123456).
        let all: Vec<usize> = (0..6).collect();
        let parent_assembled = env.assemble("base", &all);
        let parent_cone = canonical_cone(&riders, &all);
        let parent_res = env.eval_gate(
            &parent_assembled.head,
            &parent_assembled.tree_hash,
            &parent_cone,
        );
        assert!(!parent_res.passed);

        let initial = InitialTrainFailure {
            tree_hash: parent_assembled.tree_hash,
            parent_cone,
            log: parent_res.log,
            failing_test_files: parent_res.failing_test_files,
        };

        let env = RefCell::new(env);
        let outcome = TrainIsolator::isolate(
            "base",
            &riders,
            &initial,
            |tip, subset| Ok(env.borrow_mut().assemble(tip, subset)),
            |tree, cone| {
                env.borrow()
                    .cache
                    .get(&(tree.to_owned(), cone.to_owned()))
                    .cloned()
            },
            |assembled, cone| {
                Ok(env
                    .borrow_mut()
                    .eval_gate(&assembled.head, &assembled.tree_hash, cone))
            },
        )
        .unwrap();

        assert_eq!(outcome.landed, vec![0, 1, 2, 4, 5]);
        assert_eq!(outcome.rejected.len(), 1);
        assert_eq!(outcome.rejected[0].index, 3);
        assert!(matches!(
            outcome.rejected[0].reason,
            RejectionReason::GateFailed {
                from_cache: true,
                ..
            }
        ));
        // Only 1 additional gate run inside isolator (clean_complement [C1,C2,C3,C5,C6]);
        // C4 hit 0s parent-cone Tree-OID cache! Total = 1 (initial) + 1 (isolator) = 2 runs!
        assert_eq!(outcome.gate_runs, 1);
        assert_eq!(outcome.cache_hits, 1);
        assert_eq!(outcome.parent_cone_cache_hits, 1);
    }

    #[test]
    fn blame_uses_sibling_test_file_hint_when_log_has_no_source_path() {
        let riders = vec![
            rider("c1", &["Sources/Economy.swift"]),
            rider("c2", &["Sources/CombatEngine.swift"]),
            rider("c3", &["Sources/Inventory.swift"]),
        ];
        let mut env = MockTreeEnv::new(riders.clone(), &[1], false);
        env.failing_test_hint = Some("Tests/CombatTests.swift".to_owned());

        let all = vec![0, 1, 2];
        let parent_assembled = env.assemble("base", &all);
        let parent_cone = canonical_cone(&riders, &all);
        let parent_res = env.eval_gate(
            &parent_assembled.head,
            &parent_assembled.tree_hash,
            &parent_cone,
        );
        let initial = InitialTrainFailure {
            tree_hash: parent_assembled.tree_hash,
            parent_cone,
            log: parent_res.log,
            failing_test_files: parent_res.failing_test_files,
        };

        let env = RefCell::new(env);
        let outcome = TrainIsolator::isolate(
            "base",
            &riders,
            &initial,
            |tip, subset| Ok(env.borrow_mut().assemble(tip, subset)),
            |tree, cone| {
                env.borrow()
                    .cache
                    .get(&(tree.to_owned(), cone.to_owned()))
                    .cloned()
            },
            |assembled, cone| {
                Ok(env
                    .borrow_mut()
                    .eval_gate(&assembled.head, &assembled.tree_hash, cone))
            },
        )
        .unwrap();

        assert_eq!(outcome.landed, vec![0, 2]);
        assert_eq!(outcome.rejected.len(), 1);
        assert_eq!(outcome.rejected[0].index, 1);
        assert_eq!(outcome.gate_runs, 1);
        assert_eq!(outcome.parent_cone_cache_hits, 1);
    }

    #[test]
    fn binary_split_fallback_with_zero_blame_uses_tree_oid_short_circuit() {
        let riders: Vec<TrainRider> = (1..=6)
            .map(|i| rider(&format!("c{i}"), &[&format!("src/mod_{i}.rs")]))
            .collect();

        // Check every single culprit position 0..6 with zero blame signal.
        for bad in 0..6 {
            let mut env = MockTreeEnv::new(riders.clone(), &[bad], false);
            let all: Vec<usize> = (0..6).collect();
            let parent_assembled = env.assemble("base", &all);
            let parent_cone = canonical_cone(&riders, &all);
            let parent_res = env.eval_gate(
                &parent_assembled.head,
                &parent_assembled.tree_hash,
                &parent_cone,
            );
            let initial = InitialTrainFailure {
                tree_hash: parent_assembled.tree_hash,
                parent_cone,
                log: parent_res.log,
                failing_test_files: Vec::new(),
            };

            let env = RefCell::new(env);
            let outcome = TrainIsolator::isolate(
                "base",
                &riders,
                &initial,
                |tip, subset| Ok(env.borrow_mut().assemble(tip, subset)),
                |tree, cone| {
                    env.borrow()
                        .cache
                        .get(&(tree.to_owned(), cone.to_owned()))
                        .cloned()
                },
                |assembled, cone| {
                    Ok(env
                        .borrow_mut()
                        .eval_gate(&assembled.head, &assembled.tree_hash, cone))
                },
            )
            .unwrap();

            let mut landed = outcome.landed.clone();
            landed.sort_unstable();
            let expected_landed: Vec<usize> = (0..6).filter(|&i| i != bad).collect();
            assert_eq!(landed, expected_landed, "bad={bad}");
            assert_eq!(outcome.rejected.len(), 1, "bad={bad}");
            assert_eq!(outcome.rejected[0].index, bad, "bad={bad}");
            // Isolator runs <= 4 (and for bad in {0, 3, 5}, only 3 isolator runs -> 4 total).
            assert!(
                outcome.gate_runs <= 4,
                "bad={bad} took {} isolator runs",
                outcome.gate_runs
            );
            if bad >= 3 {
                // Back half must hit parent-cone Tree-OID short-circuit!
                assert!(
                    outcome.parent_cone_cache_hits >= 1,
                    "expected parent-cone cache hit for bad={bad}"
                );
            }
        }
    }

    #[test]
    fn isolates_two_bad_commits_in_six_with_zero_blame() {
        let riders: Vec<TrainRider> = (1..=6)
            .map(|i| rider(&format!("c{i}"), &[&format!("src/m{i}.rs")]))
            .collect();
        let mut env = MockTreeEnv::new(riders.clone(), &[1, 4], false);
        let all: Vec<usize> = (0..6).collect();
        let parent_assembled = env.assemble("base", &all);
        let parent_cone = canonical_cone(&riders, &all);
        let parent_res = env.eval_gate(
            &parent_assembled.head,
            &parent_assembled.tree_hash,
            &parent_cone,
        );
        let initial = InitialTrainFailure {
            tree_hash: parent_assembled.tree_hash,
            parent_cone,
            log: parent_res.log,
            failing_test_files: Vec::new(),
        };

        let env = RefCell::new(env);
        let outcome = TrainIsolator::isolate(
            "base",
            &riders,
            &initial,
            |tip, subset| Ok(env.borrow_mut().assemble(tip, subset)),
            |tree, cone| {
                env.borrow()
                    .cache
                    .get(&(tree.to_owned(), cone.to_owned()))
                    .cloned()
            },
            |assembled, cone| {
                Ok(env
                    .borrow_mut()
                    .eval_gate(&assembled.head, &assembled.tree_hash, cone))
            },
        )
        .unwrap();

        let mut landed = outcome.landed.clone();
        landed.sort_unstable();
        let mut rejected: Vec<usize> = outcome.rejected.iter().map(|r| r.index).collect();
        rejected.sort_unstable();
        assert_eq!(landed, vec![0, 2, 3, 5]);
        assert_eq!(rejected, vec![1, 4]);
    }
}
