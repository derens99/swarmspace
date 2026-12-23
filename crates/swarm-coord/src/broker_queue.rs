//! Pure, deterministic priority build-token queue for the machine-wide broker.
//!
//! Zero I/O and zero OS calls: `crates/swarm-queue/src/broker.rs` wraps this
//! state machine behind a `Mutex`/`Condvar` and Unix domain socket transport.
//!
//! Invariants:
//! - Strict priority order: `GateFull (0) > GateFast (1) > Repair (2) > SelfCheck (3) > Background (4)`,
//!   with FIFO tie-breaking by monotonically increasing `enqueue_seq`.
//! - Per-worker single-slot `self_check` deduplication: submitting a new `self_check`
//!   replaces any stale queued `self_check` from the same worker in the same run.
//! - Gate-first `self_check` shedding: rejects `self_check` immediately when
//!   `SelfCheckPolicy::Shed`, when a gate is waiting or running, or when the
//!   `self_check` queue reaches `max_sc_queue`.
//! - Multi-run federated policy aggregation: effective capacity is the minimum
//!   `max_builds` (>= 1) across all connected runs, `self_check` is the strictest
//!   policy, and `max_sc_queue` is the minimum cap.

use std::collections::BTreeMap;

/// Build priority tiers. Lower numeric value = higher priority.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum BuildPriority {
    /// Full watermark gate, `--final-check`, or serial integration gate.
    GateFull = 0,
    /// Fast train gate (never starves a queued `GateFull`).
    GateFast = 1,
    /// Repair builds (`run_repair`).
    Repair = 2,
    /// Agent ad-hoc self-check builds inside worker trees.
    SelfCheck = 3,
    /// Background maintenance, calibration, or warmup tasks.
    Background = 4,
}

impl BuildPriority {
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::GateFull),
            1 => Some(Self::GateFast),
            2 => Some(Self::Repair),
            3 => Some(Self::SelfCheck),
            4 => Some(Self::Background),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::GateFull => "gate_full",
            Self::GateFast => "gate_fast",
            Self::Repair => "repair",
            Self::SelfCheck => "self_check",
            Self::Background => "background",
        }
    }

    pub fn from_str_name(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "0" | "gate_full" | "gate-full" | "full" => Some(Self::GateFull),
            "1" | "gate_fast" | "gate-fast" | "fast" => Some(Self::GateFast),
            "2" | "repair" => Some(Self::Repair),
            "3" | "self_check" | "self-check" | "selfcheck" => Some(Self::SelfCheck),
            "4" | "background" | "bg" => Some(Self::Background),
            _ => None,
        }
    }

    pub const fn is_gate(self) -> bool {
        matches!(self, Self::GateFull | Self::GateFast)
    }

    pub const fn is_self_check(self) -> bool {
        matches!(self, Self::SelfCheck)
    }
}

/// Admission policy for worker `self_check` build requests.
///
/// Ordered from most permissive (`Allow`) to strictest (`Shed`) so `Ord::max`
/// computes the strictest combined policy across federated runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum SelfCheckPolicy {
    /// Allow `self_check` builds up to `max_sc_queue` when no gate is waiting/running.
    #[default]
    Allow = 0,
    /// Allow `self_check` only when capacity is immediately idle (no queueing behind others).
    FastOnly = 1,
    /// Shed all `self_check` builds immediately (reserves warm build slot for gate train).
    Shed = 2,
}

impl SelfCheckPolicy {
    pub fn strictest(self, other: Self) -> Self {
        self.max(other)
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::FastOnly => "fast_only",
            Self::Shed => "shed",
        }
    }

    pub fn from_str_name(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "allow" => Some(Self::Allow),
            "fast_only" | "fast-only" | "fastonly" => Some(Self::FastOnly),
            "shed" => Some(Self::Shed),
            _ => None,
        }
    }
}

/// Reason a build request was shed instead of granted or queued.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ShedReason {
    GateWaiting,
    QueueFull,
    MemoryPressure,
    BuildSlotReserved,
    Superseded,
    TimedOut,
}

impl ShedReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::GateWaiting => "gate_waiting",
            Self::QueueFull => "queue_full",
            Self::MemoryPressure => "memory_pressure",
            Self::BuildSlotReserved => "build_slot_reserved",
            Self::Superseded => "superseded",
            Self::TimedOut => "timed_out",
        }
    }

    pub fn from_str_name(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "gate_waiting" => Some(Self::GateWaiting),
            "queue_full" => Some(Self::QueueFull),
            "memory_pressure" => Some(Self::MemoryPressure),
            "build_slot_reserved" => Some(Self::BuildSlotReserved),
            "superseded" => Some(Self::Superseded),
            "timed_out" => Some(Self::TimedOut),
            _ => None,
        }
    }
}

/// Per-run resource policy submitted via `SET_POLICY`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunPolicy {
    pub max_builds: usize,
    pub self_check: SelfCheckPolicy,
    pub max_sc_queue: usize,
}

impl Default for RunPolicy {
    fn default() -> Self {
        Self {
            max_builds: 1,
            self_check: SelfCheckPolicy::Allow,
            max_sc_queue: 2,
        }
    }
}

/// Incoming request to acquire a build token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcquireRequest {
    pub priority: BuildPriority,
    pub cost: usize,
    pub worker: String,
    pub run_id: String,
    pub key: Option<String>,
    pub preemptable: bool,
    pub pid: u32,
}

impl AcquireRequest {
    pub fn new(priority: BuildPriority, worker: impl Into<String>) -> Self {
        Self {
            priority,
            cost: 1,
            worker: worker.into(),
            run_id: String::new(),
            key: None,
            preemptable: priority.is_self_check(),
            pid: 0,
        }
    }
}

