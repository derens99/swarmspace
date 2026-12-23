//! Pillar 4: Tiered gate with monotonic verified watermark (`fast-tip` ->
//! `verified-watermark`), debt-bounded single-slot scheduler, and full-gate
//! blame/bisect eviction with quarantine and tail replay.

use std::collections::VecDeque;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::gate_cache::{GateCache, GateCacheEntry, GateCacheKeyV2};
use crate::process::{git, git_command, sync_commit_to_objects, RunContext};
use crate::train::{
    AssembledSubset, GateCheckResult, InitialTrainFailure, RejectionReason, TrainIsolator,
    TrainRider,
};
use crate::union::{union, unmerged, UnionMode};

/// Header line for `watermark.tsv` persistence.
const WATERMARK_HEADER: &str = "watermark\t2";
const LEGACY_WATERMARK_HEADER: &str = "watermark\t1";
/// Default `K_max` when gate timings are not yet measured.
pub const DEFAULT_K_MAX: usize = 6;
/// Minimum unverified commits before full gate preempts idle wait while workers run.
pub const DEFAULT_K_MIN: usize = 3;
/// Minimum ceiling for `L_max` (10 minutes).
pub const MIN_L_MAX_SECS: u64 = 600;
/// Default quiet period before idle-flushing remaining unverified commits.
pub const DEFAULT_IDLE_FLUSH_SECS: u64 = 5;

/// One commit landed on `refs/swarm/fast-tip` that has not yet been covered by
/// `refs/swarm/verified-watermark`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnverifiedEntry {
    /// Landed commit SHA on `fast-tip`.
    pub commit: String,
    /// Original worker submission SHA.
    pub orig_submission: String,
    /// Stable task/worker identifier (e.g. `"agent-3"`).
    pub task_id: String,
    /// Repository-relative paths touched by this commit.
    pub files: Vec<String>,
    /// Fast train sequence number that landed this commit.
    pub train_id: u64,
    /// Unix epoch timestamp (seconds) when this commit landed on `fast-tip`.
    pub landed_at_unix: u64,
}

/// Append a single [`UnverifiedEntry`] to `watermark.tsv`, creating the file
/// with its version header if it does not yet exist.
pub fn append_unverified_entry(path: &Path, entry: &UnverifiedEntry) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let needs_header = match fs::metadata(path) {
        Ok(meta) => meta.len() == 0,
        Err(e) if e.kind() == io::ErrorKind::NotFound => true,
        Err(e) => return Err(e),
    };
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    if needs_header {
        writeln!(file, "{WATERMARK_HEADER}")?;
    }
    writeln!(file, "{}", encode_entry(entry))?;
    file.sync_all()
}

/// Atomically rewrite `watermark.tsv` with the full slice of remaining
/// unverified entries (used after watermark advances or eviction replay).
pub fn save_unverified_entries(path: &Path, entries: &[UnverifiedEntry]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let tmp = path.with_extension(format!(
        "tsv.tmp.{}.{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let mut content = String::new();
    content.push_str(WATERMARK_HEADER);
    content.push('\n');
    for entry in entries {
        content.push_str(&encode_entry(entry));
        content.push('\n');
    }
    let written = (|| -> io::Result<()> {
        let mut file = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        file.write_all(content.as_bytes())?;
        file.sync_all()
    })();
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
        return written;
    }
    if let Err(err) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}

/// Load persisted [`UnverifiedEntry`] records from `watermark.tsv`.
/// Returns an empty `Vec` if the file does not exist yet.
pub fn load_unverified_entries(path: &Path) -> io::Result<Vec<UnverifiedEntry>> {
    let text = match crate::worker_git::read_file_no_follow(path) {
        Ok(bytes) => String::from_utf8(bytes).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("invalid UTF-8 in {}", path.display()),
            )
        })?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut lines = text.lines();
    let Some(header) = lines.next() else {
        return Ok(Vec::new());
    };
    if header != WATERMARK_HEADER && header != LEGACY_WATERMARK_HEADER {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unexpected watermark.tsv header: {header:?}"),
        ));
    }
    let mut entries = Vec::new();
    for (idx, line) in lines.enumerate() {
        if line.is_empty() {
            continue;
        }
        let entry = decode_entry(line).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("malformed watermark.tsv row {}", idx + 2),
            )
        })?;
        entries.push(entry);
    }
    // Preserve all unverified debt when resuming a v1 run. Only rewrite
    // after every row has been validated, using the atomic save path.
    if header == LEGACY_WATERMARK_HEADER {
        save_unverified_entries(path, &entries)?;
    }
    Ok(entries)
}

fn encode_entry(entry: &UnverifiedEntry) -> String {
    let encoded_files = entry
        .files
        .iter()
        .map(|f| escape_field(f, true))
        .collect::<Vec<_>>()
        .join("|");
    format!(
        "{}\t{}\t{}\t{}\t{}\t{}",
        escape_field(&entry.commit, false),
        escape_field(&entry.orig_submission, false),
        escape_field(&entry.task_id, false),
        encoded_files,
        entry.train_id,
        entry.landed_at_unix,
    )
}

fn decode_entry(line: &str) -> Option<UnverifiedEntry> {
    let parts: Vec<&str> = line.split('\t').collect();
    if parts.len() != 6 {
        return None;
    }
    let commit = unescape_field(parts[0])?;
    let orig_submission = unescape_field(parts[1])?;
    let task_id = unescape_field(parts[2])?;
    let files = if parts[3].is_empty() {
        Vec::new()
    } else {
        let mut list = Vec::new();
        for item in parts[3].split('|') {
            list.push(unescape_field(item)?);
        }
        list
    };
    let train_id: u64 = parts[4].parse().ok()?;
    let landed_at_unix: u64 = parts[5].parse().ok()?;
    Some(UnverifiedEntry {
        commit,
        orig_submission,
        task_id,
        files,
        train_id,
        landed_at_unix,
    })
}

fn escape_field(value: &str, escape_pipe: bool) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '|' if escape_pipe => out.push_str("\\p"),
            _ => out.push(c),
        }
    }
    out
}

fn unescape_field(value: &str) -> Option<String> {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        out.push(match chars.next()? {
            '\\' => '\\',
            't' => '\t',
            'n' => '\n',
            'r' => '\r',
            'p' => '|',
            _ => return None,
        });
    }
    Some(out)
}

/// Lifecycle state of the full-tier verifier.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FullGateState {
    Idle,
    Verifying { target: String },
    Bisecting { target: String },
}

/// Tracks the monotonic `verified-watermark` and ahead-of-watermark `fast-tip`
/// queue (`verified-watermark ≼ fast-tip`), backed by `watermark.tsv`.
#[derive(Debug, Clone)]
pub struct WatermarkState {
    verified_watermark: String,
    fast_tip: String,
    unverified: VecDeque<UnverifiedEntry>,
    full_state: FullGateState,
    watermark_path: Option<PathBuf>,
}

