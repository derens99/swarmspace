//! Continuous WAL-style group-commit gate trains (`GateTrain` + `TrainIsolator`)
//! and tiered `fast-tip` -> `verified-watermark` verification (`WatermarkState` +
//! `WatermarkScheduler` + `FullEvictor`).

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::gate_cache::GateCache;
use crate::hedge::Racer;
use crate::intent::extract_diagnostic;
use crate::process::{git, git_command};
use crate::protect::ProtectMode;
use crate::semantic::SsiMode;
use crate::test_manifest::TestOutcome;
use crate::train::{
    AssembledSubset, GateCheckResult, GateTrain, InitialTrainFailure, RejectionReason, TrainConfig,
    TrainDeparture, TrainIsolator, TrainRider,
};
use crate::union::{union_with_stats, unmerged, UnionMode};
use crate::watermark::{
    FullEvictor, NextGateAction, SchedulerSnapshot, UnverifiedEntry, WatermarkScheduler,
    WatermarkState,
};

use super::gate::{test, AcceptSel, Gate, GateOutcome, GateTier};
use super::integrate::repair_tests;
use super::integrity::IntegrityState;
use super::report::{record, record_row};
use super::scheduler::{
    hold_failure_for_sibling, maybe_incremental_publish, LoopState, MutRunRef, SharedRunRef,
};
use super::state::{LandRequest, Outcome, WorkerTiming};
use super::submission::submission_changed_files;
use super::workspace::{adopt, contain, fetch_submission, publish_tip, reset};

struct TrainRepair {
    diagnostic: String,
    elapsed: Duration,
}

enum SingletonFailure {
    Guard(&'static str),
    Tests,
    Infrastructure,
}

impl SingletonFailure {
    fn classify(outcome: &GateOutcome, guard: Option<&'static str>) -> Self {
        if let Some(kind) = guard {
            return Self::Guard(kind);
        }
        let code = if outcome.accept_failed.is_empty() {
            outcome.exit_code
        } else {
            outcome.accept_failure_code
        };
        match code {
            // Exclude timeout(1) and shell errors (124-127), signals, and
            // a gate that dirtied the checkout despite exiting successfully.
            Some(1..=123) => Self::Tests,
            _ => Self::Infrastructure,
        }
    }
}

pub(super) struct StagedRiderMeta {
    pub task: usize,
    pub worker_id: String,
    pub workspace: PathBuf,
    pub timing: WorkerTiming,
    pub ready: Instant,
    pub commit: String,
    /// Original base commit this rider started from (for SSI snapshot checks).
    pub initial_base: String,
    pub files: Vec<String>,
    pub racer: Racer,
    pub reply: Option<mpsc::Sender<String>>,
    /// Present throughout the one solo retry, including its final verdict.
    repair: Option<TrainRepair>,
    /// Set once the rider has its verdict (accepted, rejected or already
    /// applied). A rider that is not settled when its train ends is either
    /// put back in the queue or, if the train broke, rejected with the reason.
    pub settled: bool,
    /// Set when the rider has already been given its one more ride after it
    /// could not be applied on top of riders that may not land.
    conflict_retry: bool,
}

/// Active gate-train and tiered-watermark controller owned by the scheduler loop.
pub(super) struct TrainRuntime {
    pub train: GateTrain,
    pub tiered: bool,
    pub watermark: WatermarkState,
    pub wm_scheduler: WatermarkScheduler,
    riders: HashMap<String, StagedRiderMeta>,
    staging_empty_since: Instant,
    rider_seq: u64,
    gate_log_seq: u64,
    /// The note about a fast gate that ran no test is printed once a run.
    noted_untested_fast_gate: bool,
    /// Tasks whose landed work full verification removed from the branch
    /// again, until the event loop takes them ([`Self::take_quarantined`]).
    quarantined_tasks: Vec<usize>,
}

impl TrainRuntime {
    pub(super) fn new(shared: SharedRunRef<'_>, base: &str) -> Self {
        let fast_cmd = shared.options.effective_fast_test();
        let tiered = fast_cmd.is_some();
        let configured_max = shared.options.effective_max_train_size();
        let timings = shared.options.swarm_config.as_ref().filter(|config| {
            if crate::calibrate::stale_timings(&config.calibration) {
                eprintln!("swarm: ignoring stale gate timings (stale_after_days = {}). Run swarm calibrate to refresh them.", config.calibration.stale_after_days);
                false
            } else {
                true
            }
        });
        let observed = shared.gate_telemetry.snapshot().0;
        let initial_gate_s = derive_initial_gate_s(timings, tiered, observed);
        let train_cfg = TrainConfig {
            configured_max,
            initial_gate_s,
            ..TrainConfig::default()
        };
        let wm_scheduler = watermark_scheduler_for(timings, observed);
        let watermark = WatermarkState::new(
            base.to_owned(),
            Some(shared.paths.directory.join("watermark.tsv")),
        );
        // Initialize refs in objects.git.
        let _ = git(
            &shared.integration.objects_repo,
            &["update-ref", "refs/swarm/fast-tip", base],
        );
        let _ = git(
            &shared.integration.objects_repo,
            &["update-ref", "refs/swarm/verified-watermark", base],
        );
        Self {
            train: GateTrain::new(train_cfg),
            tiered,
            watermark,
            wm_scheduler,
            riders: HashMap::new(),
            staging_empty_since: Instant::now(),
            rider_seq: 0,
            gate_log_seq: 0,
            noted_untested_fast_gate: false,
            quarantined_tasks: Vec::new(),
        }
    }

    /// The tasks whose fast-verified work full verification has removed from
    /// the branch since the last call. They are no longer landed: the caller
    /// tells the dependency scheduler, so nothing new starts on top of them.
    pub(super) fn take_quarantined(&mut self) -> Vec<usize> {
        std::mem::take(&mut self.quarantined_tasks)
    }

    pub(super) fn has_pending_work(&self) -> bool {
        !self.train.is_staging_empty()
            || !self.riders.is_empty()
            || (self.tiered && self.watermark.unverified_count() > 0)
    }

    /// True while a submission of `task` is staged on, or riding, a train.
    pub(super) fn has_rider_for(&self, task: usize) -> bool {
        self.riders.values().any(|meta| meta.task == task)
    }

    pub(super) fn awaiting_verification(&self, task: usize) -> bool {
        self.watermark
            .unverified_entries()
            .iter()
            .any(|entry| task_of_worker_id(&entry.task_id, usize::MAX) == Some(task))
    }

    /// Abort any parked `.swarm/land` riders when the run is stopped.
    pub(super) fn abort_parked_riders(&mut self) {
        for (_, mut meta) in self.riders.drain() {
            if let Some(reply) = meta.reply.take() {
                let _ = reply.send("error".to_owned());
            }
        }
    }

    /// Enqueue a completed worker submission onto the staging queue.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn enqueue_submission(
        &mut self,
        shared: SharedRunRef<'_>,
        task: usize,
        workspace: PathBuf,
        timing: WorkerTiming,
        ready: Instant,
        commit: String,
        racer: Racer,
    ) -> io::Result<()> {
        let _ = fetch_submission(&shared.integration.objects_repo, &workspace);
        let initial_base = git(
            &shared.integration.objects_repo,
            &["rev-parse", &format!("{commit}~1")],
        )
        .unwrap_or_default();
        let files = submission_changed_files(&workspace, &commit).unwrap_or_default();
        self.rider_seq += 1;
        let rider_key = format!("agent-{}-s{}", task + 1, self.rider_seq);
        let worker_id = format!("agent-{}", task + 1);
        let rider = TrainRider::new(rider_key.clone(), commit.clone(), files.clone());
        self.riders.insert(
            rider_key,
            StagedRiderMeta {
                task,
                worker_id,
                workspace,
                timing,
                ready,
                commit,
                initial_base,
                files,
                racer,
                reply: None,
                repair: None,
                settled: false,
                conflict_retry: false,
            },
        );
        self.train.enqueue(rider, Instant::now());
        Ok(())
    }

    /// Enqueue a `.swarm/land` request onto the staging queue.
    pub(super) fn enqueue_land_request(
        &mut self,
        shared: SharedRunRef<'_>,
        mut_run: &MutRunRef<'_>,
        request: LandRequest,
    ) -> io::Result<()> {
        let task_path = Path::new(&shared.options.tasks[request.task]);
        let Some((worker_base, candidate)) = super::submission::prepare_land_request(
            &request.workspace,
            task_path,
            &shared.integration.objects_repo,
            &shared.integration.path,
            mut_run.tip,
            shared.ctx,
            &request.reply,
        ) else {
            return Ok(());
        };
        let files = submission_changed_files(&request.workspace, &candidate).unwrap_or_default();
        let recorded_init = super::workspace::initial_base(&request.workspace);
        let initial_base = if recorded_init.is_empty() {
            worker_base
        } else {
            recorded_init
        };

        self.rider_seq += 1;
        let rider_key = format!("agent-{}-l{}", request.task + 1, self.rider_seq);
        let worker_id = format!("agent-{}", request.task + 1);
        let rider = TrainRider::land_request(rider_key.clone(), candidate.clone(), files.clone());
        self.riders.insert(
            rider_key,
            StagedRiderMeta {
                task: request.task,
                worker_id,
                workspace: request.workspace,
                timing: request.timing,
                ready: Instant::now(),
                commit: candidate,
                initial_base,
                files,
                racer: request.racer,
                reply: Some(request.reply),
                repair: None,
                settled: false,
                conflict_retry: false,
            },
        );
        self.train.enqueue(rider, Instant::now());
        Ok(())
    }

    /// Advance the train and watermark state machines by one tick.
    /// When `draining` is `true`, forces departure of all staged riders and
    /// verifies any remaining unverified commits up to `verified-watermark`.
    pub(super) fn tick(
        &mut self,
        shared: SharedRunRef<'_>,
        mut_run: &mut MutRunRef<'_>,
        ls: &mut LoopState,
        integrity: &mut IntegrityState<'_>,
        draining: bool,
    ) -> io::Result<()> {
        if shared.ctx.stopped() {
            self.abort_parked_riders();
            return Ok(());
        }
        if !self.train.is_staging_empty() {
            self.staging_empty_since = Instant::now();
        }

        let active_workers = if draining { 0 } else { ls.active_workers };
        let now = Instant::now();

        if self.tiered {
            let snap = SchedulerSnapshot {
                is_bisecting: self.watermark.is_bisecting(),
                unverified_count: self.watermark.unverified_count(),
                watermark_lag: self.watermark.watermark_lag(now_unix()),
                staging_len: self.train.staging_len(),
                active_workers,
                staging_idle_for: self.staging_empty_since.elapsed(),
            };
            match self.wm_scheduler.next_action(&snap) {
                NextGateAction::FastTrain => {
                    if let Some(dep) = self.train.try_depart(active_workers, now) {
                        self.run_departure(shared, mut_run, ls, integrity, dep, GateTier::Fast)?;
                    }
                }
                NextGateAction::FullMandatory
                | NextGateAction::FullIdleFlush
                | NextGateAction::FullBisect => {
                    if self.watermark.unverified_count() > 0 {
                        self.run_full_watermark_verify(shared, mut_run, integrity)?;
                    }
                }
                NextGateAction::Idle => {
                    if draining {
                        if let Some(dep) = self.train.try_depart(0, now) {
                            self.run_departure(
                                shared,
                                mut_run,
                                ls,
                                integrity,
                                dep,
                                GateTier::Fast,
                            )?;
                        } else if self.watermark.unverified_count() > 0 {
                            self.run_full_watermark_verify(shared, mut_run, integrity)?;
                        }
                    }
                }
            }
        } else if let Some(dep) = self.train.try_depart(active_workers, now) {
            self.run_departure(shared, mut_run, ls, integrity, dep, GateTier::Train)?;
        }

        Ok(())
    }