/// An active build token lease held by a connected client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveLease {
    pub lease_id: u64,
    pub priority: BuildPriority,
    pub cost: usize,
    pub worker: String,
    pub run_id: String,
    pub key: Option<String>,
    pub preemptable: bool,
    pub pid: u32,
    pub pgid: Option<u32>,
}

/// A queued request waiting for capacity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaiterEntry {
    pub waiter_id: u64,
    pub enqueue_seq: u64,
    pub priority: BuildPriority,
    pub cost: usize,
    pub worker: String,
    pub run_id: String,
    pub key: Option<String>,
    pub preemptable: bool,
    pub pid: u32,
}

/// Immediate outcome of [`BrokerQueue::enqueue`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AcquireOutcome {
    Granted {
        lease_id: u64,
        capacity: usize,
    },
    /// An equal or higher priority leader in this run holds the same non-empty `key`.
    Coalesced {
        waiter_id: u64,
        leader_lease_id: u64,
    },
    Queued {
        waiter_id: u64,
        /// 1-based queue position.
        position: usize,
        holder: String,
        wait_est_ms: u64,
        /// If a stale queued `self_check` from the same worker was replaced.
        replaced_waiter: Option<u64>,
    },
    Shed {
        reason: ShedReason,
        wait_est_ms: u64,
    },
}

/// Asynchronous decision delivered to a queued waiter via [`BrokerQueue::poll_waiter`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WaiterOutcome {
    StillQueued {
        position: usize,
    },
    /// Waiting on an active singleflight leader lease to complete.
    WaitingCoalesced {
        leader_lease_id: u64,
    },
    Granted {
        lease_id: u64,
        capacity: usize,
    },
    /// Singleflight leader finished and broadcast its outcome to this follower.
    Coalesced {
        leader_lease_id: u64,
        exit_code: i32,
        summary: String,
    },
    Shed {
        reason: ShedReason,
        wait_est_ms: u64,
    },
}

/// Point-in-time snapshot returned for `STATUS`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrokerStatus {
    pub effective_max_builds: usize,
    pub effective_self_check: SelfCheckPolicy,
    pub effective_max_sc_queue: usize,
    pub used_capacity: usize,
    pub active_leases: Vec<ActiveLease>,
    pub waiters: Vec<WaiterEntry>,
    pub run_policies: BTreeMap<String, RunPolicy>,
    pub total_grants: u64,
    pub total_sheds: u64,
    pub total_reaps: u64,
    pub total_coalesced: u64,
    pub avg_lease_ms: u64,
}

/// Default estimated lease duration (ms) before any completed builds are observed.
const DEFAULT_AVG_LEASE_MS: u64 = 15_000;

/// Pure deterministic priority build-token queue.
#[derive(Debug)]
pub struct BrokerQueue {
    base_policy: RunPolicy,
    run_policies: BTreeMap<String, RunPolicy>,
    active: BTreeMap<u64, ActiveLease>,
    /// Always kept sorted by `(priority, enqueue_seq)`.
    waiters: Vec<WaiterEntry>,
    /// Waiters promoted to active leases, waiting for their connection thread to consume.
    promoted: BTreeMap<u64, (u64, usize)>,
    /// Waiters shed while queued (e.g. superseded or policy tightened to `Shed`).
    shed_waiters: BTreeMap<u64, (ShedReason, u64)>,
    /// Singleflight followers indexed by active leader `lease_id` -> follower `waiter_id`s.
    coalesced_waiters: BTreeMap<u64, Vec<u64>>,
    /// Reverse index for quick cancellation/poll lookup: follower `waiter_id` -> `leader_lease_id`.
    coalesced_leader_by_waiter: BTreeMap<u64, u64>,
    /// Completed singleflight outcomes ready for `poll_waiter`: `waiter_id` -> `(leader_lease_id, exit_code, summary)`.
    coalesced_outcomes: BTreeMap<u64, (u64, i32, String)>,
    next_lease_id: u64,
    next_waiter_id: u64,
    next_enqueue_seq: u64,
    total_grants: u64,
    total_sheds: u64,
    total_reaps: u64,
    total_coalesced: u64,
    avg_lease_ms: u64,
    observed_leases: u64,
}

impl Default for BrokerQueue {
    fn default() -> Self {
        Self::new(1)
    }
}

impl BrokerQueue {
    pub fn new(base_max_builds: usize) -> Self {
        Self::with_policy(RunPolicy {
            max_builds: base_max_builds.max(1),
            ..RunPolicy::default()
        })
    }

    pub fn with_policy(mut base_policy: RunPolicy) -> Self {
        base_policy.max_builds = base_policy.max_builds.max(1);
        Self {
            base_policy,
            run_policies: BTreeMap::new(),
            active: BTreeMap::new(),
            waiters: Vec::new(),
            promoted: BTreeMap::new(),
            shed_waiters: BTreeMap::new(),
            coalesced_waiters: BTreeMap::new(),
            coalesced_leader_by_waiter: BTreeMap::new(),
            coalesced_outcomes: BTreeMap::new(),
            next_lease_id: 1,
            next_waiter_id: 1,
            next_enqueue_seq: 1,
            total_grants: 0,
            total_sheds: 0,
            total_reaps: 0,
            total_coalesced: 0,
            avg_lease_ms: DEFAULT_AVG_LEASE_MS,
            observed_leases: 0,
        }
    }