impl WatermarkState {
    pub fn new(initial_commit: impl Into<String>, watermark_path: Option<PathBuf>) -> Self {
        let initial = initial_commit.into();
        Self {
            verified_watermark: initial.clone(),
            fast_tip: initial,
            unverified: VecDeque::new(),
            full_state: FullGateState::Idle,
            watermark_path,
        }
    }

    /// Restore a [`WatermarkState`] from `watermark.tsv` on resume.
    pub fn load_or_new(
        verified_watermark: impl Into<String>,
        watermark_path: PathBuf,
    ) -> io::Result<Self> {
        let verified = verified_watermark.into();
        let entries = load_unverified_entries(&watermark_path)?;
        let fast_tip = entries
            .last()
            .map(|e| e.commit.clone())
            .unwrap_or_else(|| verified.clone());
        Ok(Self {
            verified_watermark: verified,
            fast_tip,
            unverified: entries.into(),
            full_state: FullGateState::Idle,
            watermark_path: Some(watermark_path),
        })
    }

    pub fn verified_watermark(&self) -> &str {
        &self.verified_watermark
    }

    pub fn fast_tip(&self) -> &str {
        &self.fast_tip
    }

    pub fn full_state(&self) -> &FullGateState {
        &self.full_state
    }

    pub fn unverified_entries(&self) -> &VecDeque<UnverifiedEntry> {
        &self.unverified
    }

    pub fn unverified_count(&self) -> usize {
        self.unverified.len()
    }

    pub fn is_bisecting(&self) -> bool {
        matches!(self.full_state, FullGateState::Bisecting { .. })
    }

    /// True while fast trains should be paused to avoid concurrent tail churn
    /// during full-gate bisection.
    pub fn should_pause_fast_trains(&self) -> bool {
        self.is_bisecting()
    }

    /// Age of the oldest unverified commit at `now_unix`, or `Duration::ZERO`
    /// when `fast_tip == verified_watermark`.
    pub fn watermark_lag(&self, now_unix: u64) -> Duration {
        self.unverified.front().map_or(Duration::ZERO, |oldest| {
            Duration::from_secs(now_unix.saturating_sub(oldest.landed_at_unix))
        })
    }

    /// Record a commit that passed the fast gate and advanced `fast-tip`.
    pub fn record_fast_land(&mut self, entry: UnverifiedEntry) -> io::Result<()> {
        if let Some(path) = &self.watermark_path {
            append_unverified_entry(path, &entry)?;
        }
        self.fast_tip = entry.commit.clone();
        self.unverified.push_back(entry);
        Ok(())
    }

    /// Mark that `verify_full` has started on `target`.
    pub fn begin_full_verify(&mut self, target: impl Into<String>) {
        self.full_state = FullGateState::Verifying {
            target: target.into(),
        };
    }

    /// Mark that `verify_full` failed on `target` and entered `Bisecting`
    /// (which pauses new fast trains until eviction finishes).
    pub fn begin_full_bisect(&mut self, target: impl Into<String>) {
        self.full_state = FullGateState::Bisecting {
            target: target.into(),
        };
    }

    /// Return the slice of unverified entries up to and including `target`.
    pub fn unverified_up_to(&self, target: &str) -> Vec<UnverifiedEntry> {
        let Some(pos) = self.unverified.iter().position(|e| e.commit == target) else {
            return Vec::new();
        };
        self.unverified.iter().take(pos + 1).cloned().collect()
    }

    /// Return any unverified tail entries strictly after `target`.
    pub fn unverified_after(&self, target: &str) -> Vec<UnverifiedEntry> {
        let Some(pos) = self.unverified.iter().position(|e| e.commit == target) else {
            return Vec::new();
        };
        self.unverified.iter().skip(pos + 1).cloned().collect()
    }

    /// Advance the monotonic `verified-watermark` to `target` after a clean
    /// `verify_full` pass, draining all covered unverified entries.
    pub fn advance_watermark(&mut self, target: &str) -> io::Result<Vec<UnverifiedEntry>> {
        let mut drained = Vec::new();
        if let Some(pos) = self.unverified.iter().position(|e| e.commit == target) {
            for _ in 0..=pos {
                if let Some(item) = self.unverified.pop_front() {
                    drained.push(item);
                }
            }
        }
        self.verified_watermark = target.to_owned();
        if self.unverified.is_empty() {
            self.fast_tip = target.to_owned();
        }
        self.full_state = FullGateState::Idle;
        if let Some(path) = &self.watermark_path {
            let remaining: Vec<UnverifiedEntry> = self.unverified.iter().cloned().collect();
            save_unverified_entries(path, &remaining)?;
        }
        Ok(drained)
    }

    /// Promote a new fast tip that passed the full gate, including its pending ancestors.
    pub(crate) fn record_full_land(&mut self, target: &str) -> io::Result<()> {
        self.unverified.clear();
        self.advance_watermark(target)?;
        Ok(())
    }

    /// Replace state after [`FullEvictor`] advances `verified-watermark` past
    /// the clean subset and replays any remaining tail onto it.
    pub fn apply_eviction_outcome(&mut self, outcome: &EvictionOutcome) -> io::Result<()> {
        self.verified_watermark = outcome.new_watermark.clone();
        self.fast_tip = outcome.new_fast_tip.clone();
        self.unverified = outcome.replayed_tail.iter().cloned().collect();
        self.full_state = FullGateState::Idle;
        if let Some(path) = &self.watermark_path {
            save_unverified_entries(path, &outcome.replayed_tail)?;
        }
        Ok(())
    }
}

/// Dispatch decision returned by [`WatermarkScheduler::next_action`] when the
/// single exclusive build slot (`exclusive_gate = true`) becomes free.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NextGateAction {
    /// Priority 1: Finish bisecting a broken watermark (pauses new fast trains).
    FullBisect,
    /// Priority 2: Debt bound reached (`unverified >= K_max` or `lag >= L_max`)
    /// or draining (`staging_queue` empty and `unverified >= K_min` or no active workers).
    FullMandatory,
    /// Priority 3: Run a fast gate train for queued submissions.
    FastTrain,
    /// Priority 4: Idle flush of remaining unverified commits after quiet window.
    FullIdleFlush,
    /// Nothing to dispatch right now.
    Idle,
}

/// Snapshot of queue & watermark state fed into [`WatermarkScheduler`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SchedulerSnapshot {
    pub is_bisecting: bool,
    pub unverified_count: usize,
    pub watermark_lag: Duration,
    pub staging_len: usize,
    pub active_workers: usize,
    pub staging_idle_for: Duration,
}

/// Debt-bounded single-slot scheduler arbitrating fast vs full gates when
/// `exclusive_gate = true`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatermarkScheduler {
    /// Maximum unverified commits before mandatory full gate (`clamp(ceil(T_full / T_fast), 3, 8)`).
    pub k_max: usize,
    /// Minimum batch before full gate preempts idle wait while workers are active (default `3`).
    pub k_min: usize,
    /// Maximum unverified watermark age (`max(2 * T_full, 600s)`).
    pub l_max: Duration,
    /// Quiet period with an empty `staging_queue`, while workers are still
    /// running, before the remaining unverified commits are verified anyway.
    ///
    /// A full verification holds the gate until it ends, so a submission that
    /// arrives during it waits for the whole run. [`Self::from_timings`] and
    /// [`Self::holding_for_full_gate`] set this to one full-gate time: waiting
    /// that long for a running worker costs no more than starting at once and
    /// making its submission wait.
    pub idle_flush_delay: Duration,
}