    fn run_departure(
        &mut self,
        shared: SharedRunRef<'_>,
        mut_run: &mut MutRunRef<'_>,
        ls: &mut LoopState,
        integrity: &mut IntegrityState<'_>,
        mut departure: TrainDeparture,
        tier: GateTier,
    ) -> io::Result<()> {
        // A combined manifest cannot attribute a missing test to one rider.
        // Repairs also need a solo full gate, on the latest accepted tip.
        let solo_position = departure.riders.iter().position(|rider| {
            self.riders.get(&rider.id).is_some_and(|meta| {
                meta.repair.is_some() || integrity.has_test_waiver(&meta.worker_id)
            })
        });
        let (keep, solo_full) = train_cut(departure.riders.len(), solo_position);
        if keep < departure.riders.len() {
            let deferred = departure.riders.split_off(keep);
            self.train.requeue_front(deferred, Instant::now());
        }
        let tier = if solo_full {
            if self.watermark.unverified_count() > 0 {
                self.run_full_watermark_verify(shared, mut_run, integrity)?;
                if shared.ctx.stopped() {
                    self.abort_parked_riders();
                    return Ok(());
                }
            }
            GateTier::Full
        } else {
            tier
        };
        let train_id = departure.train_id;
        let rider_ids: Vec<String> = departure.riders.iter().map(|r| r.id.clone()).collect();
        shared.event_log.train_event(
            train_id,
            "depart",
            &rider_ids,
            &format!("tier={}", tier.as_delegated().as_str()),
        );

        let mut metas: Vec<StagedRiderMeta> = Vec::with_capacity(departure.riders.len());
        let mut active_riders: Vec<TrainRider> = Vec::with_capacity(departure.riders.len());
        // A hedged task can have two submissions waiting, its primary's and
        // its rescue's. Only one may land, and that is not known before the
        // gate has run, so they never ride together: the later one waits for
        // the next train, where it is dropped if the first landed.
        let tasks: Vec<Option<usize>> = departure
            .riders
            .iter()
            .map(|rider| self.riders.get(&rider.id).map(|meta| meta.task))
            .collect();
        let mut siblings: Vec<TrainRider> = Vec::new();
        for (position, rider) in departure.riders.into_iter().enumerate() {
            if !first_rider_of_its_task(&tasks, position) {
                siblings.push(rider);
                continue;
            }
            if let Some(meta) = self.riders.remove(&rider.id) {
                if ls.landed_tasks.contains(&meta.task) {
                    if let Some(reply) = meta.reply {
                        let _ = reply.send("done".to_owned());
                    }
                    continue;
                }
                active_riders.push(rider);
                metas.push(meta);
            }
        }
        self.train.requeue_front(siblings, Instant::now());
        if active_riders.is_empty() {
            let _ = self.train.enter_committing();
            let _ = self.train.complete_train(None, false, Instant::now());
            return Ok(());
        }

        let active_ids: Vec<_> = active_riders
            .iter()
            .map(|rider| rider.id.as_str())
            .collect();
        record(
            mut_run.report,
            &format!(
                "# train\t{train_id}\triders={}\t{}",
                active_ids.len(),
                active_ids.join(",")
            ),
        )?;
        let base_tip = mut_run.tip.clone();
        let mut requeue: Vec<usize> = Vec::new();
        let outcome = self.run_train(
            shared,
            mut_run,
            ls,
            integrity,
            train_id,
            &rider_ids,
            &active_riders,
            &mut metas,
            &base_tip,
            tier,
            solo_full,
            &mut requeue,
        );
        if let Err(error) = outcome {
            if *mut_run.tip != base_tip || shared.ctx.stopped() {
                // Part of the train is already on the branch (or the run is
                // stopping): there is no clean state to go back to.
                return Err(error);
            }
            // The queue could not verify this train at all: a broken test
            // command (one that moves HEAD, say), a Git failure, a full disk.
            // Nothing landed, so the failure is this train's alone. Its
            // riders are rejected with the reason and the run goes on.
            for meta in metas.iter_mut().filter(|meta| !meta.settled) {
                contain(
                    &shared.integration.path,
                    &base_tip,
                    &meta.workspace,
                    &error,
                    shared.ctx,
                );
                self.reject_rider(shared, mut_run, ls, meta, "integration_error", "error", "")?;
            }
            // A test command may have left HEAD on a branch.
            let _ = git(
                &shared.integration.path,
                &["checkout", "--quiet", "--force", "--detach", &base_tip],
            );
            let _ = reset(&shared.integration.path, &base_tip, shared.ctx);
            shared.event_log.train_event(
                train_id,
                "failed",
                &rider_ids,
                &error.to_string().replace(['\n', '\t'], " "),
            );
            self.train.abort_train(Instant::now());
            return Ok(());
        }
        // Keep both pending repairs and survivors of a co-rider eviction
        // visible to the dependency scheduler, in their original order.
        if !requeue.is_empty() {
            let settled: Vec<bool> = metas.iter().map(|meta| meta.settled).collect();
            let requeue = riders_to_requeue(requeue, &settled);
            let mut again = Vec::with_capacity(requeue.len());
            for (idx, meta) in metas.into_iter().enumerate() {
                if requeue.contains(&idx) {
                    let rider = active_riders[idx].clone();
                    self.riders.insert(rider.id.clone(), meta);
                    again.push(rider);
                }
            }
            self.train.requeue_front(again, Instant::now());
            if self.train.state() == crate::train::TrainState::Idle
                || self.train.state() == crate::train::TrainState::Coalescing
            {
                // Depart again at once: these riders have waited already.
                self.train.abort_train(Instant::now());
            }
        }
        Ok(())
    }