    /// Compute effective federated policy across all connected runs.
    ///
    /// When no run policies are registered, falls back to `base_policy`.
    /// When one or more runs are connected, takes `min(max_builds)` (>= 1),
    /// strictest `self_check`, and `min(max_sc_queue)`.
    pub fn effective_policy(&self) -> RunPolicy {
        if self.run_policies.is_empty() {
            return RunPolicy {
                max_builds: self.base_policy.max_builds.max(1),
                self_check: self.base_policy.self_check,
                max_sc_queue: self.base_policy.max_sc_queue,
            };
        }
        let mut max_builds = usize::MAX;
        let mut self_check = SelfCheckPolicy::Allow;
        let mut max_sc_queue = usize::MAX;
        for policy in self.run_policies.values() {
            max_builds = max_builds.min(policy.max_builds.max(1));
            self_check = self_check.strictest(policy.self_check);
            max_sc_queue = max_sc_queue.min(policy.max_sc_queue);
        }
        RunPolicy {
            max_builds: max_builds.max(1),
            self_check,
            max_sc_queue,
        }
    }

    /// Sum of costs of all currently active leases.
    pub fn used_capacity(&self) -> usize {
        self.active.values().map(|l| l.cost).sum()
    }

    /// True when no leases are active, no waiters are queued, and no run policies are held.
    pub fn is_idle(&self) -> bool {
        self.active.is_empty()
            && self.waiters.is_empty()
            && self.promoted.is_empty()
            && self.coalesced_waiters.is_empty()
            && self.run_policies.is_empty()
    }

    /// Register or update a run's policy.
    ///
    /// If the new effective policy sheds `self_check`, any queued `self_check`
    /// waiters are immediately transitioned to `Shed(BuildSlotReserved)`.
    /// If effective capacity increased, eligible waiters are promoted.
    /// Returns the IDs of any waiters newly promoted.
    pub fn set_run_policy(&mut self, run_id: impl Into<String>, mut policy: RunPolicy) -> Vec<u64> {
        policy.max_builds = policy.max_builds.max(1);
        self.run_policies.insert(run_id.into(), policy);
        self.apply_policy_change()
    }

    /// Remove a disconnected run's policy and re-evaluate queued waiters.
    pub fn drop_run_policy(&mut self, run_id: &str) -> Vec<u64> {
        if self.run_policies.remove(run_id).is_some() {
            self.apply_policy_change()
        } else {
            Vec::new()
        }
    }

    fn apply_policy_change(&mut self) -> Vec<u64> {
        let eff = self.effective_policy();
        if eff.self_check == SelfCheckPolicy::Shed {
            let wait_est = self.estimate_wait_ms(self.waiters.len().max(1));
            let mut remaining = Vec::with_capacity(self.waiters.len());
            for w in self.waiters.drain(..) {
                if w.priority.is_self_check() {
                    self.total_sheds += 1;
                    self.shed_waiters
                        .insert(w.waiter_id, (ShedReason::BuildSlotReserved, wait_est));
                } else {
                    remaining.push(w);
                }
            }
            self.waiters = remaining;
        }
        self.drain_waiters()
    }

    /// Submit a build token request.
    pub fn enqueue(&mut self, mut req: AcquireRequest) -> AcquireOutcome {
        req.cost = req.cost.max(1);
        let eff = self.effective_policy();

        // A follower trusts the leader's result. Never let another run or a
        // lower-priority build (e.g. a worker self-check) answer a gate.
        if let Some(ref key) = req.key {
            if !key.is_empty() {
                if let Some((&leader_lease_id, _)) = self.active.iter().find(|(_, leader)| {
                    leader.run_id == req.run_id
                        && leader.priority <= req.priority
                        && leader.key.as_ref() == Some(key)
                }) {
                    let waiter_id = self.next_waiter_id;
                    self.next_waiter_id += 1;
                    self.total_coalesced += 1;
                    self.coalesced_waiters
                        .entry(leader_lease_id)
                        .or_default()
                        .push(waiter_id);
                    self.coalesced_leader_by_waiter
                        .insert(waiter_id, leader_lease_id);
                    return AcquireOutcome::Coalesced {
                        waiter_id,
                        leader_lease_id,
                    };
                }
            }
        }

        // 1. Self-check shedding rules.
        if req.priority.is_self_check() {
            if eff.self_check == SelfCheckPolicy::Shed {
                self.total_sheds += 1;
                return AcquireOutcome::Shed {
                    reason: ShedReason::BuildSlotReserved,
                    wait_est_ms: self.estimate_wait_ms(1),
                };
            }
            let gate_waiting = self.waiters.iter().any(|w| w.priority.is_gate());
            if self.has_active_gate() || gate_waiting {
                self.total_sheds += 1;
                return AcquireOutcome::Shed {
                    reason: ShedReason::GateWaiting,
                    wait_est_ms: self.estimate_wait_ms(self.waiters.len().max(1)),
                };
            }
        }

        // 2. Immediate grant if capacity allows and no higher-priority waiter is blocked.
        let blocked_by_higher_or_equal = self
            .waiters
            .first()
            .is_some_and(|head| head.priority <= req.priority);
        if !blocked_by_higher_or_equal && self.can_fit(req.cost, eff.max_builds) {
            let lease_id = self.grant_now(req);
            return AcquireOutcome::Granted {
                lease_id,
                capacity: eff.max_builds,
            };
        }

        // 3. Cannot grant immediately: enforce self_check queueing policy & per-worker dedup.
        let mut replaced_waiter = None;
        if req.priority.is_self_check() {
            if eff.self_check == SelfCheckPolicy::FastOnly {
                self.total_sheds += 1;
                return AcquireOutcome::Shed {
                    reason: ShedReason::QueueFull,
                    wait_est_ms: self.estimate_wait_ms(self.waiters.len().max(1)),
                };
            }
            // Worker names can repeat across runs.
            if !req.worker.is_empty() {
                if let Some(idx) = self.waiters.iter().position(|w| {
                    w.priority.is_self_check() && w.run_id == req.run_id && w.worker == req.worker
                }) {
                    let old = self.waiters.remove(idx);
                    self.total_sheds += 1;
                    self.shed_waiters
                        .insert(old.waiter_id, (ShedReason::Superseded, 0));
                    replaced_waiter = Some(old.waiter_id);
                }
            }
            let sc_queued = self
                .waiters
                .iter()
                .filter(|w| w.priority.is_self_check())
                .count();
            if sc_queued >= eff.max_sc_queue {
                self.total_sheds += 1;
                return AcquireOutcome::Shed {
                    reason: ShedReason::QueueFull,
                    wait_est_ms: self.estimate_wait_ms(sc_queued.max(1)),
                };
            }
        }

        // 4. Insert into strict priority queue `(priority, enqueue_seq)`.
        let waiter_id = self.next_waiter_id;
        self.next_waiter_id += 1;
        let enqueue_seq = self.next_enqueue_seq;
        self.next_enqueue_seq += 1;

        let entry = WaiterEntry {
            waiter_id,
            enqueue_seq,
            priority: req.priority,
            cost: req.cost,
            worker: req.worker,
            run_id: req.run_id,
            key: req.key,
            preemptable: req.preemptable,
            pid: req.pid,
        };
        let insert_pos = self
            .waiters
            .binary_search_by_key(&(entry.priority, entry.enqueue_seq), |w| {
                (w.priority, w.enqueue_seq)
            })
            .unwrap_or_else(|pos| pos);
        self.waiters.insert(insert_pos, entry);

        let holder = self
            .active
            .values()
            .next()
            .map(|l| l.worker.clone())
            .unwrap_or_default();
        let position = insert_pos + 1;
        let wait_est_ms = self.estimate_wait_ms(position);

        AcquireOutcome::Queued {
            waiter_id,
            position,
            holder,
            wait_est_ms,
            replaced_waiter,
        }
    }