impl Default for WatermarkScheduler {
    fn default() -> Self {
        Self {
            k_max: DEFAULT_K_MAX,
            k_min: DEFAULT_K_MIN,
            l_max: Duration::from_secs(MIN_L_MAX_SECS),
            idle_flush_delay: Duration::from_secs(DEFAULT_IDLE_FLUSH_SECS),
        }
    }
}

impl WatermarkScheduler {
    /// Auto-derive bounds from measured fast and full gate durations:
    /// - `K_max = clamp(ceil(T_full / T_fast), 3, 8)`
    /// - `K_min = 3`
    /// - `L_max = max(2 * T_full, 600s)`
    /// - idle flush after `clamp(T_full, 5s, L_max)` of quiet
    pub fn from_timings(t_fast: Duration, t_full: Duration) -> Self {
        let fast_s = t_fast.as_secs_f64();
        let full_s = t_full.as_secs_f64();
        let k_max = if fast_s.is_finite() && fast_s > 0.0 && full_s.is_finite() && full_s > 0.0 {
            let ratio = (full_s / fast_s).ceil();
            if ratio.is_finite() && ratio >= 0.0 {
                (ratio as usize).clamp(3, 8)
            } else {
                DEFAULT_K_MAX
            }
        } else {
            DEFAULT_K_MAX
        };
        let l_max_s = if full_s.is_finite() && full_s > 0.0 {
            (2.0 * full_s).max(MIN_L_MAX_SECS as f64)
        } else {
            MIN_L_MAX_SECS as f64
        };
        Self {
            k_max,
            k_min: DEFAULT_K_MIN.min(k_max),
            l_max: Duration::from_secs_f64(l_max_s),
            idle_flush_delay: Duration::from_secs(DEFAULT_IDLE_FLUSH_SECS),
        }
        .holding_for_full_gate(t_full)
    }

    /// Wait up to one full-gate time (`t_full`) for a running worker to submit
    /// before verifying on an idle queue: never less than
    /// [`DEFAULT_IDLE_FLUSH_SECS`], never more than `L_max`. The other bounds
    /// are unchanged, so a batch of `K_min` or an age of `L_max` still starts
    /// the verification at once.
    #[must_use]
    pub fn holding_for_full_gate(mut self, t_full: Duration) -> Self {
        let floor = Duration::from_secs(DEFAULT_IDLE_FLUSH_SECS);
        self.idle_flush_delay = t_full.clamp(floor, self.l_max.max(floor));
        self
    }

    /// Decide the next gate action according to strict priority:
    /// 1. `FullBisect` (pauses fast trains while bisecting a broken watermark)
    /// 2. `FullMandatory` (debt bound reached or draining)
    /// 3. `FastTrain` (if `staging_queue` is non-empty)
    /// 4. `FullIdleFlush` (idle flush of remaining `unverified > 0`)
    /// 5. `Idle`
    pub fn next_action(&self, snap: &SchedulerSnapshot) -> NextGateAction {
        if snap.is_bisecting {
            return NextGateAction::FullBisect;
        }
        if snap.unverified_count > 0 {
            let hit_count_bound = snap.unverified_count >= self.k_max;
            let hit_lag_bound = snap.watermark_lag >= self.l_max;
            let draining_or_batch_ready = snap.staging_len == 0
                && (snap.unverified_count >= self.k_min || snap.active_workers == 0);
            if hit_count_bound || hit_lag_bound || draining_or_batch_ready {
                return NextGateAction::FullMandatory;
            }
        }
        if snap.staging_len > 0 {
            return NextGateAction::FastTrain;
        }
        if snap.unverified_count > 0 && snap.staging_idle_for >= self.idle_flush_delay {
            return NextGateAction::FullIdleFlush;
        }
        NextGateAction::Idle
    }
}

/// One commit quarantined by [`FullEvictor`] at `refs/swarm/quarantine/<task>-<seq>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuarantinedCommit {
    pub entry: UnverifiedEntry,
    pub quarantine_ref: String,
    pub reason: String,
}

/// Result of [`FullEvictor::evict_and_replay`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvictionOutcome {
    /// New monotonic `refs/swarm/verified-watermark` commit SHA.
    pub new_watermark: String,
    /// New `refs/swarm/fast-tip` commit SHA (equals `new_watermark` when tail is empty).
    pub new_fast_tip: String,
    /// Clean entries from the suspect window that passed `verify_full` and landed in `new_watermark`.
    pub kept_in_watermark: Vec<UnverifiedEntry>,
    /// Evicted entries pinned to `refs/swarm/quarantine/<task>-<seq>`.
    pub quarantined: Vec<QuarantinedCommit>,
    /// Tail entries cleanly replayed onto `new_watermark`.
    pub replayed_tail: Vec<UnverifiedEntry>,
    /// Actual (non-cached) full-gate executions run during eviction.
    pub gate_runs: usize,
    /// `GateCache` hits during eviction.
    pub cache_hits: usize,
}

/// Blame + binary-split full-gate isolator over `verified-watermark..target`
/// that pins culprits to `refs/swarm/quarantine/<task>-<seq>`, replays the
/// clean subset onto `verified-watermark`, and replays any remaining tail.
pub struct FullEvictor<'a> {
    /// Isolated per-run bare object store (`<run-dir>/objects.git`).
    pub objects_git: &'a Path,
    /// Integration worktree backed by `objects_git`.
    pub worktree: &'a Path,
    /// Conflict union strategy used while replaying clean subsets and tail.
    pub union_mode: UnionMode,
    /// Optional content-addressed gate cache for 0s Tree-OID short-circuiting.
    pub cache: Option<&'a GateCache>,
    /// Full-gate command string (for `GateCacheKeyV2`).
    pub full_cmd: &'a str,
    /// Cone fingerprint for full-tier cache lookups (typically `"full:"`).
    pub full_cone: &'a str,
    pub ctx: &'a RunContext,
}