    /// Assemble, gate, verify and land (or isolate) one departed train. Any
    /// rider index pushed to `requeue` is put back at the front of the queue.
    #[allow(clippy::too_many_arguments)]
    fn run_train(
        &mut self,
        shared: SharedRunRef<'_>,
        mut_run: &mut MutRunRef<'_>,
        ls: &mut LoopState,
        integrity: &mut IntegrityState<'_>,
        train_id: u64,
        rider_ids: &[String],
        active_riders: &[TrainRider],
        metas: &mut [StagedRiderMeta],
        base_tip: &str,
        tier: GateTier,
        solo_full: bool,
        requeue: &mut Vec<usize>,
    ) -> io::Result<()> {
        let base_tip = base_tip.to_owned();
        let tree = shared.integration.path.as_path();
        let all_indices: Vec<usize> = (0..active_riders.len()).collect();
        let merge_started = Instant::now();
        let mut structural_merges = 0usize;
        let (mut assembled, mut per_idx_commits, stacked_conflicts) = assemble_riders(
            shared,
            &base_tip,
            metas,
            &all_indices,
            &mut structural_merges,
        )?;
        mut_run.metrics.structural_merges += structural_merges;
        let merge_elapsed = merge_started.elapsed();

        // A rider that cannot be applied to the tip itself is rejected. One
        // that only failed on top of the riders ahead of it conflicts with
        // work that has not landed and may never land: it rides the next
        // train, against whatever the tip is by then.
        for &c_idx in &assembled.conflict_indices {
            if rides_again_after_conflict(
                stacked_conflicts.contains(&c_idx),
                metas[c_idx].reply.is_some(),
                metas[c_idx].conflict_retry,
            ) {
                metas[c_idx].conflict_retry = true;
                requeue.push(c_idx);
                continue;
            }
            self.reject_rider(
                shared,
                mut_run,
                ls,
                &mut metas[c_idx],
                "conflict",
                "moved",
                "",
            )?;
        }

        let train_accept: Vec<usize> = assembled
            .applied_indices
            .iter()
            .map(|&i| metas[i].task)
            .collect();

        // Symbol-level SSI check across assembled train riders (against prior
        // landings AND earlier co-riders in the same train).
        let mut ssi_force_full = false;
        let mut ssi_notes: Vec<String> = Vec::new();
        if !per_idx_commits.is_empty() && integrity.ssi_mode().is_enabled() {
            let ssi_inputs: Vec<(usize, String, &str, &Path, &str)> = per_idx_commits
                .iter()
                .map(|(idx, sha)| {
                    let m = &metas[*idx];
                    (
                        *idx,
                        sha.clone(),
                        m.worker_id.as_str(),
                        m.workspace.as_path(),
                        m.initial_base.as_str(),
                    )
                })
                .collect();
            let ssi_hazards = integrity.check_train_ssi(tree, &base_tip, &ssi_inputs);
            if !ssi_hazards.is_empty() {
                if integrity.ssi_mode() == SsiMode::Strict {
                    reset(tree, &base_tip, shared.ctx)?;
                    for (idx, hazard) in &ssi_hazards {
                        if metas[*idx].reply.is_some() {
                            integrity.acknowledge_ssi_tip(&metas[*idx].workspace);
                        }
                        if shared.options.repair
                            && metas[*idx].reply.is_none()
                            && metas[*idx].repair.is_none()
                        {
                            metas[*idx].repair = Some(TrainRepair {
                                diagnostic: hazard.summary.clone(),
                                elapsed: Duration::ZERO,
                            });
                            requeue.push(*idx);
                        } else {
                            self.reject_for_guard(
                                shared,
                                mut_run,
                                ls,
                                &mut metas[*idx],
                                "ssi",
                                &hazard.summary,
                            )?;
                        }
                    }
                    requeue.extend(
                        assembled
                            .applied_indices
                            .iter()
                            .copied()
                            .filter(|&idx| !metas[idx].settled),
                    );
                    shared.event_log.train_event(
                        train_id,
                        "ssi_evicted",
                        rider_ids,
                        &format!("hazards={} requeued={}", ssi_hazards.len(), requeue.len()),
                    );
                    let _ = self.train.enter_isolating();
                    let _ = self.train.complete_train(None, true, Instant::now());
                    return Ok(());
                }
                ssi_force_full = true;
                ssi_notes.extend(ssi_hazards.into_iter().map(|(_, h)| h.summary));
            }
        }

        let effective_tier = if ssi_force_full { GateTier::Full } else { tier };
        let train_gate = Gate {
            tip: Some(&base_tip),
            tier: effective_tier,
            affected: !solo_full && !ssi_force_full && shared.gate.affected,
            accept_tasks: AcceptSel::Many(&train_accept),
            force_full: shared.gate.force_full || ssi_force_full,
            ..shared.gate
        };
        if per_idx_commits.is_empty() && !train_gate.has_acceptance() {
            for &idx in &assembled.applied_indices {
                self.record_already_applied(mut_run, ls, &mut metas[idx])?;
            }
            let _ = reset(tree, &base_tip, shared.ctx);
            let _ = self.train.enter_committing();
            let _ = self.train.complete_train(None, false, Instant::now());
            return Ok(());
        }

        // Reassemble first: isolation may have landed peers since this rider
        // failed. Keep the original submission for the protection checks.
        let meta = &mut metas[0];
        if let Some(repair) = &mut meta.repair {
            let mut policy = shared.submission_policy(meta.task, train_gate);
            policy.adaptive_paths = super::plan::assignment_paths(ls, meta.task);
            let mut outcome = Outcome::new("tests_failed");
            let fixed = repair_tests(
                tree,
                &meta.workspace,
                &base_tip,
                (&meta.commit, &assembled.head),
                &policy,
                &repair.diagnostic,
                &mut outcome,
                shared.ctx,
            )?;
            repair.elapsed = outcome.repair;
            let Some(fixed) = fixed else {
                reset(tree, &base_tip, shared.ctx)?;
                let label = if shared.ctx.stopped() {
                    "interrupted"
                } else if outcome.protected {
                    "protected"
                } else {
                    "tests_failed"
                };
                self.reject_rider(shared, mut_run, ls, meta, label, label, "")?;
                shared.event_log.train_event(
                    train_id,
                    "failed",
                    rider_ids,
                    &format!("repair: {label}"),
                );
                self.train.abort_train(Instant::now());
                return Ok(());
            };
            adopt(tree, &meta.workspace, &fixed, shared.ctx)?;
            meta.files = submission_changed_files(&meta.workspace, &fixed)?;
            assembled.tree_hash = GateCache::git_tree_hash(tree, &fixed)?;
            assembled.head.clone_from(&fixed);
            per_idx_commits = vec![(0, fixed)];
        }

        let _ = self.train.enter_gating();
        shared.integration.sync_commit_to_objects(&assembled.head)?;
        let gate_started = Instant::now();
        self.gate_log_seq += 1;
        let log_path = if meta.repair.is_some() {
            meta.workspace.join("test-after-repair.log")
        } else {
            shared
                .paths
                .directory
                .join(format!("train-{train_id}-{}.log", self.gate_log_seq))
        };
        let gate_outcome = test(tree, &assembled.head, train_gate, &log_path, shared.ctx)?;
        let gate_elapsed = gate_started.elapsed();
        if shared.ctx.stopped() && !gate_outcome.passed {
            return Ok(());
        }

        if !self.noted_untested_fast_gate
            && fast_gate_ran_no_test(
                effective_tier,
                &gate_outcome,
                integrity.reports_test_names(),
            )
        {
            self.noted_untested_fast_gate = true;
            eprintln!(
                "swarm: the fast test command passed for train {train_id} without running a test. The full test command still verifies these changes before they are published."
            );
        }

        let mut integrity_err: Option<(&'static str, String)> = None;
        if gate_outcome.passed {
            let label = if solo_full {
                metas[0].worker_id.clone()
            } else {
                format!("train-{train_id}")
            };
            if let Err(rej) = integrity.verify_identity(
                tree,
                &label,
                &base_tip,
                &assembled.head,
                Some(&gate_outcome),
            )? {
                integrity_err = Some(rej);
            }
        }

        if gate_outcome.passed && integrity_err.is_none() {
            // The gate ran once for the whole train, but the protection
            // guards judge one change: each rider's own diff against the
            // tree it was applied onto. A rider that breaks one is evicted
            // alone, like a rider that fails the gate; the others ride again
            // without it, because the tree that was tested contained it.
            let violations =
                verify_chain(shared, integrity, metas, &per_idx_commits, &gate_outcome)?;
            if shared.ctx.stopped() {
                return Ok(());
            }
            if !violations.is_empty() {
                reset(tree, &base_tip, shared.ctx)?;
                for (idx, kind, detail) in &violations {
                    if matches!(*kind, "mutation" | "interaction")
                        && shared.options.repair
                        && metas[*idx].reply.is_none()
                        && metas[*idx].repair.is_none()
                    {
                        metas[*idx].repair = Some(TrainRepair {
                            diagnostic: detail.clone(),
                            elapsed: Duration::ZERO,
                        });
                        requeue.push(*idx);
                    } else {
                        self.reject_for_guard(shared, mut_run, ls, &mut metas[*idx], kind, detail)?;
                    }
                }
                requeue.extend(
                    assembled
                        .applied_indices
                        .iter()
                        .copied()
                        .filter(|&idx| !metas[idx].settled),
                );
                shared.event_log.train_event(
                    train_id,
                    "evicted",
                    rider_ids,
                    &format!("rejected={} requeued={}", violations.len(), requeue.len()),
                );
                let _ = self.train.enter_isolating();
                let _ = self
                    .train
                    .complete_train(Some(gate_elapsed), true, Instant::now());
                return Ok(());
            }
        }

        if gate_outcome.passed && integrity_err.is_none() {
            let _ = self.train.enter_committing();
            reset(tree, &assembled.head, shared.ctx)?;
            let mut prev_commit = base_tip.clone();
            let test_share = gate_elapsed.div_f64(assembled.applied_indices.len().max(1) as f64);
            let full_verified =
                !self.tiered || effective_tier == GateTier::Full || gate_outcome.escalated_to_full;
            for &idx in &assembled.applied_indices {
                let Some((_, commit_sha)) = per_idx_commits.iter().find(|(i, _)| *i == idx) else {
                    self.record_already_applied(mut_run, ls, &mut metas[idx])?;
                    continue;
                };
                self.accept_rider(
                    shared,
                    mut_run,
                    ls,
                    integrity,
                    &mut metas[idx],
                    &prev_commit,
                    commit_sha,
                    train_id,
                    merge_elapsed,
                    gate_elapsed,
                    test_share,
                    &gate_outcome,
                    tier,
                )?;
                prev_commit.clone_from(commit_sha);
            }

            if *mut_run.tip != assembled.head {
                return Err(io::Error::other(
                    "train rider chain does not match the tested head",
                ));
            }
            mut_run.tips.push(mut_run.tip.clone());
            if full_verified {
                mut_run.verified_watermark.clone_from(mut_run.tip);
                if self.tiered {
                    self.watermark.record_full_land(mut_run.tip)?;
                }
                let _ = git(
                    &shared.integration.objects_repo,
                    &["update-ref", "refs/swarm/verified-watermark", mut_run.tip],
                );
            }
            publish_tip(&shared.paths.tip_file, mut_run.tip)?;
            let _ = git(
                &shared.integration.objects_repo,
                &["update-ref", "refs/swarm/fast-tip", mut_run.tip],
            );

            confirm_landings(metas);
            if full_verified {
                maybe_incremental_publish(shared, mut_run);
            }
            update_gate_slot_meta(
                shared.integration.slot_dir.as_deref(),
                mut_run.tip,
                full_verified.then_some(mut_run.tip.as_str()),
            );

            shared.event_log.train_event(
                train_id,
                "committed",
                rider_ids,
                &format!(
                    "landed={} elapsed_s={:.3}",
                    assembled.applied_indices.len(),
                    gate_elapsed.as_secs_f64()
                ),
            );
            let _ = self
                .train
                .complete_train(Some(gate_elapsed), false, Instant::now());
            return Ok(());
        }

        // Train failed (gate failure or test-identity violation) -> isolate culprits!
        let _ = self.train.enter_isolating();
        reset(tree, &base_tip, shared.ctx)?;
        let mut fail_log = if let Some((_, ref detail)) = integrity_err {
            detail.clone()
        } else {
            crate::worker_git::read_text_no_follow(&log_path).unwrap_or_default()
        };
        if !ssi_notes.is_empty() {
            fail_log = format!("{}\n\n{fail_log}", ssi_notes.join("\n"));
        }
        let failing_test_files = failing_files_from_outcome(&gate_outcome);
        shared.event_log.train_event(
            train_id,
            "isolating",
            rider_ids,
            &format!("applied={}", assembled.applied_indices.len()),
        );

        // Subset of riders that actually applied cleanly in the failing train.
        let applied_orig_indices = assembled.applied_indices.clone();
        let sub_riders: Vec<TrainRider> = applied_orig_indices
            .iter()
            .map(|&i| active_riders[i].clone())
            .collect();
        let sub_metas_indices = applied_orig_indices.clone();
        let sub_tasks: Vec<usize> = sub_metas_indices.iter().map(|&i| metas[i].task).collect();
        let parent_cone = crate::train::canonical_cone(active_riders, &applied_orig_indices);
        let initial = InitialTrainFailure {
            tree_hash: assembled.tree_hash.clone(),
            parent_cone,
            log: fail_log.clone(),
            failing_test_files,
        };

        let mut landed_commits: HashMap<usize, String> = HashMap::new();
        let mut last_manifest: Option<crate::test_manifest::TestManifest> = None;
        // Attribute only the verdict on the singleton that was rejected.
        // A solo train is already isolated, so its gate callback never runs.
        let mut failures = HashMap::new();
        if sub_riders.len() == 1 {
            failures.insert(
                0,
                SingletonFailure::classify(&gate_outcome, integrity_err.map(|r| r.0)),
            );
        }
        let gate_log_seq = &mut self.gate_log_seq;

        // Isolation indices are relative to the applied riders. Task IDs
        // need not be consecutive or match the order the workers finished.
        let failed_riders = |failed: &[usize]| {
            sub_tasks
                .iter()
                .enumerate()
                .filter_map(|(idx, task)| failed.contains(task).then_some(idx))
                .collect()
        };
        let gates_before_isolation = shared.ctx.gates();
        let isolation = TrainIsolator::isolate_with_acceptance(
            &base_tip,
            &sub_riders,
            &initial,
            failed_riders(&gate_outcome.accept_failed),
            |sub_tip, subset| {
                let orig_subset: Vec<usize> =
                    subset.iter().map(|&si| sub_metas_indices[si]).collect();
                let mut iso_structural = 0usize;
                let (asm, per_idx, _) =
                    assemble_riders(shared, sub_tip, metas, &orig_subset, &mut iso_structural)?;
                let mut mapped_applied = Vec::new();
                let mut mapped_conflicts = Vec::new();
                for (local_pos, &si) in subset.iter().enumerate() {
                    let orig = orig_subset[local_pos];
                    if asm.applied_indices.contains(&orig) {
                        mapped_applied.push(si);
                        if let Some((_, sha)) = per_idx.iter().find(|(o, _)| *o == orig) {
                            landed_commits.insert(si, sha.clone());
                        } else {
                            landed_commits.remove(&si);
                        }
                    } else if asm.conflict_indices.contains(&orig) {
                        mapped_conflicts.push(si);
                    }
                }
                Ok(AssembledSubset {
                    head: asm.head,
                    tree_hash: asm.tree_hash,
                    applied_indices: mapped_applied,
                    conflict_indices: mapped_conflicts,
                })
            },
            // The gate callback uses the subset's actual test selection and
            // reruns acceptance and identity checks for cached test verdicts.
            None,
            |asm, _cone| {
                *gate_log_seq += 1;
                let sub_log = shared
                    .paths
                    .directory
                    .join(format!("train-{train_id}-iso-{}.log", *gate_log_seq));
                shared.integration.sync_commit_to_objects(&asm.head)?;
                let sub_accept: Vec<usize> = asm
                    .applied_indices
                    .iter()
                    .filter_map(|&si| sub_tasks.get(si).copied())
                    .collect();
                let sub_gate = Gate {
                    tip: Some(&base_tip),
                    tier: effective_tier,
                    accept_tasks: AcceptSel::Many(&sub_accept),
                    force_full: shared.gate.force_full || ssi_force_full,
                    ..shared.gate
                };
                let mut outcome = test(tree, &asm.head, sub_gate, &sub_log, shared.ctx)?;
                if shared.ctx.stopped() {
                    return Err(io::Error::new(
                        io::ErrorKind::Interrupted,
                        "train isolation interrupted",
                    ));
                }
                let mut passed = outcome.passed;
                let mut log = crate::worker_git::read_text_no_follow(&sub_log).unwrap_or_default();
                let failing_files = failing_files_from_outcome(&outcome);
                let mut guard = None;
                if passed {
                    let sub_label = format!("train-{train_id}-iso");
                    if let Err((kind, detail)) = integrity.verify_identity(
                        tree,
                        &sub_label,
                        &base_tip,
                        &asm.head,
                        Some(&outcome),
                    )? {
                        passed = false;
                        log = detail;
                        guard = Some(kind);
                    } else {
                        last_manifest = outcome.manifest.take();
                    }
                }
                if !passed {
                    if let [si] = asm.applied_indices.as_slice() {
                        failures.insert(*si, SingletonFailure::classify(&outcome, guard));
                    }
                }
                Ok((
                    GateCheckResult {
                        passed,
                        log,
                        failing_test_files: failing_files,
                    },
                    failed_riders(&outcome.accept_failed),
                    outcome.cache_hit,
                ))
            },
        );
        let isolation = match isolation {
            Err(error) if error.kind() == io::ErrorKind::Interrupted && shared.ctx.stopped() => {
                return Ok(());
            }
            result => result?,
        };
        if shared.ctx.stopped() {
            return Ok(());
        }

        let total_gate_elapsed = gate_started.elapsed();
        let synthetic_outcome = GateOutcome {
            passed: true,
            exit_code: Some(0),
            elapsed: total_gate_elapsed,
            cache_hit: false,
            tier,
            escalated_to_full: false,
            narrowed: tier == GateTier::Fast,
            changed_files: Vec::new(),
            manifest: last_manifest,
            flaky: Vec::new(),
            accept_failed: Vec::new(),
            accept_failure_code: None,
            note: String::new(),
        };

        // The riders that survived isolation passed the gate together; each
        // must still pass the per-change guards on its own diff.
        let mut guard_rejected: Vec<usize> = Vec::new();
        {
            let landed_chain: Vec<(usize, String)> = isolation
                .landed
                .iter()
                .filter_map(|si| {
                    landed_commits
                        .get(si)
                        .map(|sha| (sub_metas_indices[*si], sha.clone()))
                })
                .collect();
            let violations =
                verify_chain(shared, integrity, metas, &landed_chain, &synthetic_outcome)?;
            if shared.ctx.stopped() {
                return Ok(());
            }
            for (idx, kind, detail) in &violations {
                if matches!(*kind, "mutation" | "interaction")
                    && shared.options.repair
                    && metas[*idx].reply.is_none()
                    && metas[*idx].repair.is_none()
                {
                    metas[*idx].repair = Some(TrainRepair {
                        diagnostic: detail.clone(),
                        elapsed: Duration::ZERO,
                    });
                    requeue.push(*idx);
                    guard_rejected.push(*idx);
                } else {
                    self.reject_for_guard(shared, mut_run, ls, &mut metas[*idx], kind, detail)?;
                    guard_rejected.push(*idx);
                }
            }
        }
        if !guard_rejected.is_empty() {
            // The surviving tree contains an evicted change: land nothing
            // from it and let the other survivors ride again.
            reset(tree, &base_tip, shared.ctx)?;
            for si in &isolation.landed {
                let orig = sub_metas_indices[*si];
                if !metas[orig].settled {
                    requeue.push(orig);
                }
            }
        } else {
            reset(tree, &isolation.final_tip, shared.ctx)?;
            let iso_test_share = total_gate_elapsed.div_f64(isolation.landed.len().max(1) as f64);

            let mut prev_commit = base_tip.clone();
            for si in &isolation.landed {
                let orig = sub_metas_indices[*si];
                let Some(commit_sha) = landed_commits.get(si) else {
                    self.record_already_applied(mut_run, ls, &mut metas[orig])?;
                    continue;
                };
                let rider_parent = git(tree, &["rev-parse", &format!("{commit_sha}~1")])
                    .unwrap_or_else(|_| prev_commit.clone());
                self.accept_rider(
                    shared,
                    mut_run,
                    ls,
                    integrity,
                    &mut metas[orig],
                    &rider_parent,
                    commit_sha,
                    train_id,
                    merge_elapsed,
                    total_gate_elapsed,
                    iso_test_share,
                    &synthetic_outcome,
                    tier,
                )?;
                prev_commit.clone_from(commit_sha);
            }
            if *mut_run.tip != isolation.final_tip {
                return Err(io::Error::other(
                    "isolated rider chain does not match the tested head",
                ));
            }
            if isolation.final_tip != base_tip {
                mut_run.tips.push(mut_run.tip.clone());
                if !self.tiered {
                    mut_run.verified_watermark.clone_from(mut_run.tip);
                }
                publish_tip(&shared.paths.tip_file, mut_run.tip)?;
                let _ = git(
                    &shared.integration.objects_repo,
                    &["update-ref", "refs/swarm/fast-tip", mut_run.tip],
                );
                if !self.tiered {
                    let _ = git(
                        &shared.integration.objects_repo,
                        &["update-ref", "refs/swarm/verified-watermark", mut_run.tip],
                    );
                }
                confirm_landings(metas);
                if !self.tiered {
                    maybe_incremental_publish(shared, mut_run);
                }
                update_gate_slot_meta(
                    shared.integration.slot_dir.as_deref(),
                    mut_run.tip,
                    (!self.tiered).then_some(mut_run.tip.as_str()),
                );
            }
        }

        let mut repairs = 0;
        let mut conflict_retries = 0;
        for rej in &isolation.rejected {
            let orig = sub_metas_indices[rej.index];
            let meta = &mut metas[orig];
            let (label, reply_msg) = match &rej.reason {
                // Every rider here applied in the train that failed. One that
                // no longer applies was built on a co-rider that isolation
                // took out or tried later: it rides again on the real tip.
                RejectionReason::Conflict
                    if rides_again_after_conflict(
                        true,
                        meta.reply.is_some(),
                        meta.conflict_retry,
                    ) =>
                {
                    meta.conflict_retry = true;
                    requeue.push(orig);
                    conflict_retries += 1;
                    continue;
                }
                RejectionReason::Conflict => ("conflict", "moved".to_owned()),
                RejectionReason::GateFailed { log, .. } => match failures.get(&rej.index) {
                    Some(SingletonFailure::Guard(kind)) => {
                        self.reject_for_guard(shared, mut_run, ls, meta, kind, log)?;
                        continue;
                    }
                    Some(SingletonFailure::Tests)
                        if shared.options.repair
                            && meta.reply.is_none()
                            && meta.repair.is_none() =>
                    {
                        meta.repair = Some(TrainRepair {
                            diagnostic: extract_diagnostic(log, 3000),
                            elapsed: Duration::ZERO,
                        });
                        requeue.push(orig);
                        repairs += 1;
                        continue;
                    }
                    _ => ("tests_failed", format!("tests\n{log}")),
                },
            };
            self.reject_rider(shared, mut_run, ls, meta, label, &reply_msg, "")?;
        }

        shared.event_log.train_event(
            train_id,
            "isolated",
            rider_ids,
            &format!(
                "landed={} rejected={} gate_runs={} cache_hits={} repairs={repairs}",
                if guard_rejected.is_empty() {
                    isolation.landed.len()
                } else {
                    0
                },
                isolation.rejected.len() - repairs - conflict_retries + guard_rejected.len(),
                shared.ctx.gates() - gates_before_isolation,
                isolation.cache_hits,
            ),
        );
        let _ = self
            .train
            .complete_train(Some(gate_elapsed), true, Instant::now());
        Ok(())
    }

    /// Run `verify_full` on `refs/swarm/fast-tip`; on pass advance
    /// `refs/swarm/verified-watermark`, on fail run `FullEvictor` and quarantine culprits.
    fn run_full_watermark_verify(
        &mut self,
        shared: SharedRunRef<'_>,
        mut_run: &mut MutRunRef<'_>,
        integrity: &mut IntegrityState<'_>,
    ) -> io::Result<()> {
        let target = self.watermark.fast_tip().to_owned();
        let prev_wm = self.watermark.verified_watermark().to_owned();
        if target == prev_wm {
            return Ok(());
        }
        self.watermark.begin_full_verify(&target);
        shared.event_log.watermark_event(
            "full_verify_start",
            &target,
            &prev_wm,
            self.watermark.unverified_count(),
            "",
        );

        let tree = shared.integration.path.as_path();
        reset(tree, &target, shared.ctx)?;
        self.gate_log_seq += 1;
        let log_path = shared
            .paths
            .directory
            .join(format!("watermark-full-{}.log", self.gate_log_seq));
        let full_gate = Gate {
            tip: Some(&prev_wm),
            tier: GateTier::Full,
            ..shared.gate
        };
        let outcome = test(tree, &target, full_gate, &log_path, shared.ctx)?;
        if shared.ctx.stopped() {
            return Ok(());
        }

        let mut identity_failed = false;
        let mut identity_detail = String::new();
        if outcome.passed {
            if let Err((_, detail)) = integrity.verify_identity(
                tree,
                "watermark-full",
                &prev_wm,
                &target,
                Some(&outcome),
            )? {
                identity_failed = true;
                identity_detail = detail;
            }
        }

        if outcome.passed && !identity_failed {
            mut_run.verified_watermark.clone_from(&target);
            self.watermark.advance_watermark(&target)?;
            shared.integration.sync_commit_to_objects(&target)?;
            let _ = git(
                &shared.integration.objects_repo,
                &["update-ref", "refs/swarm/verified-watermark", &target],
            );
            update_gate_slot_meta(
                shared.integration.slot_dir.as_deref(),
                &target,
                Some(&target),
            );
            integrity.ratchet_manifest(outcome.manifest.as_ref());
            shared.event_log.watermark_event(
                "watermark_advanced",
                self.watermark.fast_tip(),
                self.watermark.verified_watermark(),
                self.watermark.unverified_count(),
                &format!("elapsed_s={:.3}", outcome.elapsed.as_secs_f64()),
            );
            maybe_incremental_publish(shared, mut_run);
            return Ok(());
        }

        if shared.ctx.stopped() {
            return Ok(());
        }

        // Full gate failed -> pause fast trains and run FullEvictor!
        self.watermark.begin_full_bisect(&target);
        self.train.set_paused(true);
        shared.event_log.watermark_event(
            "full_bisect_start",
            &target,
            &prev_wm,
            self.watermark.unverified_count(),
            "",
        );

        let suspect_window = self.watermark.unverified_up_to(&target);
        let tail = self.watermark.unverified_after(&target);
        let fail_tree = GateCache::git_tree_hash(tree, &target)?;
        let fail_log = if identity_failed {
            identity_detail
        } else {
            fs::read_to_string(&log_path).unwrap_or_default()
        };
        let failing_test_files = failing_files_from_outcome(&outcome);

        let evictor = FullEvictor {
            objects_git: &shared.integration.objects_repo,
            worktree: tree,
            union_mode: shared.union_mode,
            // Cache test outcomes inside the callback so each subset goes
            // through identity verification before it can land.
            cache: shared.gate.cache,
            full_cmd: shared.gate.script,
            full_cone: "",
            ctx: shared.ctx,
        };

        let gate_log_seq = &mut self.gate_log_seq;
        let eviction = evictor.evict_with_subset_gate(
            &prev_wm,
            &suspect_window,
            &tail,
            &fail_tree,
            &fail_log,
            &failing_test_files,
            |wt, assembled, cache| {
                let head = &assembled.head;
                let applied = &assembled.applied_indices;
                *gate_log_seq += 1;
                let ev_log = shared
                    .paths
                    .directory
                    .join(format!("watermark-evict-{}.log", *gate_log_seq));
                // A fast check may have depended on work that is now evicted.
                let tasks = applied
                    .iter()
                    .map(|&index| {
                        let id = &suspect_window[index].task_id;
                        id.strip_prefix("agent-")
                            .and_then(|n| n.parse::<usize>().ok())
                            .and_then(|n| n.checked_sub(1))
                            .filter(|&task| task < shared.task_count)
                            .ok_or_else(|| io::Error::other(format!("invalid watermark task {id}")))
                    })
                    .collect::<io::Result<Vec<_>>>()?;
                let ev_gate = Gate {
                    cache,
                    tip: Some(&prev_wm),
                    tier: GateTier::Full,
                    accept_tasks: AcceptSel::Many(&tasks),
                    ..shared.gate
                };
                let res = test(wt, head, ev_gate, &ev_log, shared.ctx)?;
                if shared.ctx.stopped() {
                    return Err(io::Error::new(
                        io::ErrorKind::Interrupted,
                        "watermark eviction interrupted",
                    ));
                }
                let mut passed = res.passed;
                let mut log = crate::worker_git::read_text_no_follow(&ev_log).unwrap_or_default();
                let fail_files = failing_files_from_outcome(&res);
                if passed {
                    if let Err((_, detail)) = integrity.verify_identity(
                        wt,
                        "watermark-evict",
                        &prev_wm,
                        head,
                        Some(&res),
                    )? {
                        passed = false;
                        log = detail;
                    }
                }
                Ok((
                    GateCheckResult {
                        passed,
                        log,
                        failing_test_files: fail_files,
                    },
                    res.cache_hit,
                ))
            },
        );
        let eviction = match eviction {
            Err(error) if error.kind() == io::ErrorKind::Interrupted && shared.ctx.stopped() => {
                return Ok(());
            }
            result => result?,
        };

        mut_run
            .verified_watermark
            .clone_from(&eviction.new_watermark);
        mut_run.tip.clone_from(&eviction.new_fast_tip);
        self.watermark.apply_eviction_outcome(&eviction)?;
        mut_run.tips.push(mut_run.tip.clone());
        shared
            .integration
            .sync_commit_to_objects(&eviction.new_watermark)?;
        shared
            .integration
            .sync_commit_to_objects(&eviction.new_fast_tip)?;
        publish_tip(&shared.paths.tip_file, mut_run.tip)?;
        update_gate_slot_meta(
            shared.integration.slot_dir.as_deref(),
            &eviction.new_fast_tip,
            Some(&eviction.new_watermark),
        );

        for entry in eviction
            .kept_in_watermark
            .iter()
            .chain(&eviction.replayed_tail)
        {
            record(
                mut_run.report,
                &format!("# replayed\t{}\t{}", entry.task_id, entry.commit),
            )?;
        }
        for q in &eviction.quarantined {
            let still_landed = eviction
                .kept_in_watermark
                .iter()
                .chain(&eviction.replayed_tail)
                .any(|entry| entry.task_id == q.entry.task_id);
            if let Some(task) = task_of_worker_id(&q.entry.task_id, shared.task_count)
                .filter(|task| !still_landed && !self.quarantined_tasks.contains(task))
            {
                self.quarantined_tasks.push(task);
            }
            mut_run.metrics.landed = mut_run.metrics.landed.saturating_sub(1);
            mut_run.metrics.rejected += 1;
            record(
                mut_run.report,
                &format!(
                    "# quarantined\t{}\t{}\t{}\t{}",
                    q.entry.task_id, q.quarantine_ref, q.reason, q.entry.commit
                ),
            )?;
            shared
                .event_log
                .block_rejected(&q.entry.task_id, "quarantined", &q.quarantine_ref);
        }
        shared.event_log.watermark_event(
            "evicted",
            &eviction.new_fast_tip,
            &eviction.new_watermark,
            eviction.replayed_tail.len(),
            &format!(
                "kept={} quarantined={}",
                eviction.kept_in_watermark.len(),
                eviction.quarantined.len()
            ),
        );
        self.train.set_paused(false);
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn accept_rider(
        &mut self,
        shared: SharedRunRef<'_>,
        mut_run: &mut MutRunRef<'_>,
        ls: &mut LoopState,
        integrity: &mut IntegrityState<'_>,
        meta: &mut StagedRiderMeta,
        old_tip: &str,
        commit_sha: &str,
        train_id: u64,
        merge_elapsed: Duration,
        gate_elapsed: Duration,
        test_share: Duration,
        gate_outcome: &GateOutcome,
        tier: GateTier,
    ) -> io::Result<()> {
        let is_land = meta.reply.is_some();
        let resolution = if is_land {
            "train+land"
        } else if meta.repair.is_some() {
            mut_run.metrics.repaired += 1;
            "train+repair"
        } else {
            "train"
        };
        let files_override = (!meta.files.is_empty()).then_some(meta.files.as_slice());
        let task_path = Path::new(&shared.options.tasks[meta.task]);
        if mut_run.tip.as_str() != old_tip {
            return Err(io::Error::other(format!(
                "unexpected parent for train rider {}",
                meta.worker_id
            )));
        }
        if !integrity.commit_accepted_change(
            shared.integration,
            mut_run.tip,
            &meta.worker_id,
            task_path,
            commit_sha,
            ls.races
                .get(&meta.task)
                .map(|race| (race.as_ref(), meta.racer)),
            gate_outcome.manifest.as_ref(),
            resolution,
            files_override,
            meta.timing.agent.as_secs_f64(),
            test_share.as_secs_f64(),
        )? {
            return Err(io::Error::other(format!(
                "train includes losing hedge for {}",
                meta.worker_id
            )));
        }
        if is_land {
            ls.self_landers.insert(meta.workspace.clone());
            mut_run.metrics.self_landed += 1;
            mut_run.metrics.submitted += 1;
        }
        ls.landed_tasks.insert(meta.task);
        ls.satisfied.insert(meta.task);
        ls.held_racer_failures.remove(&meta.task);

        meta.settled = true;
        if self.tiered
            && (tier == GateTier::Fast || gate_outcome.tier == GateTier::Fast)
            && !gate_outcome.escalated_to_full
        {
            let entry = UnverifiedEntry {
                commit: commit_sha.to_owned(),
                orig_submission: meta.commit.clone(),
                task_id: meta.worker_id.clone(),
                files: meta.files.clone(),
                train_id,
                landed_at_unix: now_unix(),
            };
            self.watermark.record_fast_land(entry)?;
            shared.event_log.watermark_event(
                "fast_land",
                self.watermark.fast_tip(),
                self.watermark.verified_watermark(),
                self.watermark.unverified_count(),
                &meta.worker_id,
            );
        }

        let queued = meta.ready.elapsed().as_secs_f64();
        mut_run.metrics.landed += 1;
        mut_run.metrics.agent_total += meta.timing.agent.as_secs_f64();
        mut_run.metrics.queue_max = mut_run.metrics.queue_max.max(queued);

        let mut outcome = Outcome::new("accepted");
        outcome.commit = commit_sha.to_owned();
        outcome.resolution = resolution;
        outcome.merge = merge_elapsed;
        outcome.test = gate_elapsed;
        if let Some(repair) = &meta.repair {
            outcome.repair = repair.elapsed;
        }
        record_row(
            mut_run.report,
            &meta.workspace,
            &meta.timing,
            queued,
            &outcome,
        )?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn reject_rider(
        &mut self,
        shared: SharedRunRef<'_>,
        mut_run: &mut MutRunRef<'_>,
        ls: &mut LoopState,
        meta: &mut StagedRiderMeta,
        label: &'static str,
        reply_msg: &str,
        detail: &str,
    ) -> io::Result<()> {
        meta.settled = true;
        if let Some(reply) = meta.reply.take() {
            let _ = reply.send(reply_msg.to_owned());
            return Ok(());
        }
        if shared.options.restore_failed_edits && label == "tests_failed" {
            let _ = fetch_submission(&shared.integration.objects_repo, &meta.workspace);
            super::submission::save_failed_candidate(
                &shared.integration.objects_repo,
                meta.task,
                &meta.commit,
            );
        }
        let queued = meta.ready.elapsed().as_secs_f64();
        let conflicted = label == "conflict";
        let mut outcome = Outcome::new(label);
        outcome.conflicted = conflicted;
        outcome.commit = meta.commit.clone();
        if let Some(repair) = &meta.repair {
            outcome.repair = repair.elapsed;
        }
        if hold_failure_for_sibling(
            ls.hedged_tasks.contains(&meta.task),
            ls.alive[meta.task] > 0 || self.has_rider_for(meta.task),
            label,
        ) {
            // The other racer of this hedged task may still land it. The
            // rejection counts only if the task ends without landing.
            ls.held_racer_failures.insert(
                meta.task,
                (
                    meta.workspace.clone(),
                    WorkerTiming {
                        checkout: meta.timing.checkout,
                        agent: meta.timing.agent,
                    },
                    outcome,
                    queued,
                ),
            );
            return Ok(());
        }
        // The last racer of the task: its row stands for the task.
        ls.held_racer_failures.remove(&meta.task);
        mut_run.metrics.agent_total += meta.timing.agent.as_secs_f64();
        mut_run.metrics.queue_max = mut_run.metrics.queue_max.max(queued);
        mut_run.metrics.conflicts += usize::from(conflicted);
        mut_run.metrics.rejected += 1;
        shared
            .event_log
            .block_rejected(&meta.worker_id, label, detail);
        record_row(
            mut_run.report,
            &meta.workspace,
            &meta.timing,
            queued,
            &outcome,
        )?;
        if !detail.is_empty() {
            let agent = meta
                .workspace
                .file_name()
                .unwrap_or_default()
                .to_string_lossy();
            let detail = detail.trim_end().replace(['\n', '\r', '\t'], " ");
            record(
                mut_run.report,
                &format!("# task_final\t{agent}\t{label}\t{}\t{detail}", meta.commit),
            )?;
        }
        Ok(())
    }

    /// Reject a rider that broke a per-change guard, the way serial landing
    /// labels it.
    fn reject_for_guard(
        &mut self,
        shared: SharedRunRef<'_>,
        mut_run: &mut MutRunRef<'_>,
        ls: &mut LoopState,
        meta: &mut StagedRiderMeta,
        kind: &str,
        detail: &str,
    ) -> io::Result<()> {
        let label = match kind {
            "protected" => "protected",
            _ => "tests_failed",
        };
        let _ = crate::worker_git::write_no_follow(
            &meta.workspace.join("integrity.log"),
            format!("{kind}\n{detail}"),
        );
        self.reject_rider(
            shared,
            mut_run,
            ls,
            meta,
            label,
            &format!("{kind}\n{detail}"),
            detail,
        )
    }

    fn record_already_applied(
        &mut self,
        mut_run: &mut MutRunRef<'_>,
        ls: &mut LoopState,
        meta: &mut StagedRiderMeta,
    ) -> io::Result<()> {
        meta.settled = true;
        if let Some(reply) = meta.reply.take() {
            let _ = reply.send("empty".to_owned());
            return Ok(());
        }
        ls.satisfied.insert(meta.task);
        ls.held_racer_failures.remove(&meta.task);
        let queued = meta.ready.elapsed().as_secs_f64();
        mut_run.metrics.agent_total += meta.timing.agent.as_secs_f64();
        record_row(
            mut_run.report,
            &meta.workspace,
            &meta.timing,
            queued,
            &Outcome::new("already_applied"),
        )
    }
}

#[allow(clippy::type_complexity)]
fn assemble_riders(
    shared: SharedRunRef<'_>,
    base_tip: &str,
    metas: &[StagedRiderMeta],
    subset: &[usize],
    structural_merges: &mut usize,
) -> io::Result<(AssembledSubset, Vec<(usize, String)>, Vec<usize>)> {
    let tree = shared.integration.path.as_path();
    let ctx = shared.ctx;
    reset(tree, base_tip, ctx)?;
    let mut head = base_tip.to_owned();
    let mut applied_indices = Vec::new();
    let mut conflict_indices = Vec::new();
    // The conflicts that happened on top of other riders, not on `base_tip`.
    let mut stacked_conflicts = Vec::new();
    let mut per_idx = Vec::new();

    for &idx in subset {
        let meta = &metas[idx];
        let _ = fetch_submission(tree, &meta.workspace);
        let merged = git_command(tree)
            .args(["cherry-pick", "--no-commit", &meta.commit])
            .output()?;
        if !merged.status.success() {
            let open = unmerged(tree)?;
            if open.is_empty() {
                reset(tree, &head, ctx)?;
                conflict_indices.push(idx);
                if head != base_tip {
                    stacked_conflicts.push(idx);
                }
                continue;
            }
            let (remaining, stats) =
                union_with_stats(tree, &meta.workspace, open, shared.union_mode)?;
            if shared.union_mode == UnionMode::Structural && stats.resolved_hunks() > 0 {
                *structural_merges += 1;
                shared.event_log.structural_merge(
                    &meta.worker_id,
                    stats.resolved_hunks(),
                    stats.append_hunks,
                    stats.import_hunks,
                    stats.delimited_list_hunks,
                    stats.kv_hunks,
                    stats.remaining_conflicts,
                );
            }
            if !remaining.is_empty() {
                reset(tree, &head, ctx)?;
                conflict_indices.push(idx);
                if head != base_tip {
                    stacked_conflicts.push(idx);
                }
                continue;
            }
        }
        if git(tree, &["write-tree"])? == git(tree, &["rev-parse", &format!("{head}^{{tree}}")])? {
            reset(tree, &head, ctx)?;
            // Keep duplicate riders in verification and isolation. A peer
            // may have supplied the same patch and later fail its own check.
            applied_indices.push(idx);
            continue;
        }
        git(
            tree,
            &["commit", "--quiet", "--no-verify", "-C", &meta.commit],
        )?;
        head = git(tree, &["rev-parse", "HEAD"])?;
        // Keep objects_repo synced when tree is a standalone persistent slot.
        let _ = git(tree, &["update-ref", "refs/swarm/train-head", &head]);
        let _ = git_command(&shared.integration.objects_repo)
            .args([
                "fetch",
                "--no-tags",
                "--no-write-fetch-head",
                "--no-auto-maintenance",
                "--",
            ])
            .arg(crate::worker_git::fetch_source(tree))
            .arg("refs/swarm/train-head")
            .output();
        applied_indices.push(idx);
        per_idx.push((idx, head.clone()));
    }

    let tree_hash = GateCache::git_tree_hash(tree, &head)?;
    Ok((
        AssembledSubset {
            head,
            tree_hash,
            applied_indices,
            conflict_indices,
        },
        per_idx,
        stacked_conflicts,
    ))
}

/// Run every configured per-change guard on each rider of an assembled chain:
/// the rider's own commit against its parent in the chain, which is the tree
/// it was applied onto. Returns `(rider index, guard, detail)` per violation.
fn verify_chain(
    shared: SharedRunRef<'_>,
    integrity: &mut IntegrityState<'_>,
    metas: &[StagedRiderMeta],
    chain: &[(usize, String)],
    gate_outcome: &GateOutcome,
) -> io::Result<Vec<(usize, &'static str, String)>> {
    let coverage = integrity.begin_chain(chain.len());
    let result = verify_chain_riders(shared, integrity, metas, chain, gate_outcome, &coverage);
    integrity.end_chain(coverage);
    result
}

fn verify_chain_riders(
    shared: SharedRunRef<'_>,
    integrity: &mut IntegrityState<'_>,
    metas: &[StagedRiderMeta],
    chain: &[(usize, String)],
    gate_outcome: &GateOutcome,
    coverage: &Option<crate::protect::CoverageLedger>,
) -> io::Result<Vec<(usize, &'static str, String)>> {
    let tree = shared.integration.path.as_path();
    let mut violations = Vec::new();
    for (idx, commit) in chain {
        if shared.ctx.stopped() {
            break;
        }
        let meta = &metas[*idx];
        let parent = git(tree, &["rev-parse", &format!("{commit}~1")])?;
        // Coverage reads the checkout.
        reset(tree, commit, shared.ctx)?;
        // The same inputs as the serial paths: a `.swarm/land` rider is
        // judged like `land()`, a finished worker's submission like
        // `integrate()`.
        let is_land = meta.reply.is_some();
        let protect_origin = (!is_land
            && (shared.options.protect_mode == ProtectMode::Lines || meta.repair.is_some()))
        .then_some(meta.commit.as_str());
        match integrity.verify_candidate(
            tree,
            &meta.workspace,
            &meta.worker_id,
            &parent,
            commit,
            protect_origin,
            Some(gate_outcome),
            shared.warm_manager,
            shared.ctx,
        )? {
            Err((kind, detail)) => violations.push((*idx, kind, detail)),
            Ok(()) => integrity.chain_rider_passed(
                coverage,
                tree,
                &meta.worker_id,
                &parent,
                commit,
                shared.ctx,
            ),
        }
    }
    Ok(violations)
}

fn failing_files_from_outcome(outcome: &GateOutcome) -> Vec<String> {
    let Some(ref manifest) = outcome.manifest else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for rec in manifest.entries.values() {
        if rec.outcome == TestOutcome::Failed {
            if let Some(ref hint) = rec.file_hint {
                if !out.contains(hint) {
                    out.push(hint.clone());
                }
            }
        }
    }
    out
}

fn derive_initial_gate_s(
    swarm_config: Option<&crate::config::SwarmConfig>,
    tiered: bool,
    observed_gate_s: Option<f64>,
) -> Option<f64> {
    let from_cfg = swarm_config.and_then(|c| {
        let warm = c.calibration.warm_s;
        let s = if tiered {
            match c.calibration.fast_warm_s {
                // Guard against degenerate 0-target fast calibration probes on heavy repos
                // (e.g. fast_warm_s=1.26s when warm_s=261.94s would falsely collapse
                // W_coalesce to 0ms on the first train).
                Some(fast) if fast > 0.0 && !(fast < 5.0 && warm >= 60.0) => fast,
                _ => warm,
            }
        } else {
            warm
        };
        (s.is_finite() && s > 0.0).then_some(s)
    });
    from_cfg.or_else(|| observed_gate_s.filter(|&s| s.is_finite() && s > 0.0))
}

/// True when a fast gate passed and named no test, in a run whose baseline
/// did name its tests: the fast command selected nothing to run.
fn fast_gate_ran_no_test(
    tier: GateTier,
    outcome: &GateOutcome,
    baseline_named_tests: bool,
) -> bool {
    baseline_named_tests
        && tier == GateTier::Fast
        && outcome.passed
        && !outcome.escalated_to_full
        && outcome
            .manifest
            .as_ref()
            .is_none_or(crate::test_manifest::TestManifest::is_empty)
}

/// The fast/full arbiter for this run: bounds from the calibrated gate times
/// when `swarm.toml` has them, otherwise the defaults with the idle wait set
/// from the gate time seen so far (the baseline run).
fn watermark_scheduler_for(
    swarm_config: Option<&crate::config::SwarmConfig>,
    observed_gate_s: Option<f64>,
) -> WatermarkScheduler {
    match swarm_config {
        Some(c) if c.calibration.warm_s > 0.0 => {
            let fast_s = c
                .calibration
                .fast_warm_s
                .unwrap_or(c.calibration.warm_s / 4.0);
            WatermarkScheduler::from_timings(
                Duration::from_secs_f64(fast_s.max(0.1)),
                Duration::from_secs_f64(c.calibration.warm_s.max(0.1)),
            )
        }
        _ => match observed_gate_s.filter(|s| s.is_finite() && *s > 0.0) {
            Some(full_s) => WatermarkScheduler::default()
                .holding_for_full_gate(Duration::from_secs_f64(full_s.min(86_400.0))),
            None => WatermarkScheduler::default(),
        },
    }
}

fn update_gate_slot_meta(slot_dir: Option<&Path>, head_sha: &str, built_sha: Option<&str>) {
    let Some(slot_dir) = slot_dir else {
        return;
    };
    let mut meta = swarm_workspace::SlotMeta::load(slot_dir);
    if !head_sha.is_empty() {
        meta.head_sha = head_sha.to_owned();
    }
    if let Some(built) = built_sha.filter(|s| !s.is_empty()) {
        meta.built_sha = built.to_owned();
        meta.build_dirty = false;
    }
    meta.last_used_unix = now_unix();
    let _ = meta.save(slot_dir);
}

// A worker can fetch the tip as soon as its land request returns. Only
// acknowledge the group once its tested head is visible in the object store.
fn confirm_landings(metas: &mut [StagedRiderMeta]) {
    for meta in metas.iter_mut().filter(|m| m.settled) {
        if let Some(reply) = meta.reply.take() {
            let _ = reply.send("landed".to_owned());
        }
    }
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// A waiver or repair requires a solo full gate. Riders ahead of it leave
/// first, and those waiting for the next departure keep their order.
fn train_cut(riders: usize, solo_position: Option<usize>) -> (usize, bool) {
    let mut keep = riders;
    if let Some(position) = solo_position {
        keep = keep.min(position.max(1));
    }
    (keep, solo_position == Some(0))
}

/// True for the first rider of its task on a departing train. `tasks` holds
/// each rider's task by position (`None` for a rider that is no longer
/// staged). A later rider of the same task is the other racer of a hedged
/// task and waits for the next train.
fn first_rider_of_its_task(tasks: &[Option<usize>], position: usize) -> bool {
    match tasks.get(position).copied().flatten() {
        Some(task) => !tasks[..position].contains(&Some(task)),
        None => true,
    }
}

/// Whether a rider that could not be applied rides the next train instead of
/// being rejected as a conflict: only when it conflicted with co-riders
/// (`stacked`) and not with the tip, only once, and not a `.swarm/land`
/// rider, whose worker rebases and asks again when told the tip moved.
fn rides_again_after_conflict(stacked: bool, land_request: bool, retried: bool) -> bool {
    stacked && !land_request && !retried
}

/// The task index behind a worker id (`agent-<n>`), if it names a task of
/// this run.
fn task_of_worker_id(worker_id: &str, task_count: usize) -> Option<usize> {
    worker_id
        .strip_prefix("agent-")
        .and_then(|n| n.parse::<usize>().ok())
        .and_then(|n| n.checked_sub(1))
        .filter(|&task| task < task_count)
}

/// The riders (by position on the train) that ride the next train because a
/// co-rider was evicted: each once, in their original order, and only those
/// that were neither landed nor rejected.
fn riders_to_requeue(mut requeue: Vec<usize>, settled: &[bool]) -> Vec<usize> {
    requeue.sort_unstable();
    requeue.dedup();
    requeue.retain(|&idx| settled.get(idx).is_some_and(|settled| !settled));
    requeue
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_waiver_cuts_the_train() {
        // (riders, waiver position) -> (riders kept, solo waiver)
        let cases = [
            ((4, None), (4, false)),
            ((1, None), (1, false)),
            // The riders ahead of the waiver leave; it waits for the next train.
            ((4, Some(2)), (2, false)),
            ((4, Some(1)), (1, false)),
            ((4, Some(3)), (3, false)),
            // A waiver at the front leaves alone, at the full tier.
            ((4, Some(0)), (1, true)),
            ((1, Some(0)), (1, true)),
        ];
        for ((riders, waiver), expected) in cases {
            assert_eq!(
                train_cut(riders, waiver),
                expected,
                "riders={riders} waiver={waiver:?}"
            );
        }
    }

    #[test]
    fn requeued_riders_keep_their_order_and_exclude_the_settled() {
        let settled = [false, true, false, false];
        assert_eq!(riders_to_requeue(vec![3, 0], &settled), [0, 3]);
        assert_eq!(riders_to_requeue(vec![2, 2, 0, 2], &settled), [0, 2]);
        // A rider that already landed or was rejected does not ride again.
        assert_eq!(riders_to_requeue(vec![1, 2], &settled), [2]);
        assert_eq!(riders_to_requeue(vec![1], &settled), Vec::<usize>::new());
        assert_eq!(riders_to_requeue(vec![], &settled), Vec::<usize>::new());
        // A position that is not on the train is ignored.
        assert_eq!(riders_to_requeue(vec![9, 3], &settled), [3]);
    }

    #[test]
    fn the_second_submission_of_a_task_waits_for_the_next_train() {
        // Tasks by rider position; `None` is a rider that is no longer staged.
        let tasks = [Some(3), Some(1), Some(3), None, Some(1), None];
        let first: Vec<bool> = (0..tasks.len())
            .map(|position| first_rider_of_its_task(&tasks, position))
            .collect();
        assert_eq!(first, [true, true, false, true, false, true]);
        assert!(first_rider_of_its_task(&[], 0));
    }

    #[test]
    fn only_a_conflict_with_co_riders_gets_one_more_ride() {
        // (stacked, land request, retried)
        assert!(rides_again_after_conflict(true, false, false));
        // A conflict with the tip itself is final.
        assert!(!rides_again_after_conflict(false, false, false));
        // A `.swarm/land` worker is told the tip moved and rebases itself.
        assert!(!rides_again_after_conflict(true, true, false));
        // One more ride, not a loop.
        assert!(!rides_again_after_conflict(true, false, true));
    }

    #[test]
    fn a_worker_id_names_a_task_of_this_run_or_nothing() {
        assert_eq!(task_of_worker_id("agent-1", 3), Some(0));
        assert_eq!(task_of_worker_id("agent-3", 3), Some(2));
        assert_eq!(task_of_worker_id("agent-4", 3), None);
        assert_eq!(task_of_worker_id("agent-0", 3), None);
        assert_eq!(task_of_worker_id("agent-2-rescue", 3), None);
        assert_eq!(task_of_worker_id("train-2", 3), None);
    }
    use crate::process::RunContext;

    use std::sync::atomic::{AtomicU64, Ordering};

    use crate::config::SwarmConfig;
    use crate::run::{run_with_context, RunOptions};
    use crate::train::AdaptiveCoalescer;
    use swarm_workspace::SlotMeta;

    struct ScratchDir(PathBuf);

    impl ScratchDir {
        fn new(label: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let dir = std::env::temp_dir().join(format!(
                "swarm-train-loop-{label}-{}-{}",
                std::process::id(),
                SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for ScratchDir {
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

    fn write_exec(path: &Path, body: &str) {
        fs::write(path, body).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    fn extract_json_f64(line: &str, key: &str) -> f64 {
        let needle = format!("\"{key}\":");
        let start = line
            .find(&needle)
            .unwrap_or_else(|| panic!("missing {needle} in {line}"))
            + needle.len();
        let rest = &line[start..];
        let end = rest.find([',', '}']).unwrap_or(rest.len());
        rest[..end]
            .trim()
            .parse::<f64>()
            .unwrap_or_else(|e| panic!("parse {key} from {line}: {e}"))
    }

    fn extract_json_string_array(line: &str, key: &str) -> Vec<String> {
        let needle = format!("\"{key}\":[");
        let start = line
            .find(&needle)
            .unwrap_or_else(|| panic!("missing {needle} in {line}"))
            + needle.len();
        let rest = &line[start..];
        let end = rest.find(']').expect("closing bracket");
        let inner = rest[..end].trim();
        if inner.is_empty() {
            return Vec::new();
        }
        inner
            .split(',')
            .map(|item| item.trim().trim_matches('"').to_owned())
            .collect()
    }

    #[test]
    fn derive_initial_gate_s_guards_degenerate_fast_probe_and_keeps_fast_tests_instant() {
        // Swift/Xcode scenario: heavy repo (warm_s=261.94) with degenerate 0-target fast probe (1.26s).
        let mut pd_cfg = SwarmConfig::default();
        pd_cfg.calibration.warm_s = 261.94;
        pd_cfg.calibration.fast_warm_s = Some(1.26);
        let s = derive_initial_gate_s(Some(&pd_cfg), true, Some(296.0));
        assert_eq!(s, Some(261.94));
        let coalescer = AdaptiveCoalescer::new(TrainConfig {
            initial_gate_s: s,
            ..TrainConfig::default()
        });
        assert_eq!(coalescer.coalesce_window(), Duration::from_secs(3));

        // Valid fast calibration on heavy repo uses fast_warm_s directly.
        let mut valid_fast = SwarmConfig::default();
        valid_fast.calibration.warm_s = 261.94;
        valid_fast.calibration.fast_warm_s = Some(20.0);
        let s_fast = derive_initial_gate_s(Some(&valid_fast), true, None);
        assert_eq!(s_fast, Some(20.0));
        let coalescer_fast = AdaptiveCoalescer::new(TrainConfig {
            initial_gate_s: s_fast,
            ..TrainConfig::default()
        });
        assert_eq!(coalescer_fast.coalesce_window(), Duration::from_secs(1));

        // Genuinely fast repo keeps W_coalesce == 0ms.
        let mut tiny_cfg = SwarmConfig::default();
        tiny_cfg.calibration.warm_s = 1.0;
        tiny_cfg.calibration.fast_warm_s = Some(0.3);
        let s_tiny = derive_initial_gate_s(Some(&tiny_cfg), true, Some(0.5));
        assert_eq!(s_tiny, Some(0.3));
        let coalescer_tiny = AdaptiveCoalescer::new(TrainConfig {
            initial_gate_s: s_tiny,
            ..TrainConfig::default()
        });
        assert_eq!(coalescer_tiny.coalesce_window(), Duration::ZERO);

        // Uncalibrated slow baseline seeds W_coalesce; fast baseline stays 0ms.
        assert_eq!(derive_initial_gate_s(None, false, Some(12.0)), Some(12.0));
        let coalescer_obs = AdaptiveCoalescer::new(TrainConfig {
            initial_gate_s: derive_initial_gate_s(None, false, Some(12.0)),
            ..TrainConfig::default()
        });
        assert_eq!(coalescer_obs.coalesce_window(), Duration::from_millis(600));

        let coalescer_obs_fast = AdaptiveCoalescer::new(TrainConfig {
            initial_gate_s: derive_initial_gate_s(None, false, Some(0.1)),
            ..TrainConfig::default()
        });
        assert_eq!(coalescer_obs_fast.coalesce_window(), Duration::ZERO);
    }

    #[test]
    fn only_a_passing_fast_gate_that_names_no_test_counts_as_running_none() {
        use crate::test_manifest::{ManifestFormat, TestId, TestManifest, TestOutcome, TestRecord};
        let outcome = |passed: bool, escalated: bool, manifest: Option<TestManifest>| GateOutcome {
            passed,
            exit_code: Some(i32::from(!passed)),
            elapsed: Duration::ZERO,
            cache_hit: false,
            tier: GateTier::Fast,
            escalated_to_full: escalated,
            narrowed: true,
            changed_files: Vec::new(),
            manifest,
            flaky: Vec::new(),
            accept_failed: Vec::new(),
            accept_failure_code: None,
            note: String::new(),
        };
        let empty = TestManifest::new(ManifestFormat::SwarmJsonl);
        let mut named = TestManifest::new(ManifestFormat::SwarmJsonl);
        named.insert(TestId::from("one"), TestRecord::new(TestOutcome::Passed));

        assert!(fast_gate_ran_no_test(
            GateTier::Fast,
            &outcome(true, false, None),
            true
        ));
        assert!(fast_gate_ran_no_test(
            GateTier::Fast,
            &outcome(true, false, Some(empty)),
            true
        ));
        assert!(!fast_gate_ran_no_test(
            GateTier::Fast,
            &outcome(true, false, Some(named)),
            true
        ));
        // A baseline that named no test says nothing about the fast gate.
        assert!(!fast_gate_ran_no_test(
            GateTier::Fast,
            &outcome(true, false, None),
            false
        ));
        // A failed gate, one that went on to the full command, and other tiers.
        assert!(!fast_gate_ran_no_test(
            GateTier::Fast,
            &outcome(false, false, None),
            true
        ));
        assert!(!fast_gate_ran_no_test(
            GateTier::Fast,
            &outcome(true, true, None),
            true
        ));
        assert!(!fast_gate_ran_no_test(
            GateTier::Full,
            &outcome(true, false, None),
            true
        ));
        assert!(!fast_gate_ran_no_test(
            GateTier::Train,
            &outcome(true, false, None),
            true
        ));
    }

    #[test]
    fn the_idle_wait_comes_from_calibration_or_the_observed_baseline() {
        let mut calibrated = crate::config::SwarmConfig::default();
        calibrated.calibration.warm_s = 262.0;
        calibrated.calibration.fast_warm_s = Some(21.0);
        // Calibration wins over what the baseline took in this run.
        let sched = watermark_scheduler_for(Some(&calibrated), Some(493.0));
        assert_eq!(sched.idle_flush_delay, Duration::from_secs(262));
        assert_eq!(sched.k_max, 8);

        // No calibration: the defaults, waiting as long as the baseline took.
        let observed = watermark_scheduler_for(None, Some(90.0));
        assert_eq!(observed.idle_flush_delay, Duration::from_secs(90));
        assert_eq!(observed.k_max, WatermarkScheduler::default().k_max);
        let uncalibrated = crate::config::SwarmConfig::default();
        assert_eq!(
            watermark_scheduler_for(Some(&uncalibrated), Some(90.0)),
            observed
        );

        // Nothing known, or a baseline answered from the cache in no time.
        assert_eq!(
            watermark_scheduler_for(None, None),
            WatermarkScheduler::default()
        );
        assert_eq!(
            watermark_scheduler_for(None, Some(0.02)),
            WatermarkScheduler::default()
        );
        assert_eq!(
            watermark_scheduler_for(None, Some(f64::NAN)),
            WatermarkScheduler::default()
        );
    }

    #[test]
    fn update_gate_slot_meta_tracks_fast_tip_and_verified_watermark() {
        let tmp = ScratchDir::new("slot-meta");
        let slot_dir = tmp.0.join("gate");
        let init = SlotMeta {
            head_sha: "base111".to_owned(),
            built_sha: "base111".to_owned(),
            build_dirty: true,
            last_used_unix: 1,
        };
        init.save(&slot_dir).unwrap();

        update_gate_slot_meta(Some(&slot_dir), "fast222", None);
        let after_fast = SlotMeta::load(&slot_dir);
        assert_eq!(after_fast.head_sha, "fast222");
        assert_eq!(after_fast.built_sha, "base111");
        assert!(after_fast.build_dirty);
        assert!(after_fast.last_used_unix >= 1);

        update_gate_slot_meta(Some(&slot_dir), "wm333", Some("wm333"));
        let after_wm = SlotMeta::load(&slot_dir);
        assert_eq!(after_wm.head_sha, "wm333");
        assert_eq!(after_wm.built_sha, "wm333");
        assert!(!after_wm.build_dirty);
    }

    #[test]
    fn train_coalesces_bunched_arrivals_and_emits_accurate_per_rider_telemetry() {
        let tmp = ScratchDir::new("coalesce-telemetry");
        let repo = tmp.0.join("repo");
        let slots_root = tmp.0.join("slots");
        let cache_root = tmp.0.join("cache");
        fs::create_dir_all(&repo).unwrap();
        git_ok(&repo, &["init", "--quiet", "-b", "main"]);
        git_ok(&repo, &["config", "user.name", "Swarm Test"]);
        git_ok(&repo, &["config", "user.email", "test@localhost"]);
        git_ok(&repo, &["config", "commit.gpgsign", "false"]);

        fs::write(repo.join("base.txt"), "ok\n").unwrap();
        // Fast gate sleeps 80ms so per-rider test_s share is measurably > 0.000.
        write_exec(
            &repo.join("fast_gate.sh"),
            "#!/bin/sh\nsleep 0.08\ntest -f base.txt\n",
        );
        write_exec(&repo.join("full_gate.sh"), "#!/bin/sh\ntest -f base.txt\n");
        git_ok(&repo, &["add", "--all"]);
        git_ok(&repo, &["commit", "--quiet", "-m", "initial"]);

        // 3 workers finishing staggered by ~50ms each, well inside W_coalesce.
        let t1 = tmp.0.join("t1.sh");
        fs::write(&t1, "# Task 1\nsleep 0.04\necho one > file_1.txt\n").unwrap();
        let t2 = tmp.0.join("t2.sh");
        fs::write(&t2, "# Task 2\nsleep 0.09\necho two > file_2.txt\n").unwrap();
        let t3 = tmp.0.join("t3.sh");
        fs::write(&t3, "# Task 3\nsleep 0.14\necho three > file_3.txt\n").unwrap();

        let mut cfg = SwarmConfig::default();
        cfg.repo.id = "coalesce-test-repo".to_owned();
        cfg.calibration.warm_s = 261.94;
        cfg.calibration.fast_warm_s = Some(1.26);
        cfg.profile.landing_mode = "tiered-train".to_owned();
        cfg.profile.max_concurrent_agents = 4;
        cfg.profile.train_max_batch = 8;
        cfg.slots.root = slots_root.join(&cfg.repo.id).display().to_string();
        cfg.slots.worker_slots = 4;
        cfg.slots.disk_floor_gb = 0.01;
        cfg.cache.shared_root = cache_root.join(&cfg.repo.id).display().to_string();

        let run_dir = tmp.0.join("run");
        let tasks = vec![
            t1.display().to_string(),
            t2.display().to_string(),
            t3.display().to_string(),
        ];
        let runner = vec!["sh".to_owned()];
        let ctx = RunContext::isolated(true);

        let ok = run_with_context(
            RunOptions {
                repo: &repo,
                branch: "integration/coalesce",
                directory: &run_dir,
                test: "./full_gate.sh",
                fast_test: Some("./fast_gate.sh"),
                train: true,
                use_slots: true,
                use_broker: false,
                use_governor: false,
                disk_floor_gb: Some(0.01),
                swarm_config: Some(cfg.clone()),
                tasks: &tasks,
                runner: &runner,
                ..RunOptions::default()
            },
            &ctx,
        )
        .expect("coalesced train run");
        assert!(ok, "all 3 tasks should land cleanly");

        let events = fs::read_to_string(run_dir.join("events.jsonl")).unwrap();

        // 1. All 3 staggered completions MUST ride the SAME train-1 via W_coalesce!
        let departures: Vec<&str> = events
            .lines()
            .filter(|l| {
                l.contains("\"event\":\"train_event\"") && l.contains("\"phase\":\"depart\"")
            })
            .collect();
        assert_eq!(
            departures.len(),
            1,
            "expected all 3 bunched completions to coalesce into 1 train departure, got:\n{events}"
        );
        let results = fs::read_to_string(run_dir.join("results.tsv")).unwrap();
        assert!(
            results
                .lines()
                .any(|line| line.starts_with("# train\t1\triders=3\t")),
            "{results}"
        );
        let riders = extract_json_string_array(departures[0], "riders");
        assert_eq!(
            riders.len(),
            3,
            "expected 3 riders on train-1, got {riders:?} in:\n{events}"
        );

        // 2. Exactly 3 block_landed events, each with real agent_s > 0, test_s > 0,
        //    and strictly its OWN file (not unioned with peers in the same train).
        let landed_lines: Vec<&str> = events
            .lines()
            .filter(|l| l.contains("\"event\":\"block_landed\""))
            .collect();
        assert_eq!(
            landed_lines.len(),
            3,
            "expected exactly 3 block_landed events, got:\n{events}"
        );
        for (agent, expected_file) in [
            ("agent-1", "file_1.txt"),
            ("agent-2", "file_2.txt"),
            ("agent-3", "file_3.txt"),
        ] {
            let line = landed_lines
                .iter()
                .find(|l| l.contains(&format!("\"agent\":\"{agent}\"")))
                .unwrap_or_else(|| panic!("missing block_landed for {agent} in:\n{events}"));
            let files = extract_json_string_array(line, "files");
            assert_eq!(
                files,
                vec![expected_file.to_owned()],
                "{agent} must record ONLY its own files, got {files:?} in {line}"
            );
            let agent_s = extract_json_f64(line, "agent_s");
            let test_s = extract_json_f64(line, "test_s");
            assert!(
                agent_s > 0.01,
                "{agent} agent_s should reflect real worker time (>0.01s), got {agent_s} in {line}"
            );
            assert!(
                test_s > 0.01,
                "{agent} test_s should reflect train gate share (>0.01s), got {test_s} in {line}"
            );
            assert!(
                line.contains("\"resolution\":\"train\""),
                "expected train resolution in {line}"
            );
        }

        // 3. Persistent gate slot meta.tsv reflects the final promoted commit.
        let final_tip = git_ok(&repo, &["rev-parse", "integration/coalesce"]);
        let gate_slot_dir = slots_root.join(&cfg.repo.id).join("gate");
        let gate_meta = SlotMeta::load(&gate_slot_dir);
        assert_eq!(
            gate_meta.head_sha, final_tip,
            "gate meta.tsv head_sha should match promoted tip"
        );
        assert_eq!(
            gate_meta.built_sha, final_tip,
            "gate meta.tsv built_sha should match promoted verified watermark"
        );
        assert!(!gate_meta.build_dirty);
    }
}