    /// Poll a queued waiter for promotion or shedding.
    ///
    /// Consumes terminal outcomes (`Granted` / `Shed`) once read.
    pub fn poll_waiter(&mut self, waiter_id: u64) -> WaiterOutcome {
        if let Some((leader_lease_id, exit_code, summary)) =
            self.coalesced_outcomes.remove(&waiter_id)
        {
            return WaiterOutcome::Coalesced {
                leader_lease_id,
                exit_code,
                summary,
            };
        }
        if let Some(&leader_lease_id) = self.coalesced_leader_by_waiter.get(&waiter_id) {
            return WaiterOutcome::WaitingCoalesced { leader_lease_id };
        }
        if let Some((lease_id, capacity)) = self.promoted.remove(&waiter_id) {
            return WaiterOutcome::Granted { lease_id, capacity };
        }
        if let Some((reason, wait_est_ms)) = self.shed_waiters.remove(&waiter_id) {
            return WaiterOutcome::Shed {
                reason,
                wait_est_ms,
            };
        }
        if let Some(pos) = self.waiters.iter().position(|w| w.waiter_id == waiter_id) {
            return WaiterOutcome::StillQueued { position: pos + 1 };
        }
        WaiterOutcome::Shed {
            reason: ShedReason::Superseded,
            wait_est_ms: 0,
        }
    }

    /// Cancel a queued waiter (e.g. client disconnected or timed out while waiting).
    ///
    /// If the waiter was already promoted in the race window before cancellation,
    /// its active lease is immediately released and the next eligible waiter is promoted.
    pub fn cancel_waiter(&mut self, waiter_id: u64) -> Vec<u64> {
        self.shed_waiters.remove(&waiter_id);
        self.coalesced_outcomes.remove(&waiter_id);
        if let Some(leader) = self.coalesced_leader_by_waiter.remove(&waiter_id) {
            if let Some(followers) = self.coalesced_waiters.get_mut(&leader) {
                followers.retain(|&id| id != waiter_id);
                if followers.is_empty() {
                    self.coalesced_waiters.remove(&leader);
                }
            }
            return Vec::new();
        }
        if let Some((lease_id, _)) = self.promoted.remove(&waiter_id) {
            // Followers can attach as soon as the lease is promoted, before the owner polls.
            return self.release(lease_id, None, false).1;
        }
        if let Some(pos) = self.waiters.iter().position(|w| w.waiter_id == waiter_id) {
            self.waiters.remove(pos);
            return self.drain_waiters();
        }
        Vec::new()
    }

    /// Register the child process group ID (`pgid`) for an active lease (`EXEC`).
    pub fn register_pgid(&mut self, lease_id: u64, pgid: u32) -> bool {
        if let Some(lease) = self.active.get_mut(&lease_id) {
            lease.pgid = Some(pgid);
            true
        } else {
            false
        }
    }

    /// Return the registered `pgid` for an active lease, if any.
    pub fn active_pgid(&self, lease_id: u64) -> Option<u32> {
        self.active.get(&lease_id).and_then(|l| l.pgid)
    }

    /// Release an active lease and promote the highest-priority waiters that fit.
    ///
    /// Returns `(released_lease, newly_promoted_waiter_ids)`.
    pub fn release(
        &mut self,
        lease_id: u64,
        wall_ms: Option<u64>,
        reaped: bool,
    ) -> (Option<ActiveLease>, Vec<u64>) {
        self.release_with_result(lease_id, wall_ms, reaped, None)
    }