impl FullEvictor<'_> {
    // The standalone API has no manifest or task verification callback. Keep
    // its verdicts separate from the queue's manifest-bearing full gates.
    fn standalone_key(&self, tree: &str, fingerprint: &str) -> GateCacheKeyV2 {
        GateCacheKeyV2::new(
            tree,
            self.full_cmd,
            "watermark-full",
            self.full_cone,
            fingerprint,
        )
    }

    /// Isolate culprit(s) in `suspect_window` (anchored at `verified_watermark`),
    /// quarantine evicted commits under `refs/swarm/quarantine/<task>-<seq>`,
    /// advance `refs/swarm/verified-watermark`, and replay `tail` cleanly onto
    /// the new watermark.
    #[allow(clippy::too_many_arguments)]
    pub fn evict_and_replay<F>(
        &self,
        verified_watermark: &str,
        suspect_window: &[UnverifiedEntry],
        tail: &[UnverifiedEntry],
        initial_fail_tree: &str,
        initial_fail_log: &str,
        initial_failing_test_files: &[String],
        mut run_full_gate: F,
    ) -> io::Result<EvictionOutcome>
    where
        F: FnMut(&Path, &str) -> io::Result<GateCheckResult>,
    {
        let fingerprint = self.cache.and_then(|_| {
            let live = self
                .ctx
                .gate_sandbox()
                .map(|sb| {
                    let ecosystem = crate::calibrate::detect_ecosystem(&sb.source_repo);
                    crate::calibrate::detect_toolchain_fingerprint(&ecosystem, &sb.source_repo)
                })
                .unwrap_or_default();
            crate::gate_cache::execution_fingerprint(&live, None, &[], self.ctx, &[])
        });
        self.evict_with_subset_gate(
            verified_watermark,
            suspect_window,
            tail,
            initial_fail_tree,
            initial_fail_log,
            initial_failing_test_files,
            |tree, assembled, cache| {
                let cached = cache
                    .zip(fingerprint.as_deref())
                    .map(|(cache, fp)| (cache, self.standalone_key(&assembled.tree_hash, fp)));
                if let Some(entry) = cached
                    .as_ref()
                    .and_then(|(cache, key)| cache.lookup_v2(key))
                {
                    return Ok((
                        GateCheckResult {
                            passed: entry.passed,
                            log: entry.log_excerpt,
                            failing_test_files: Vec::new(),
                        },
                        true,
                    ));
                }
                let started = std::time::Instant::now();
                let result = run_full_gate(tree, &assembled.head)?;
                if let Some((cache, key)) = cached.filter(|_| !self.ctx.stopped()) {
                    let _ = cache.store_v2(
                        &key,
                        &GateCacheEntry {
                            passed: result.passed,
                            exit_code: if result.passed { 0 } else { 1 },
                            elapsed_s: started.elapsed().as_secs_f64(),
                            created_unix: now_unix(),
                            log_excerpt: result.log.clone(),
                        },
                    );
                }
                Ok((result, false))
            },
        )
    }

    /// Pass the applied indices in the suspect window to task-aware gates.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn evict_with_subset_gate<F>(
        &self,
        verified_watermark: &str,
        suspect_window: &[UnverifiedEntry],
        tail: &[UnverifiedEntry],
        initial_fail_tree: &str,
        initial_fail_log: &str,
        initial_failing_test_files: &[String],
        mut run_full_gate: F,
    ) -> io::Result<EvictionOutcome>
    where
        F: FnMut(
            &Path,
            &AssembledSubset,
            Option<&GateCache>,
        ) -> io::Result<(GateCheckResult, bool)>,
    {
        let scratch = TempScratch::new("evict")?;

        // Convert suspect entries into TrainRiders so we reuse TrainIsolator's
        // blame and binary splitting. Only the task-aware callback knows the exact key.
        let riders: Vec<TrainRider> = suspect_window
            .iter()
            .map(|e| TrainRider::new(e.task_id.clone(), e.commit.clone(), e.files.clone()))
            .collect();

        let initial = InitialTrainFailure {
            tree_hash: initial_fail_tree.to_owned(),
            parent_cone: self.full_cone.to_owned(),
            log: initial_fail_log.to_owned(),
            failing_test_files: initial_failing_test_files.to_vec(),
        };

        // Track new replayed commit SHAs produced when subsets land on `tip`.
        let mut landed_commits_by_idx: Vec<Option<String>> = vec![None; suspect_window.len()];

        let isolation = TrainIsolator::isolate_with_acceptance(
            verified_watermark,
            &riders,
            &initial,
            Vec::new(),
            |tip, subset| {
                let (assembled, per_idx) =
                    self.assemble_subset(tip, suspect_window, subset, &scratch.0)?;
                for (idx, sha) in per_idx {
                    landed_commits_by_idx[idx] = Some(sha);
                }
                Ok(assembled)
            },
            None,
            |assembled, _cone| {
                let (result, hit) = run_full_gate(self.worktree, assembled, self.cache)?;
                restore_worktree(self.worktree, &assembled.head, self.ctx)?;
                Ok((result, Vec::new(), hit))
            },
        )?;

        if self.ctx.stopped() {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "watermark eviction interrupted",
            ));
        }
        let new_watermark = isolation.final_tip;
        let mut kept_in_watermark = Vec::new();
        for idx in isolation.landed {
            let mut updated = suspect_window[idx].clone();
            if let Some(sha) = &landed_commits_by_idx[idx] {
                updated.commit = sha.clone();
            }
            kept_in_watermark.push(updated);
        }

        let mut quarantined = Vec::new();
        for rejected in isolation.rejected {
            let entry = suspect_window[rejected.index].clone();
            let reason = match rejected.reason {
                RejectionReason::Conflict => {
                    "conflict replaying commit without evicted dependency".to_owned()
                }
                RejectionReason::GateFailed { from_cache, .. } => {
                    if from_cache {
                        "full gate failed (tree-oid cache hit)".to_owned()
                    } else {
                        "full gate failed".to_owned()
                    }
                }
            };
            sync_commit_to_objects(self.objects_git, self.worktree, &entry.commit)?;
            let qref = pin_quarantine_ref(self.objects_git, &entry.task_id, &entry.commit)?;
            quarantined.push(QuarantinedCommit {
                entry,
                quarantine_ref: qref,
                reason,
            });
        }

        // Sync `new_watermark` from standalone slot worktree into `objects_git`,
        // then advance monotonic `refs/swarm/verified-watermark`.
        sync_commit_to_objects(self.objects_git, self.worktree, &new_watermark)?;
        git(
            self.objects_git,
            &[
                "update-ref",
                "refs/swarm/verified-watermark",
                &new_watermark,
            ],
        )?;

        // Replay any remaining tail commits onto `new_watermark`.
        restore_worktree(self.worktree, &new_watermark, self.ctx)?;
        let mut replayed_tail = Vec::new();
        let mut head = new_watermark.clone();
        for tail_entry in tail {
            match cherry_pick_with_union(
                self.worktree,
                &scratch.0,
                &head,
                &tail_entry.commit,
                self.union_mode,
                self.ctx,
            )? {
                PickOutcome::Applied(new_sha) => {
                    let mut updated = tail_entry.clone();
                    updated.commit = new_sha.clone();
                    head = new_sha;
                    replayed_tail.push(updated);
                }
                PickOutcome::AlreadyApplied => {
                    let mut updated = tail_entry.clone();
                    updated.commit = head.clone();
                    replayed_tail.push(updated);
                }
                PickOutcome::Conflict => {
                    sync_commit_to_objects(self.objects_git, self.worktree, &tail_entry.commit)?;
                    let qref = pin_quarantine_ref(
                        self.objects_git,
                        &tail_entry.task_id,
                        &tail_entry.commit,
                    )?;
                    quarantined.push(QuarantinedCommit {
                        entry: tail_entry.clone(),
                        quarantine_ref: qref,
                        reason: "tail commit conflicted after watermark eviction".to_owned(),
                    });
                }
            }
        }

        let new_fast_tip = head;
        sync_commit_to_objects(self.objects_git, self.worktree, &new_fast_tip)?;
        git(
            self.objects_git,
            &["update-ref", "refs/swarm/fast-tip", &new_fast_tip],
        )?;
        restore_worktree(self.worktree, &new_fast_tip, self.ctx)?;

        Ok(EvictionOutcome {
            new_watermark,
            new_fast_tip,
            kept_in_watermark,
            quarantined,
            replayed_tail,
            gate_runs: isolation.gate_runs,
            cache_hits: isolation.cache_hits,
        })
    }

    fn assemble_subset(
        &self,
        tip: &str,
        suspect_window: &[UnverifiedEntry],
        subset: &[usize],
        scratch: &Path,
    ) -> io::Result<(AssembledSubset, Vec<(usize, String)>)> {
        restore_worktree(self.worktree, tip, self.ctx)?;
        let mut head = tip.to_owned();
        let mut applied_indices = Vec::new();
        let mut conflict_indices = Vec::new();
        let mut per_idx = Vec::new();

        for &idx in subset {
            let entry = &suspect_window[idx];
            match cherry_pick_with_union(
                self.worktree,
                scratch,
                &head,
                &entry.commit,
                self.union_mode,
                self.ctx,
            )? {
                PickOutcome::Applied(new_sha) => {
                    head = new_sha.clone();
                    applied_indices.push(idx);
                    per_idx.push((idx, new_sha));
                }
                PickOutcome::AlreadyApplied => {
                    applied_indices.push(idx);
                    per_idx.push((idx, head.clone()));
                }
                PickOutcome::Conflict => {
                    conflict_indices.push(idx);
                }
            }
        }

        let tree_hash = GateCache::git_tree_hash(self.worktree, &head)?;
        Ok((
            AssembledSubset {
                head,
                tree_hash,
                applied_indices,
                conflict_indices,
            },
            per_idx,
        ))
    }
}

/// Pin an evicted commit at `refs/swarm/quarantine/<sanitized-task>-<seq>`
/// inside `objects_git`, choosing the next unused positive sequence number so
/// earlier quarantined commits are never overwritten.
pub fn pin_quarantine_ref(
    objects_git: &Path,
    task_id: &str,
    commit_sha: &str,
) -> io::Result<String> {
    let slug = sanitize_ref_component(task_id);
    for seq in 1u64..10_000 {
        let candidate = format!("refs/swarm/quarantine/{slug}-{seq}");
        let exists = git_command(objects_git)
            .args(["show-ref", "--verify", "--quiet", &candidate])
            .output()?
            .status
            .success();
        if !exists {
            git(objects_git, &["update-ref", &candidate, commit_sha])?;
            return Ok(candidate);
        }
    }
    Err(io::Error::other(format!(
        "exhausted quarantine ref sequence for {slug}"
    )))
}

fn sanitize_ref_component(raw: &str) -> String {
    let mapped: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '-'
            }
        })
        .collect();
    let collapsed = mapped.replace("..", "-");
    let trimmed = collapsed.trim_matches(['.', '-']);
    if trimmed.is_empty() {
        "task".to_owned()
    } else {
        trimmed.to_owned()
    }
}

enum PickOutcome {
    Applied(String),
    AlreadyApplied,
    Conflict,
}

fn cherry_pick_with_union(
    worktree: &Path,
    scratch: &Path,
    before: &str,
    commit: &str,
    union_mode: UnionMode,
    ctx: &RunContext,
) -> io::Result<PickOutcome> {
    let merged = git_command(worktree)
        .args(["cherry-pick", "--no-commit", commit])
        .output()?;
    if !merged.status.success() {
        let open = unmerged(worktree)?;
        if open.is_empty() {
            restore_worktree(worktree, before, ctx)?;
            return Err(io::Error::other(format!(
                "cherry-pick {commit} failed ({}): {}",
                merged.status,
                String::from_utf8_lossy(&merged.stderr).trim()
            )));
        }
        let open = union(worktree, scratch, open, union_mode)?;
        if !open.is_empty() {
            restore_worktree(worktree, before, ctx)?;
            return Ok(PickOutcome::Conflict);
        }
    }
    let current_tree = git(worktree, &["write-tree"])?;
    let before_tree = git(worktree, &["rev-parse", &format!("{before}^{{tree}}")])?;
    if current_tree == before_tree {
        restore_worktree(worktree, before, ctx)?;
        return Ok(PickOutcome::AlreadyApplied);
    }
    git(
        worktree,
        &["commit", "--quiet", "--no-verify", "-C", commit],
    )?;
    let new_sha = git(worktree, &["rev-parse", "HEAD"])?;
    Ok(PickOutcome::Applied(new_sha))
}