    /// Release an active lease with an optional leader result `(exit_code, summary)`
    /// broadcast to any singleflight coalesced followers.
    pub fn release_with_result(
        &mut self,
        lease_id: u64,
        wall_ms: Option<u64>,
        reaped: bool,
        outcome: Option<(i32, String)>,
    ) -> (Option<ActiveLease>, Vec<u64>) {
        let removed = self.active.remove(&lease_id);
        if removed.is_some() {
            if reaped {
                self.total_reaps += 1;
            }
            if let Some(ms) = wall_ms {
                self.record_wall_ms(ms);
            }
        }
        if let Some(followers) = self.coalesced_waiters.remove(&lease_id) {
            for wid in followers {
                self.coalesced_leader_by_waiter.remove(&wid);
                if !reaped {
                    if let Some((code, ref summary)) = outcome {
                        self.coalesced_outcomes
                            .insert(wid, (lease_id, code, summary.clone()));
                        continue;
                    }
                }
                self.total_sheds += 1;
                self.shed_waiters.insert(wid, (ShedReason::Superseded, 0));
            }
        }
        let promoted = self.drain_waiters();
        (removed, promoted)
    }

    /// Snapshot current queue state for `STATUS`.
    pub fn status(&self) -> BrokerStatus {
        let eff = self.effective_policy();
        BrokerStatus {
            effective_max_builds: eff.max_builds,
            effective_self_check: eff.self_check,
            effective_max_sc_queue: eff.max_sc_queue,
            used_capacity: self.used_capacity(),
            active_leases: self.active.values().cloned().collect(),
            waiters: self.waiters.clone(),
            run_policies: self.run_policies.clone(),
            total_grants: self.total_grants,
            total_sheds: self.total_sheds,
            total_reaps: self.total_reaps,
            total_coalesced: self.total_coalesced,
            avg_lease_ms: self.avg_lease_ms,
        }
    }

    fn has_active_gate(&self) -> bool {
        self.active.values().any(|lease| lease.priority.is_gate())
    }

    fn can_fit(&self, cost: usize, max_builds: usize) -> bool {
        let used = self.used_capacity();
        // When completely idle, allow a single request even if cost > max_builds so
        // heavy tasks never permanently deadlock when capacity is throttled to 1.
        used == 0 || used.saturating_add(cost) <= max_builds
    }

    fn grant_now(&mut self, req: AcquireRequest) -> u64 {
        let lease_id = self.next_lease_id;
        self.next_lease_id += 1;
        self.total_grants += 1;
        self.active.insert(
            lease_id,
            ActiveLease {
                lease_id,
                priority: req.priority,
                cost: req.cost.max(1),
                worker: req.worker,
                run_id: req.run_id,
                key: req.key,
                preemptable: req.preemptable,
                pid: req.pid,
                pgid: None,
            },
        );
        lease_id
    }

    /// Promote waiters from the head of the priority queue while capacity allows.
    ///
    /// Strictly respects head-of-line priority: if the highest-priority waiter
    /// does not fit yet, lower-priority waiters do not jump ahead of it.
    fn drain_waiters(&mut self) -> Vec<u64> {
        let eff = self.effective_policy();
        let mut newly_promoted = Vec::new();
        while let Some(head) = self.waiters.first() {
            // Gates sort ahead of self-checks and may have just been promoted.
            if head.priority.is_self_check() && self.has_active_gate() {
                break;
            }
            if !self.can_fit(head.cost, eff.max_builds) {
                break;
            }
            let entry = self.waiters.remove(0);
            let lease_id = self.grant_now(AcquireRequest {
                priority: entry.priority,
                cost: entry.cost,
                worker: entry.worker,
                run_id: entry.run_id,
                key: entry.key,
                preemptable: entry.preemptable,
                pid: entry.pid,
            });
            self.promoted
                .insert(entry.waiter_id, (lease_id, eff.max_builds));
            newly_promoted.push(entry.waiter_id);
        }
        newly_promoted
    }

    fn record_wall_ms(&mut self, wall_ms: u64) {
        if self.observed_leases == 0 {
            self.avg_lease_ms = wall_ms;
        } else {
            // EWMA with alpha = 0.3
            self.avg_lease_ms = ((self.avg_lease_ms as f64 * 0.7) + (wall_ms as f64 * 0.3)) as u64;
        }
        self.observed_leases += 1;
    }

    fn estimate_wait_ms(&self, position: usize) -> u64 {
        let cap = self.effective_policy().max_builds.max(1) as u64;
        let waves = (position as u64).div_ceil(cap);
        waves.saturating_mul(self.avg_lease_ms)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(prio: BuildPriority, worker: &str) -> AcquireRequest {
        AcquireRequest::new(prio, worker)
    }

    #[test]
    fn strict_priority_ordering_and_fifo_tiebreak() {
        let mut q = BrokerQueue::new(1);

        // Initial non-gate holder occupies slot 1.
        let AcquireOutcome::Granted {
            lease_id: holder, ..
        } = q.enqueue(req(BuildPriority::Background, "bg-0"))
        else {
            panic!("expected immediate grant");
        };

        // Enqueue in reverse priority order + multiple items in same tier.
        let AcquireOutcome::Queued {
            waiter_id: w_bg, ..
        } = q.enqueue(req(BuildPriority::Background, "bg-1"))
        else {
            panic!("expected queued");
        };
        let AcquireOutcome::Queued {
            waiter_id: w_sc, ..
        } = q.enqueue(req(BuildPriority::SelfCheck, "w-1"))
        else {
            panic!("expected queued");
        };
        let AcquireOutcome::Queued {
            waiter_id: w_rep, ..
        } = q.enqueue(req(BuildPriority::Repair, "rep-1"))
        else {
            panic!("expected queued");
        };
        let AcquireOutcome::Queued {
            waiter_id: w_fast_1,
            ..
        } = q.enqueue(req(BuildPriority::GateFast, "fast-1"))
        else {
            panic!("expected queued");
        };
        let AcquireOutcome::Queued {
            waiter_id: w_fast_2,
            ..
        } = q.enqueue(req(BuildPriority::GateFast, "fast-2"))
        else {
            panic!("expected queued");
        };
        let AcquireOutcome::Queued {
            waiter_id: w_full_1,
            ..
        } = q.enqueue(req(BuildPriority::GateFull, "full-1"))
        else {
            panic!("expected queued");
        };
        let AcquireOutcome::Queued {
            waiter_id: w_full_2,
            ..
        } = q.enqueue(req(BuildPriority::GateFull, "full-2"))
        else {
            panic!("expected queued");
        };

        let expected_order = [w_full_1, w_full_2, w_fast_1, w_fast_2, w_rep, w_sc, w_bg];
        let mut current_lease = holder;
        for expected_waiter in expected_order {
            let (_, promoted) = q.release(current_lease, Some(1000), false);
            assert_eq!(promoted, vec![expected_waiter]);
            match q.poll_waiter(expected_waiter) {
                WaiterOutcome::Granted { lease_id, .. } => current_lease = lease_id,
                other => panic!("expected Granted for {expected_waiter}, got {other:?}"),
            }
        }
        q.release(current_lease, Some(1000), false);
        assert!(q.is_idle());
    }

    #[test]
    fn queued_self_check_waits_for_gates_but_can_share_capacity_with_repair() {
        for priority in [
            BuildPriority::GateFull,
            BuildPriority::GateFast,
            BuildPriority::Repair,
        ] {
            let mut q = BrokerQueue::new(2);
            let mut holder = req(BuildPriority::Background, "holder");
            holder.cost = 2;
            let AcquireOutcome::Granted { lease_id, .. } = q.enqueue(holder) else {
                panic!("expected holder to occupy both slots");
            };
            let AcquireOutcome::Queued {
                waiter_id: check, ..
            } = q.enqueue(req(BuildPriority::SelfCheck, "worker"))
            else {
                panic!("expected queued self-check");
            };
            let AcquireOutcome::Queued {
                waiter_id: first, ..
            } = q.enqueue(req(priority, "first"))
            else {
                panic!("expected queued {priority:?}");
            };

            let (_, promoted) = q.release(lease_id, None, false);
            if priority == BuildPriority::Repair {
                assert_eq!(promoted, vec![first, check]);
                continue;
            }
            assert_eq!(promoted, vec![first]);
            assert_eq!(
                q.poll_waiter(check),
                WaiterOutcome::StillQueued { position: 1 }
            );
            let WaiterOutcome::Granted { lease_id, .. } = q.poll_waiter(first) else {
                panic!("expected promoted {priority:?}");
            };
            assert_eq!(q.release(lease_id, None, false).1, vec![check]);
        }
    }

    #[test]
    fn self_check_per_worker_dedup_and_queue_cap() {
        let mut q = BrokerQueue::with_policy(RunPolicy {
            max_builds: 1,
            self_check: SelfCheckPolicy::Allow,
            max_sc_queue: 2,
        });
        let AcquireOutcome::Granted {
            lease_id: holder, ..
        } = q.enqueue(req(BuildPriority::Repair, "rep"))
        else {
            panic!("expected grant");
        };

        // Worker A and Worker B fill the 2-slot self_check queue.
        let AcquireOutcome::Queued {
            waiter_id: wa1,
            replaced_waiter,
            ..
        } = q.enqueue(req(BuildPriority::SelfCheck, "worker-a"))
        else {
            panic!("expected queued");
        };
        assert_eq!(replaced_waiter, None);

        let AcquireOutcome::Queued { waiter_id: wb1, .. } =
            q.enqueue(req(BuildPriority::SelfCheck, "worker-b"))
        else {
            panic!("expected queued");
        };

        // Worker C exceeds max_sc_queue = 2 -> SHED(QueueFull).
        assert!(matches!(
            q.enqueue(req(BuildPriority::SelfCheck, "worker-c")),
            AcquireOutcome::Shed {
                reason: ShedReason::QueueFull,
                ..
            }
        ));

        // Worker A submits a newer self_check -> replaces wa1 instead of shedding!
        let AcquireOutcome::Queued {
            waiter_id: wa2,
            replaced_waiter,
            ..
        } = q.enqueue(req(BuildPriority::SelfCheck, "worker-a"))
        else {
            panic!("expected worker-a dedup replacement");
        };
        assert_eq!(replaced_waiter, Some(wa1));
        assert_eq!(
            q.poll_waiter(wa1),
            WaiterOutcome::Shed {
                reason: ShedReason::Superseded,
                wait_est_ms: 0
            }
        );

        // Release holder -> wb1 goes first (older seq), then wa2.
        let (_, p1) = q.release(holder, Some(500), false);
        assert_eq!(p1, vec![wb1]);
        let WaiterOutcome::Granted { lease_id: lb, .. } = q.poll_waiter(wb1) else {
            panic!("expected grant");
        };
        let (_, p2) = q.release(lb, Some(500), false);
        assert_eq!(p2, vec![wa2]);
    }

    #[test]
    fn self_check_replacement_is_scoped_to_the_run() {
        let mut q = BrokerQueue::new(1);
        assert!(matches!(
            q.enqueue(req(BuildPriority::Repair, "holder")),
            AcquireOutcome::Granted { .. }
        ));
        let mut check = req(BuildPriority::SelfCheck, "agent-1");
        check.run_id = "first".into();
        let AcquireOutcome::Queued {
            waiter_id: first, ..
        } = q.enqueue(check.clone())
        else {
            panic!("expected first run to queue");
        };
        check.run_id = "second".into();
        let AcquireOutcome::Queued {
            waiter_id: second,
            position: 2,
            replaced_waiter: None,
            ..
        } = q.enqueue(check.clone())
        else {
            panic!("expected second run to queue independently");
        };
        assert!(matches!(
            q.enqueue(check),
            AcquireOutcome::Queued { replaced_waiter: Some(old), .. } if old == second
        ));
        assert_eq!(
            q.poll_waiter(first),
            WaiterOutcome::StillQueued { position: 1 }
        );
        assert!(matches!(
            q.poll_waiter(second),
            WaiterOutcome::Shed {
                reason: ShedReason::Superseded,
                ..
            }
        ));
    }

    #[test]
    fn gate_first_shedding_and_policy_shed() {
        let mut q = BrokerQueue::new(1);

        // GateFull active -> incoming self_check is immediately shed.
        let AcquireOutcome::Granted { lease_id: g1, .. } =
            q.enqueue(req(BuildPriority::GateFull, "gate"))
        else {
            panic!("expected grant");
        };
        assert!(matches!(
            q.enqueue(req(BuildPriority::SelfCheck, "w1")),
            AcquireOutcome::Shed {
                reason: ShedReason::GateWaiting,
                ..
            }
        ));
        q.release(g1, Some(1000), false);

        // Policy Shed rejects self_check even when completely idle.
        q.set_run_policy(
            "run-1",
            RunPolicy {
                max_builds: 1,
                self_check: SelfCheckPolicy::Shed,
                max_sc_queue: 2,
            },
        );
        assert!(matches!(
            q.enqueue(req(BuildPriority::SelfCheck, "w1")),
            AcquireOutcome::Shed {
                reason: ShedReason::BuildSlotReserved,
                ..
            }
        ));
        // Gates still succeed under SelfCheckPolicy::Shed.
        assert!(matches!(
            q.enqueue(req(BuildPriority::GateFast, "gate-fast")),
            AcquireOutcome::Granted { .. }
        ));
    }

    #[test]
    fn multi_run_federated_min_policy_aggregation() {
        let mut q = BrokerQueue::new(1);

        q.set_run_policy(
            "run-a",
            RunPolicy {
                max_builds: 4,
                self_check: SelfCheckPolicy::Allow,
                max_sc_queue: 3,
            },
        );
        assert_eq!(q.effective_policy().max_builds, 4);
        assert_eq!(q.effective_policy().self_check, SelfCheckPolicy::Allow);
        assert_eq!(q.effective_policy().max_sc_queue, 3);

        // Run B joins with tighter constraints -> federated min/strictest wins.
        q.set_run_policy(
            "run-b",
            RunPolicy {
                max_builds: 1,
                self_check: SelfCheckPolicy::Shed,
                max_sc_queue: 1,
            },
        );
        assert_eq!(q.effective_policy().max_builds, 1);
        assert_eq!(q.effective_policy().self_check, SelfCheckPolicy::Shed);
        assert_eq!(q.effective_policy().max_sc_queue, 1);

        // While run-b holds capacity=1, enqueue two gates -> second queues.
        let AcquireOutcome::Granted { lease_id: l1, .. } =
            q.enqueue(req(BuildPriority::GateFull, "g1"))
        else {
            panic!("expected grant");
        };
        let AcquireOutcome::Queued { waiter_id: w2, .. } =
            q.enqueue(req(BuildPriority::GateFast, "g2"))
        else {
            panic!("expected queued");
        };

        // Run B disconnects -> capacity relaxes back to 4 and w2 is immediately promoted!
        let promoted = q.drop_run_policy("run-b");
        assert_eq!(q.effective_policy().max_builds, 4);
        assert_eq!(q.effective_policy().self_check, SelfCheckPolicy::Allow);
        assert_eq!(promoted, vec![w2]);
        assert!(matches!(
            q.poll_waiter(w2),
            WaiterOutcome::Granted { capacity: 4, .. }
        ));
        q.release(l1, None, false);
    }

    #[test]
    fn policy_tightening_to_shed_evicts_queued_self_checks() {
        let mut q = BrokerQueue::new(1);
        let AcquireOutcome::Granted { lease_id: l1, .. } =
            q.enqueue(req(BuildPriority::Repair, "rep"))
        else {
            panic!("expected grant");
        };
        let AcquireOutcome::Queued {
            waiter_id: w_sc, ..
        } = q.enqueue(req(BuildPriority::SelfCheck, "w1"))
        else {
            panic!("expected queued");
        };
        let AcquireOutcome::Queued {
            waiter_id: w_rep, ..
        } = q.enqueue(req(BuildPriority::Repair, "rep2"))
        else {
            panic!("expected queued");
        };

        q.set_run_policy(
            "run-1",
            RunPolicy {
                max_builds: 1,
                self_check: SelfCheckPolicy::Shed,
                max_sc_queue: 0,
            },
        );
        assert!(matches!(
            q.poll_waiter(w_sc),
            WaiterOutcome::Shed {
                reason: ShedReason::BuildSlotReserved,
                ..
            }
        ));
        assert!(matches!(
            q.poll_waiter(w_rep),
            WaiterOutcome::StillQueued { position: 1 }
        ));
        q.release(l1, None, false);
    }

    #[test]
    fn cancel_promoted_waiter_immediately_reclaims_capacity() {
        let mut q = BrokerQueue::new(1);
        let AcquireOutcome::Granted { lease_id: l1, .. } =
            q.enqueue(req(BuildPriority::Repair, "r1"))
        else {
            panic!("expected grant");
        };
        let AcquireOutcome::Queued { waiter_id: w1, .. } =
            q.enqueue(req(BuildPriority::GateFull, "g1"))
        else {
            panic!("expected queued");
        };
        let AcquireOutcome::Queued { waiter_id: w2, .. } =
            q.enqueue(req(BuildPriority::GateFast, "g2"))
        else {
            panic!("expected queued");
        };

        // Release l1 promotes w1; before w1 polls, w1 disconnects and cancels -> w2 gets promoted!
        let (_, promoted1) = q.release(l1, None, false);
        assert_eq!(promoted1, vec![w1]);
        let promoted2 = q.cancel_waiter(w1);
        assert_eq!(promoted2, vec![w2]);
        assert!(matches!(q.poll_waiter(w2), WaiterOutcome::Granted { .. }));
    }

    #[test]
    fn cancel_promoted_leader_sheds_coalesced_followers() {
        let mut q = BrokerQueue::new(1);
        let AcquireOutcome::Granted { lease_id, .. } =
            q.enqueue(req(BuildPriority::Repair, "busy"))
        else {
            panic!("expected initial grant");
        };
        let mut gate = req(BuildPriority::GateFull, "leader");
        gate.key = Some("tree:cargo test".into());
        let AcquireOutcome::Queued {
            waiter_id: leader, ..
        } = q.enqueue(gate.clone())
        else {
            panic!("expected queued leader");
        };
        assert_eq!(q.release(lease_id, None, false).1, vec![leader]);

        gate.worker = "duplicate".into();
        let AcquireOutcome::Coalesced {
            waiter_id: follower,
            ..
        } = q.enqueue(gate)
        else {
            panic!("expected coalesced follower");
        };
        q.cancel_waiter(leader);
        assert_eq!(q.used_capacity(), 0);
        assert_eq!(q.status().total_sheds, 1);
        assert!(matches!(
            q.poll_waiter(follower),
            WaiterOutcome::Shed {
                reason: ShedReason::Superseded,
                ..
            }
        ));
        assert!(q.is_idle());
    }

    #[test]
    fn fast_only_self_check_grants_when_idle_and_sheds_when_busy() {
        let mut q = BrokerQueue::with_policy(RunPolicy {
            max_builds: 1,
            self_check: SelfCheckPolicy::FastOnly,
            max_sc_queue: 2,
        });
        let AcquireOutcome::Granted { lease_id: l1, .. } =
            q.enqueue(req(BuildPriority::SelfCheck, "w1"))
        else {
            panic!("expected immediate grant when idle");
        };
        assert!(matches!(
            q.enqueue(req(BuildPriority::SelfCheck, "w2")),
            AcquireOutcome::Shed {
                reason: ShedReason::QueueFull,
                ..
            }
        ));
        q.release(l1, Some(100), false);
    }

    #[test]
    fn pgid_registration_and_status_snapshot() {
        let mut q = BrokerQueue::new(2);
        let AcquireOutcome::Granted { lease_id: l1, .. } =
            q.enqueue(req(BuildPriority::GateFull, "gate"))
        else {
            panic!("expected grant");
        };
        assert_eq!(q.active_pgid(l1), None);
        assert!(q.register_pgid(l1, 4242));
        assert_eq!(q.active_pgid(l1), Some(4242));

        let snap = q.status();
        assert_eq!(snap.effective_max_builds, 2);
        assert_eq!(snap.used_capacity, 1);
        assert_eq!(snap.active_leases.len(), 1);
        assert_eq!(snap.active_leases[0].pgid, Some(4242));

        let (removed, _) = q.release(l1, Some(2500), true);
        assert_eq!(removed.unwrap().pgid, Some(4242));
        let snap2 = q.status();
        assert_eq!(snap2.total_reaps, 1);
        assert_eq!(snap2.avg_lease_ms, 2500);
    }

    #[test]
    fn singleflight_skips_other_runs_and_lower_priority_leaders() {
        let mut q = BrokerQueue::new(4);
        let keyed = |priority, run: &str| {
            let mut request = req(priority, "build");
            request.run_id = run.to_owned();
            request.key = Some("same-key".to_owned());
            request
        };
        for (priority, run) in [
            (BuildPriority::SelfCheck, "a"),
            (BuildPriority::GateFast, "a"),
            (BuildPriority::GateFull, "b"),
        ] {
            assert!(matches!(
                q.enqueue(keyed(priority, run)),
                AcquireOutcome::Granted { .. }
            ));
        }
        let gate = keyed(BuildPriority::GateFull, "a");
        let AcquireOutcome::Granted { lease_id, .. } = q.enqueue(gate.clone()) else {
            panic!("a full gate needs its own result");
        };
        assert_eq!(q.status().total_coalesced, 0);
        assert!(matches!(
            q.enqueue(gate),
            AcquireOutcome::Coalesced { leader_lease_id, .. } if leader_lease_id == lease_id
        ));
    }

    #[test]
    fn singleflight_coalesces_duplicate_in_flight_keys_and_broadcasts_result() {
        let mut q = BrokerQueue::new(2);
        let mut r1 = req(BuildPriority::GateFull, "g1");
        r1.key = Some("tree123:cargo test".to_owned());
        let AcquireOutcome::Granted { lease_id: l1, .. } = q.enqueue(r1) else {
            panic!("expected initial grant");
        };

        let mut r2 = req(BuildPriority::SelfCheck, "w2");
        r2.key = Some("tree123:cargo test".to_owned());
        let AcquireOutcome::Coalesced {
            waiter_id: f1,
            leader_lease_id,
        } = q.enqueue(r2)
        else {
            panic!("expected coalesced follower");
        };
        assert_eq!(leader_lease_id, l1);
        assert!(matches!(
            q.poll_waiter(f1),
            WaiterOutcome::WaitingCoalesced { leader_lease_id: id } if id == l1
        ));

        q.release_with_result(l1, Some(300), false, Some((0, "passed".to_owned())));
        assert_eq!(
            q.poll_waiter(f1),
            WaiterOutcome::Coalesced {
                leader_lease_id: l1,
                exit_code: 0,
                summary: "passed".to_owned(),
            }
        );
        assert_eq!(q.status().total_coalesced, 1);
    }
}