fn restore_worktree(worktree: &Path, commit: &str, ctx: &RunContext) -> io::Result<()> {
    let _ = git_command(worktree)
        .args(["cherry-pick", "--abort"])
        .output();
    git(
        worktree,
        &["checkout", "--quiet", "--force", "--detach", commit],
    )?;
    let clean = if ctx.keep_ignored() { "-fdq" } else { "-fdxq" };
    git(worktree, &["clean", clean])?;
    Ok(())
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

struct TempScratch(PathBuf);

impl TempScratch {
    fn new(label: &str) -> io::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "swarm-watermark-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for TempScratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scheduler_derives_bounds_from_timings_and_enforces_priority() {
        // 45s fast / 300s full -> ceil(300/45) = 7, L_max = max(600, 600) = 600s.
        let sched =
            WatermarkScheduler::from_timings(Duration::from_secs(45), Duration::from_secs(300));
        assert_eq!(sched.k_max, 7);
        assert_eq!(sched.k_min, 3);
        assert_eq!(sched.l_max, Duration::from_secs(600));

        // 1s fast / 600s full -> ceil(600) clamped to 8, L_max = 1200s.
        let high =
            WatermarkScheduler::from_timings(Duration::from_secs(1), Duration::from_secs(600));
        assert_eq!(high.k_max, 8);
        assert_eq!(high.l_max, Duration::from_secs(1200));

        // 100s fast / 150s full -> ceil(1.5) = 2 clamped up to 3.
        let low =
            WatermarkScheduler::from_timings(Duration::from_secs(100), Duration::from_secs(150));
        assert_eq!(low.k_max, 3);
        assert_eq!(low.l_max, Duration::from_secs(600));

        // Priority 1: FullBisect ALWAYS preempts fast trains & mandatory full.
        assert_eq!(
            sched.next_action(&SchedulerSnapshot {
                is_bisecting: true,
                unverified_count: 10,
                watermark_lag: Duration::from_secs(999),
                staging_len: 5,
                active_workers: 4,
                staging_idle_for: Duration::ZERO,
            }),
            NextGateAction::FullBisect
        );

        // Priority 2a: FullMandatory on K_max debt bound even with staging non-empty.
        assert_eq!(
            sched.next_action(&SchedulerSnapshot {
                is_bisecting: false,
                unverified_count: 7,
                watermark_lag: Duration::from_secs(10),
                staging_len: 3,
                active_workers: 4,
                staging_idle_for: Duration::ZERO,
            }),
            NextGateAction::FullMandatory
        );

        // Priority 2b: FullMandatory on L_max age bound.
        assert_eq!(
            sched.next_action(&SchedulerSnapshot {
                is_bisecting: false,
                unverified_count: 1,
                watermark_lag: Duration::from_secs(600),
                staging_len: 2,
                active_workers: 4,
                staging_idle_for: Duration::ZERO,
            }),
            NextGateAction::FullMandatory
        );

        // Priority 2c: FullMandatory when draining (active_workers == 0 && staging empty).
        assert_eq!(
            sched.next_action(&SchedulerSnapshot {
                is_bisecting: false,
                unverified_count: 1,
                watermark_lag: Duration::from_secs(1),
                staging_len: 0,
                active_workers: 0,
                staging_idle_for: Duration::ZERO,
            }),
            NextGateAction::FullMandatory
        );

        // Priority 3: FastTrain when below debt bounds and staging has items.
        assert_eq!(
            sched.next_action(&SchedulerSnapshot {
                is_bisecting: false,
                unverified_count: 4,
                watermark_lag: Duration::from_secs(120),
                staging_len: 2,
                active_workers: 4,
                staging_idle_for: Duration::ZERO,
            }),
            NextGateAction::FastTrain
        );

        // Priority 4: FullIdleFlush after quiet period when unverified < K_min and workers active.
        // The quiet period is one full-gate time (300s here), not a fixed few seconds.
        assert_eq!(sched.idle_flush_delay, Duration::from_secs(300));
        assert_eq!(
            sched.next_action(&SchedulerSnapshot {
                is_bisecting: false,
                unverified_count: 2,
                watermark_lag: Duration::from_secs(20),
                staging_len: 0,
                active_workers: 2,
                staging_idle_for: Duration::from_secs(299),
            }),
            NextGateAction::Idle
        );
        assert_eq!(
            sched.next_action(&SchedulerSnapshot {
                is_bisecting: false,
                unverified_count: 2,
                watermark_lag: Duration::from_secs(20),
                staging_len: 0,
                active_workers: 2,
                staging_idle_for: Duration::from_secs(300),
            }),
            NextGateAction::FullIdleFlush
        );
    }

    #[test]
    fn an_idle_verification_waits_one_full_gate_for_running_workers() {
        let quiet =
            |idle_s: u64, active_workers: usize, unverified_count: usize| SchedulerSnapshot {
                is_bisecting: false,
                unverified_count,
                watermark_lag: Duration::from_secs(idle_s),
                staging_len: 0,
                active_workers,
                staging_idle_for: Duration::from_secs(idle_s),
            };
        // A 262s full gate: one landing, two workers still running.
        let sched =
            WatermarkScheduler::from_timings(Duration::from_secs(21), Duration::from_secs(262));
        assert_eq!(sched.idle_flush_delay, Duration::from_secs(262));
        assert_eq!(sched.next_action(&quiet(5, 2, 1)), NextGateAction::Idle);
        assert_eq!(sched.next_action(&quiet(261, 2, 1)), NextGateAction::Idle);
        assert_eq!(
            sched.next_action(&quiet(262, 2, 1)),
            NextGateAction::FullIdleFlush
        );
        // Nothing to wait for: the last worker has finished.
        assert_eq!(
            sched.next_action(&quiet(0, 0, 1)),
            NextGateAction::FullMandatory
        );
        // A batch of K_min does not wait either.
        assert_eq!(
            sched.next_action(&quiet(0, 2, 3)),
            NextGateAction::FullMandatory
        );

        // A gate faster than the old fixed delay keeps that delay.
        let quick =
            WatermarkScheduler::from_timings(Duration::from_millis(50), Duration::from_millis(400));
        assert_eq!(
            quick.idle_flush_delay,
            Duration::from_secs(DEFAULT_IDLE_FLUSH_SECS)
        );

        // An uncalibrated scheduler given an observed gate time changes only the wait.
        let observed = WatermarkScheduler::default().holding_for_full_gate(Duration::from_secs(90));
        assert_eq!(observed.idle_flush_delay, Duration::from_secs(90));
        assert_eq!(observed.k_max, DEFAULT_K_MAX);
        assert_eq!(observed.l_max, Duration::from_secs(MIN_L_MAX_SECS));
        // The wait never exceeds the age bound.
        let slow = WatermarkScheduler::default().holding_for_full_gate(Duration::from_secs(4_000));
        assert_eq!(slow.idle_flush_delay, Duration::from_secs(MIN_L_MAX_SECS));
    }

    #[test]
    fn p1_cache_watermark_migration_preserves_pending_riders() {
        let scratch = TempScratch::new("migration").unwrap();
        let path = scratch.0.join("watermark.tsv");
        fs::write(
            &path,
            "watermark\t1\nc1\torig-1\tagent-1\ta.rs|b.rs\t1\t123\n",
        )
        .unwrap();
        let entries = load_unverified_entries(&path).unwrap();
        assert_eq!(entries[0].files, ["a.rs", "b.rs"]);
        assert_eq!(entries[0].orig_submission, "orig-1");
        assert!(fs::read_to_string(&path)
            .unwrap()
            .starts_with("watermark\t2\n"));
        assert_eq!(load_unverified_entries(&path).unwrap(), entries);
    }

    #[test]
    fn watermark_state_pauses_fast_trains_during_bisect_and_roundtrips_tsv() {
        let scratch = TempScratch::new("tsv").unwrap();
        let tsv = scratch.0.join("watermark.tsv");

        let mut state = WatermarkState::new("base-0", Some(tsv.clone()));
        assert!(!state.should_pause_fast_trains());

        let e1 = UnverifiedEntry {
            commit: "c1".into(),
            orig_submission: "orig-1".into(),
            task_id: "agent-1".into(),
            files: vec!["src/a.rs".into(), "docs/foo|bar.md".into()],
            train_id: 1,
            landed_at_unix: 1_700_000_010,
        };
        let e2 = UnverifiedEntry {
            commit: "c2".into(),
            orig_submission: "orig-2".into(),
            task_id: "agent-2".into(),
            files: vec!["src/b.rs".into()],
            train_id: 1,
            landed_at_unix: 1_700_000_020,
        };
        state.record_fast_land(e1.clone()).unwrap();
        state.record_fast_land(e2.clone()).unwrap();

        assert_eq!(state.fast_tip(), "c2");
        assert_eq!(state.unverified_count(), 2);
        assert_eq!(state.watermark_lag(1_700_000_110), Duration::from_secs(100));

        // Reload from disk matches exactly (including pipe in filename!).
        let loaded = WatermarkState::load_or_new("base-0", tsv.clone()).unwrap();
        assert_eq!(loaded.fast_tip(), "c2");
        assert_eq!(
            loaded
                .unverified_entries()
                .iter()
                .cloned()
                .collect::<Vec<_>>(),
            vec![e1.clone(), e2.clone()]
        );

        // Entering Bisecting pauses fast trains until watermark advances.
        state.begin_full_bisect("c2");
        assert!(state.should_pause_fast_trains());

        let drained = state.advance_watermark("c1").unwrap();
        assert_eq!(drained, vec![e1]);
        assert!(!state.should_pause_fast_trains());
        assert_eq!(state.verified_watermark(), "c1");
        assert_eq!(state.fast_tip(), "c2");
        assert_eq!(load_unverified_entries(&tsv).unwrap(), vec![e2]);
    }

    #[test]
    fn full_evictor_quarantines_culprit_and_replays_clean_subset_and_tail() {
        let scratch = TempScratch::new("evictor-git").unwrap();
        let objects = scratch.0.join("objects.git");
        let tree = scratch.0.join("integration");
        let cache = GateCache::open(scratch.0.join("cache")).unwrap();
        let ctx = RunContext::isolated(true);

        git(&scratch.0, &["init", "--quiet", "--bare", "objects.git"]).unwrap();
        // Create initial base commit in a temporary seed checkout, then detach into integration worktree.
        let seed = scratch.0.join("seed");
        fs::create_dir_all(&seed).unwrap();
        git(&seed, &["init", "--quiet"]).unwrap();
        fs::write(seed.join("base.txt"), "base\n").unwrap();
        git(&seed, &["add", "--all"]).unwrap();
        git(&seed, &["commit", "--quiet", "-m", "base"]).unwrap();
        let base_sha = git(&seed, &["rev-parse", "HEAD"]).unwrap();
        git(
            &objects,
            &[
                "fetch",
                "--quiet",
                seed.to_str().unwrap(),
                "HEAD:refs/swarm/base",
            ],
        )
        .unwrap();
        git(
            &objects,
            &[
                "worktree",
                "add",
                "--quiet",
                "--detach",
                tree.to_str().unwrap(),
                &base_sha,
            ],
        )
        .unwrap();
        git(
            &objects,
            &["update-ref", "refs/swarm/verified-watermark", &base_sha],
        )
        .unwrap();

        let make_commit = |file: &str, body: &str, msg: &str| -> String {
            fs::write(tree.join(file), body).unwrap();
            git(&tree, &["add", "--all"]).unwrap();
            git(&tree, &["commit", "--quiet", "-m", msg]).unwrap();
            git(&tree, &["rev-parse", "HEAD"]).unwrap()
        };

        // Suspect window: C1 (clean), C2 (clean), C3 (BAD poison file), C4 (clean).
        let c1 = make_commit("a.swift", "let a = 1\n", "c1");
        let c2 = make_commit("b.swift", "let b = 2\n", "c2");
        let c3 = make_commit("bad.swift", "BROKEN\n", "c3");
        let c4 = make_commit("d.swift", "let d = 4\n", "c4");
        let target_tree = GateCache::git_tree_hash(&tree, &c4).unwrap();

        // Tail commits already landed on fast-tip after target: C5 (clean), C6 (depends on bad.swift!).
        let c5 = make_commit("e.swift", "let e = 5\n", "c5");
        let c6 = make_commit("bad.swift", "BROKEN\nEXTRA_LINE\n", "c6");
        git(&objects, &["update-ref", "refs/swarm/fast-tip", &c6]).unwrap();

        let entry = |sha: &str, task: &str, file: &str| UnverifiedEntry {
            commit: sha.to_owned(),
            orig_submission: sha.to_owned(),
            task_id: task.to_owned(),
            files: vec![file.to_owned()],
            train_id: 1,
            landed_at_unix: 100,
        };
        let suspect_window = vec![
            entry(&c1, "agent-1", "a.swift"),
            entry(&c2, "agent-2", "b.swift"),
            entry(&c3, "agent-3", "bad.swift"),
            entry(&c4, "agent-4", "d.swift"),
        ];
        let tail = vec![
            entry(&c5, "agent-5", "e.swift"),
            entry(&c6, "agent-6", "bad.swift"),
        ];

        let evictor = FullEvictor {
            objects_git: &objects,
            worktree: &tree,
            union_mode: UnionMode::AppendOnly,
            cache: Some(&cache),
            full_cmd: "verify-full",
            full_cone: "full:",
            ctx: &ctx,
        };

        // Seed the standalone full-gate namespace for the failed tree.
        cache
            .store_v2(
                &evictor.standalone_key(
                    &target_tree,
                    &crate::gate_cache::execution_fingerprint("", None, &[], &ctx, &[]).unwrap(),
                ),
                &GateCacheEntry {
                    passed: false,
                    exit_code: 1,
                    elapsed_s: 300.0,
                    created_unix: now_unix(),
                    log_excerpt: "bad.swift:1:1: error: broken\n".into(),
                },
            )
            .unwrap();

        let outcome = evictor
            .evict_and_replay(
                &base_sha,
                &suspect_window,
                &tail,
                &target_tree,
                "bad.swift:1:1: error: broken\n",
                &[],
                |wt, _head| {
                    if wt.join("bad.swift").exists() {
                        Ok(GateCheckResult::fail(
                            "bad.swift:1:1: error: broken\n",
                            Vec::new(),
                        ))
                    } else {
                        Ok(GateCheckResult::pass())
                    }
                },
            )
            .unwrap();

        // Only 1 full gate run needed (clean_complement [C1,C2,C4]); C3 hit 0s Tree-OID cache!
        assert_eq!(outcome.gate_runs, 1);
        assert_eq!(outcome.cache_hits, 1);
        assert_eq!(
            outcome
                .kept_in_watermark
                .iter()
                .map(|e| e.task_id.as_str())
                .collect::<Vec<_>>(),
            vec!["agent-1", "agent-2", "agent-4"]
        );
        // C5 replayed cleanly onto new_watermark; C6 conflicted (depended on bad.swift) and was quarantined!
        assert_eq!(
            outcome
                .replayed_tail
                .iter()
                .map(|e| e.task_id.as_str())
                .collect::<Vec<_>>(),
            vec!["agent-5"]
        );
        assert_eq!(outcome.quarantined.len(), 2);
        assert_eq!(
            outcome.quarantined[0].quarantine_ref,
            "refs/swarm/quarantine/agent-3-1"
        );
        assert_eq!(
            outcome.quarantined[1].quarantine_ref,
            "refs/swarm/quarantine/agent-6-1"
        );

        // Verify refs in objects.git!
        assert_eq!(
            git(&objects, &["rev-parse", "refs/swarm/quarantine/agent-3-1"]).unwrap(),
            c3
        );
        assert_eq!(
            git(&objects, &["rev-parse", "refs/swarm/quarantine/agent-6-1"]).unwrap(),
            c6
        );
        assert_eq!(
            git(&objects, &["rev-parse", "refs/swarm/verified-watermark"]).unwrap(),
            outcome.new_watermark
        );
        assert_eq!(
            git(&objects, &["rev-parse", "refs/swarm/fast-tip"]).unwrap(),
            outcome.new_fast_tip
        );
        // Worktree at new_fast_tip has a, b, d, e and NOT bad.swift!
        assert!(tree.join("a.swift").exists());
        assert!(tree.join("b.swift").exists());
        assert!(tree.join("d.swift").exists());
        assert!(tree.join("e.swift").exists());
        assert!(!tree.join("bad.swift").exists());
    }

    #[test]
    fn full_evictor_standalone_slot_repo_syncs_objects_before_updating_refs() {
        let scratch = TempScratch::new("evictor-standalone-slot").unwrap();
        let seed = scratch.0.join("repo");
        let objects = scratch.0.join("objects.git");
        let gate_tree = scratch.0.join("slots/gate/tree");
        let cache = GateCache::open(scratch.0.join("cache")).unwrap();
        let ctx = RunContext::isolated(true);

        // Source repository with initial base commit.
        fs::create_dir_all(&seed).unwrap();
        git(&seed, &["init", "--quiet"]).unwrap();
        fs::write(seed.join("base.txt"), "base\n").unwrap();
        git(&seed, &["add", "--all"]).unwrap();
        git(&seed, &["commit", "--quiet", "-m", "base"]).unwrap();
        let base_sha = git(&seed, &["rev-parse", "HEAD"]).unwrap();

        // Isolated per-run bare objects.git reading repo/.git/objects via alternates.
        git(&scratch.0, &["init", "--quiet", "--bare", "objects.git"]).unwrap();
        fs::create_dir_all(objects.join("objects/info")).unwrap();
        fs::write(
            objects.join("objects/info/alternates"),
            format!("{}\n", seed.join(".git/objects").display()),
        )
        .unwrap();
        git(
            &objects,
            &["update-ref", "refs/swarm/verified-watermark", &base_sha],
        )
        .unwrap();

        // Standalone persistent gate/tree repo (NOT a linked git worktree) with alternates
        // matching SlotPool's layout.
        fs::create_dir_all(&gate_tree).unwrap();
        git(&gate_tree, &["init", "--quiet"]).unwrap();
        assert!(
            gate_tree.join(".git").is_dir(),
            "gate/tree must be a standalone git repo, not a linked worktree"
        );
        fs::create_dir_all(gate_tree.join(".git/objects/info")).unwrap();
        fs::write(
            gate_tree.join(".git/objects/info/alternates"),
            format!(
                "{}\n{}\n",
                objects.join("objects").display(),
                seed.join(".git/objects").display()
            ),
        )
        .unwrap();
        git(&gate_tree, &["checkout", "--quiet", "--detach", &base_sha]).unwrap();

        let make_commit = |file: &str, body: &str, msg: &str| -> String {
            fs::write(gate_tree.join(file), body).unwrap();
            git(&gate_tree, &["add", "--all"]).unwrap();
            git(&gate_tree, &["commit", "--quiet", "-m", msg]).unwrap();
            git(&gate_tree, &["rev-parse", "HEAD"]).unwrap()
        };

        let c1 = make_commit("a.swift", "let a = 1\n", "c1");
        let c2 = make_commit("b.swift", "let b = 2\n", "c2");
        let c3 = make_commit("bad.swift", "BROKEN\n", "c3");
        let c4 = make_commit("d.swift", "let d = 4\n", "c4");
        let target_tree = GateCache::git_tree_hash(&gate_tree, &c4).unwrap();
        let c5 = make_commit("e.swift", "let e = 5\n", "c5");
        let c6 = make_commit("bad.swift", "BROKEN\nEXTRA_LINE\n", "c6");

        // Confirm objects.git does NOT yet contain any commits created in standalone gate/tree.
        assert!(!git_command(&objects)
            .args(["cat-file", "-e", &format!("{c4}^{{commit}}")])
            .status()
            .unwrap()
            .success());
        assert!(!git_command(&objects)
            .args(["cat-file", "-e", &format!("{c6}^{{commit}}")])
            .status()
            .unwrap()
            .success());

        let entry = |sha: &str, task: &str, file: &str| UnverifiedEntry {
            commit: sha.to_owned(),
            orig_submission: sha.to_owned(),
            task_id: task.to_owned(),
            files: vec![file.to_owned()],
            train_id: 1,
            landed_at_unix: 100,
        };
        let suspect_window = vec![
            entry(&c1, "agent-1", "a.swift"),
            entry(&c2, "agent-2", "b.swift"),
            entry(&c3, "agent-3", "bad.swift"),
            entry(&c4, "agent-4", "d.swift"),
        ];
        let tail = vec![
            entry(&c5, "agent-5", "e.swift"),
            entry(&c6, "agent-6", "bad.swift"),
        ];

        let evictor = FullEvictor {
            objects_git: &objects,
            worktree: &gate_tree,
            union_mode: UnionMode::AppendOnly,
            cache: Some(&cache),
            full_cmd: "verify-full",
            full_cone: "full:",
            ctx: &ctx,
        };

        let outcome = evictor
            .evict_and_replay(
                &base_sha,
                &suspect_window,
                &tail,
                &target_tree,
                "bad.swift:1:1: error: broken\n",
                &[],
                |wt, _head| {
                    if wt.join("bad.swift").exists() {
                        Ok(GateCheckResult::fail(
                            "bad.swift:1:1: error: broken\n",
                            Vec::new(),
                        ))
                    } else {
                        Ok(GateCheckResult::pass())
                    }
                },
            )
            .unwrap();

        assert_eq!(
            outcome
                .kept_in_watermark
                .iter()
                .map(|e| e.task_id.as_str())
                .collect::<Vec<_>>(),
            vec!["agent-1", "agent-2", "agent-4"]
        );
        assert_eq!(
            outcome
                .replayed_tail
                .iter()
                .map(|e| e.task_id.as_str())
                .collect::<Vec<_>>(),
            vec!["agent-5"]
        );
        assert_eq!(outcome.quarantined.len(), 2);

        // All refs in objects.git resolve cleanly even though objects originated in standalone gate/tree!
        assert_eq!(
            git(&objects, &["rev-parse", "refs/swarm/quarantine/agent-3-1"]).unwrap(),
            c3
        );
        assert_eq!(
            git(&objects, &["rev-parse", "refs/swarm/quarantine/agent-6-1"]).unwrap(),
            c6
        );
        assert_eq!(
            git(&objects, &["rev-parse", "refs/swarm/verified-watermark"]).unwrap(),
            outcome.new_watermark
        );
        assert_eq!(
            git(&objects, &["rev-parse", "refs/swarm/fast-tip"]).unwrap(),
            outcome.new_fast_tip
        );
        assert_eq!(
            git(
                &objects,
                &["rev-parse", &format!("{}~1", outcome.new_fast_tip)]
            )
            .unwrap(),
            outcome.new_watermark
        );
        assert!(gate_tree.join("a.swift").exists());
        assert!(gate_tree.join("b.swift").exists());
        assert!(gate_tree.join("d.swift").exists());
        assert!(gate_tree.join("e.swift").exists());
        assert!(!gate_tree.join("bad.swift").exists());
    }
}
