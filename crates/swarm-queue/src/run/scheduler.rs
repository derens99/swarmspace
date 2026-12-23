//! Event-loop scheduler (serial, `--land`, parallel gate lanes, hedge,
//! DAG waves).

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{mpsc, Arc, Mutex, RwLock};
use std::thread::{self, Scope};
use std::time::{Duration, Instant};

use swarm_workspace::SlotPool;

use crate::assist::AssistRuntime;
use crate::config::SwarmConfig;
use crate::control;
use crate::dag::{DagScheduler, TaskDag};
use crate::events::EventLog;
use crate::gate_pool::{GatePool, WarmCheckpointManager};
use crate::hedge::{build_run_rescue_packet, HedgeRace, Racer};
use crate::lifecycle::{save_requeued_dependency, save_spawned_task, SpawnedTask};
use crate::process::{checked, git, git_command, RunContext};
use crate::replan::apply::{store_patch, PlanHistory};
use crate::replan::{AcceptedProposal, ApplyOutcome, PlanRequester};
use crate::semantic::SsiMode;
use crate::union::UnionMode;
use swarm_coord::DepCone;

use super::config::{Budget, Policy, Repair, RunOptions, SlotEnv, RESCUE_HINT};
use super::gate::{
    lane_failure_detail, spawn_gate_lane, test, AcceptSel, Gate, GateBroker, GateTelemetry,
    GateTier, LaneSpawn,
};
use super::integrate::{integrate, land, verify_no_changes};
use super::integrity::IntegrityState;
use super::messaging::RunMailbox;
use super::report::{record, record_row};
use super::state::{
    Event, GateLaneDone, LandRequest, Landing, Outcome, RunMetrics, RunPaths, RunState,
    SpawnRequest, Submission, Worked, WorkerTiming,
};
use super::train_loop::TrainRuntime;
use super::worker::{run_worker, DynamicSlots, Worker};
use super::workspace::{
    compose_commit_on_tip, contain, fetch_submission, publish_tip, reset, worker_tree_path,
    Integration,
};
use crate::publish::{CasPublisher, PublishOutcome};

/// Immutable references shared across scoped worker and gate-lane threads.
#[derive(Clone, Copy)]
pub(super) struct SharedRunRef<'a> {
    pub options: &'a RunOptions<'a>,
    pub target_existed: bool,
    pub budget: &'a Budget<'a>,
    pub ctx: &'a RunContext,
    pub union_mode: UnionMode,
    pub paths: &'a RunPaths,
    pub task_runners: &'a [Vec<String>],
    pub task_count: usize,
    pub lane_count: usize,
    pub slot_env: SlotEnv,
    pub preserve_tmpdir: bool,
    pub integration: &'a Integration,
    pub gate: Gate<'a>,
    pub event_log: &'a EventLog,
    pub warm_manager: Option<&'a RwLock<WarmCheckpointManager>>,
    pub slots: Option<&'a DynamicSlots>,
    pub slot_pool: Option<&'a SlotPool>,
    pub swarm_config: Option<&'a SwarmConfig>,
    pub broker_sock: Option<&'a Path>,
    pub test_sock: Option<&'a Path>,
    pub sidecars: &'a [crate::sidecar::SidecarSpec],
    pub sidecars_root: Option<&'a Path>,
    pub run_id: &'a str,
    pub heavy_commands: &'a [String],
    pub gate_telemetry: &'a GateTelemetry,
    pub assist: &'a AssistRuntime,
    pub previous_objects: Option<&'a Path>,
    pub mail: Option<&'a Mutex<RunMailbox>>,
}

impl<'a> SharedRunRef<'a> {
    pub(super) fn submission_policy<'g>(self, task: usize, test: Gate<'g>) -> Policy<'g>
    where
        'a: 'g,
    {
        Policy {
            test,
            union_mode: self.union_mode,
            repair: self.options.repair.then_some(Repair {
                options: self.options,
                integration: &self.integration.path,
                env: self.slot_env.at(task + 1),
                runner: &self.task_runners[task],
                task: &self.options.tasks[task],
                timeout: self.options.timeout,
                preserve_tmpdir: self.preserve_tmpdir,
                mail: self.mail.map(|mail| (mail, task)),
            }),
            protect: self.options.protect,
            protect_mode: self.options.protect_mode,
            task_path: Path::new(&self.options.tasks[task]),
            warm_manager: self.warm_manager,
            adaptive_paths: None,
            components: self
                .ctx
                .goal
                .as_ref()
                .map_or(&[], |g| g.task_components(task)),
        }
    }
}

/// Mutable main-thread state updated by event handlers during the event loop.
pub(super) struct MutRunRef<'a> {
    pub tip: &'a mut String,
    pub verified_watermark: &'a mut String,
    pub last_published_sha: &'a mut String,
    pub tips: &'a mut Vec<String>,
    pub report: &'a mut super::report::Report,
    pub metrics: &'a mut RunMetrics,
}

/// Transient scheduler state owned exclusively by the event loop.
pub(super) struct LoopState {
    pub land_loops: HashMap<usize, crate::repair_digest::LoopDetector>,
    pub self_landers: HashSet<PathBuf>,
    pub landed_tasks: HashSet<usize>,
    pub races: HashMap<usize, Arc<HedgeRace>>,
    pub primary_workspaces: HashMap<String, (usize, PathBuf)>,
    pub hedged_tasks: HashSet<usize>,
    /// By task: the failure of one racer of a hedged task, kept back while
    /// the other racer can still land the task. It is dropped when the task
    /// lands or its last racer gets a row, and recorded if neither happens.
    pub held_racer_failures: HashMap<usize, (PathBuf, WorkerTiming, Outcome, f64)>,
    pub use_lane_pool: bool,
    pub gate_pool: GatePool,
    pub sandbox_config: crate::sandbox::SandboxConfig,
    pub tip_versions: HashMap<String, u64>,
    pub landed_tip_tasks: HashMap<String, usize>,
    pub deferred_lands: Vec<LandRequest>,
    pub active_workers: usize,
    pub active_lanes: usize,
    pub total_tasks: usize,
    pub dispatched: Vec<bool>,
    pub resolved: Vec<bool>,
    pub alive: Vec<usize>,
    pub satisfied: HashSet<usize>,
    pub last_hedge_tick: Instant,
    /// Task names by index; a dormant spawn slot has an empty name.
    pub task_names: Vec<String>,
    /// How many times each task was restarted after `.swarm/blocked-on`.
    pub requeues: Vec<u32>,
    retry_notes: std::collections::BTreeMap<usize, String>,
    pub plan: PlanHistory,
    pub original_paths: Vec<std::collections::BTreeSet<String>>,
}

/// Run the main worker + landing + gate-lane + train event loop.
pub(super) fn run_event_loop(
    state: &mut RunState<'_>,
    task_dag: TaskDag,
    mail: Option<&Mutex<RunMailbox>>,
    resumed: Option<&crate::lifecycle::ResumeTasks>,
) -> io::Result<()> {
    #[cfg(unix)]
    let gate_broker = state.broker_client.as_ref().map(|client| GateBroker {
        client,
        run_id: state.run_id.as_str(),
        telemetry: state.gate_telemetry.as_ref(),
    });
    #[cfg(not(unix))]
    let gate_broker: Option<GateBroker<'_>> = None;

    let mut gate = Gate::from_run(
        &state.options,
        state.gate_cache.as_ref(),
        state.slot_env,
        state.task_count,
        state.preserve_tmpdir,
        state.delegated_config.as_ref(),
        &state.toolchain_fingerprint,
        (!state.gate_cache_env.is_empty()).then_some(&state.gate_cache_env),
        gate_broker.as_ref(),
        Some(&state.event_log),
        Some(&state.assist),
    );
    gate.sidecars = state.sidecars.as_slice();
    gate.sidecars_root = state.sidecars_root.as_deref();
    let assertion_balance = state
        .options
        .swarm_config
        .as_ref()
        .is_none_or(|c| c.protect.assertion_balance);
    let mut integrity = IntegrityState::new(
        state.options.protect,
        state.options.protect_mode,
        assertion_balance,
        state.ctx,
        gate,
        state.event_log.clone(),
    );
    integrity.set_allow_test_changes(state.task_allow_test_changes.clone());
    integrity.seed_baseline_manifest(state.baseline_manifest.clone());
    let ssi_mode = state.options.effective_ssi_mode();
    let mutation_cfg = state.options.effective_mutation_config();
    let ssi_cochange = (ssi_mode.is_enabled() || state.options.gate_lanes > 1)
        .then(|| crate::cochange::CoChangeGraph::load_or_build(&state.paths.repo))
        .transpose()?;
    integrity.configure_v03(&state.paths.base, ssi_mode, mutation_cfg, ssi_cochange);
    integrity.configure_interaction(state.options.effective_interaction_guard());

    let use_train = state.options.effective_train_mode();
    let effective_gate_lanes = if use_train || state.options.exclusive_gate {
        1
    } else {
        state.lane_count.max(1)
    };
    let use_lane_pool = !use_train && state.options.land && effective_gate_lanes > 1;
    let gate_pool = GatePool::new(effective_gate_lanes);
    let mut tip_versions: HashMap<String, u64> = HashMap::new();
    tip_versions.insert(state.paths.base.clone(), gate_pool.tip_version());
    let total_tasks = state.options.tasks.len();

    let sandbox_config = state.options.effective_sandbox_config();
    let mut ls = LoopState {
        land_loops: HashMap::new(),
        self_landers: HashSet::new(),
        landed_tasks: HashSet::new(),
        races: HashMap::new(),
        primary_workspaces: HashMap::new(),
        hedged_tasks: HashSet::new(),
        held_racer_failures: HashMap::new(),
        use_lane_pool,
        gate_pool,
        sandbox_config,
        tip_versions,
        landed_tip_tasks: HashMap::new(),
        deferred_lands: Vec::new(),
        active_workers: 0,
        active_lanes: 0,
        total_tasks,
        dispatched: vec![false; total_tasks],
        resolved: state.completed.clone(),
        alive: vec![0usize; total_tasks],
        satisfied: HashSet::new(),
        last_hedge_tick: Instant::now(),
        task_names: state.task_names.clone(),
        requeues: vec![0; total_tasks],
        retry_notes: resumed
            .map(|tasks| tasks.retry_notes.clone())
            .unwrap_or_default(),
        plan: resumed.map_or_else(PlanHistory::default, |tasks| tasks.plan.clone()),
        original_paths: std::mem::take(&mut state.original_paths),
    };
    if let Some(tasks) = resumed {
        for &(task, _) in &tasks.requeued {
            ls.requeues[task] = 1;
        }
    }
    let real_tasks = state.real_task_count.min(total_tasks);
    let dynamic_dag = state.options.assist.dynamic_dag()
        || real_tasks < total_tasks
        || state.ctx.plan_coordinator.is_some();

    let mut baseline_passed = false;
    let looped: io::Result<()> = {
        let shared = SharedRunRef {
            options: &state.options,
            target_existed: state.target_existed,
            budget: state.budget,
            ctx: state.ctx,
            union_mode: state.union_mode,
            paths: &state.paths,
            task_runners: &state.task_runners,
            task_count: state.task_count,
            lane_count: state.lane_count,
            slot_env: state.slot_env,
            preserve_tmpdir: state.preserve_tmpdir,
            integration: &state.integration,
            gate,
            event_log: &state.event_log,
            warm_manager: state.warm_manager.as_ref(),
            slots: state.slots.as_deref(),
            slot_pool: state.slot_pool.as_deref(),
            swarm_config: state.options.swarm_config.as_ref(),
            broker_sock: state.broker_sock.as_deref(),
            test_sock: state.test_sock.as_deref(),
            sidecars: state.sidecars.as_slice(),
            sidecars_root: state.sidecars_root.as_deref(),
            run_id: state.run_id.as_str(),
            heavy_commands: state.heavy_commands.as_slice(),
            gate_telemetry: state.gate_telemetry.as_ref(),
            assist: &state.assist,
            previous_objects: state.previous_objects.as_deref(),
            mail,
        };
        let mut train_rt = use_train.then(|| TrainRuntime::new(shared, &state.paths.base));
        let mut baseline_pending = state.baseline_pending;
        let mut mut_run = MutRunRef {
            tip: &mut state.tip,
            verified_watermark: &mut state.verified_watermark,
            last_published_sha: &mut state.last_published_sha,
            tips: &mut state.tips,
            report: &mut state.report,
            metrics: &mut state.metrics,
        };

        thread::scope(|scope| -> io::Result<()> {
            let (sender, receiver) = mpsc::channel();
            let mut reviews = super::plan::Reviews::default();
            // Dynamic tasks need the scheduler even when no task declares a
            // dependency up front. Slots past the real tasks start dormant.
            // A mapped backlog can rank more components than there are slots.
            // Admit those in priority order instead of racing every waiting thread.
            let ordered = shared.ctx.goal.as_ref().is_some_and(|g| g.mapped)
                && shared.options.jobs.is_some_and(|jobs| jobs < real_tasks);
            let mut scheduler =
                (task_dag.has_dependencies() || dynamic_dag || ordered).then(|| {
                    let mut scheduler = DagScheduler::new(task_dag.clone());
                    for (index, &completed) in state.completed[..real_tasks].iter().enumerate() {
                        if completed {
                            scheduler.mark_landed(index);
                        }
                    }
                    for _ in real_tasks..total_tasks {
                        scheduler.add_dormant();
                    }
                    scheduler
                });
            // Without dependencies every task launches at once; `slots` limits them.
            let mut launch: Vec<usize> = match scheduler {
                Some(_) => Vec::new(),
                None => (0..total_tasks)
                    .filter(|&index| !state.completed[index])
                    .collect(),
            };

            // Every `?` below leaves this closure, not the scope: the scope
            // joins the worker threads, so they must be told to stop first.
            let scheduled = (|| -> io::Result<()> {
                loop {
                    if let Some(scheduler) = scheduler.as_mut() {
                        advance_dag_scheduler(
                            shared,
                            &mut mut_run,
                            &mut ls,
                            scheduler,
                            train_rt.as_ref(),
                            &mut launch,
                        )?;
                    }

                    for index in launch.drain(..) {
                        spawn_primary_worker(scope, shared, &mut_run, &mut ls, index, &sender)?;
                    }

                    // `--eager-workers`: the agents above are already at
                    // work. Nothing they send is read before the base is
                    // known to pass, and a red base ends the run here, which
                    // stops them.
                    if std::mem::take(&mut baseline_pending) {
                        let baseline = super::run_baseline_gate(
                            &shared.integration.path,
                            &shared.paths.base,
                            gate,
                            &shared.paths.directory,
                            shared.gate_telemetry,
                            mut_run.report,
                            shared.options.protect_mode,
                            true,
                            shared.ctx,
                        )?;
                        shared.integration.record_promoted(&shared.paths.base);
                        integrity.seed_baseline_manifest(baseline.manifest);
                        baseline_passed = true;
                        // The train was sized before any gate had been timed.
                        if train_rt.is_some() {
                            train_rt = Some(TrainRuntime::new(shared, &shared.paths.base));
                        }
                    }

                    if ls.active_workers == 0 && ls.active_lanes == 0 {
                        if let Some(tr) = train_rt.as_mut() {
                            while tr.has_pending_work() && !shared.ctx.stopped() {
                                tr.tick(shared, &mut mut_run, &mut ls, &mut integrity, true)?;
                                unland_quarantined(
                                    shared,
                                    &mut mut_run,
                                    &mut ls,
                                    scheduler.as_mut(),
                                    tr.take_quarantined(),
                                )?;
                            }
                        }
                        // Draining the train may have landed what a waiting task
                        // depends on: give the scheduler one more look.
                        if let Some(scheduler) = scheduler.as_mut() {
                            advance_dag_scheduler(
                                shared,
                                &mut mut_run,
                                &mut ls,
                                scheduler,
                                train_rt.as_ref(),
                                &mut launch,
                            )?;
                            if !launch.is_empty() {
                                continue;
                            }
                        }
                        break;
                    }
                    let recv_timeout = train_rt
                        .as_ref()
                        .and_then(|tr| {
                            tr.train
                                .time_until_departure(ls.active_workers, Instant::now())
                        })
                        .map_or(Duration::from_millis(100), |d| {
                            d.min(Duration::from_millis(100))
                        });
                    let next_event = receiver.recv_timeout(recv_timeout);
                    let mut events_batch: Vec<Option<Event>> = Vec::new();
                    match next_event {
                        Ok(ev) => {
                            events_batch.push(Some(ev));
                            while let Ok(more) = receiver.try_recv() {
                                events_batch.push(Some(more));
                            }
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }

                    if shared.ctx.stopped() {
                        for req in ls.deferred_lands.drain(..) {
                            let _ = req.reply.send("error".to_owned());
                        }
                        if let Some(tr) = train_rt.as_mut() {
                            tr.abort_parked_riders();
                        }
                    }

                    tick_hedge(scope, shared, &mut mut_run, &mut ls, &sender)?;

                    let mut queue_idx = 0;
                    while let Some(event) = reviews.next_event(
                        scope,
                        shared,
                        mut_run.tip,
                        &ls,
                        scheduler.as_ref(),
                        || {
                            while let Some(slot) = events_batch.get_mut(queue_idx) {
                                queue_idx += 1;
                                if let Some(event) = slot.take() {
                                    return Some(event);
                                }
                            }
                            None
                        },
                    ) {
                        match event {
                            Event::GateLaneDone(done) => {
                                handle_gate_lane_done(
                                    shared,
                                    &mut mut_run,
                                    &mut ls,
                                    &mut integrity,
                                    *done,
                                    &mut events_batch,
                                )?;
                            }
                            Event::Land(request) => {
                                handle_land(
                                    scope,
                                    shared,
                                    &mut mut_run,
                                    &mut ls,
                                    &mut integrity,
                                    train_rt.as_mut(),
                                    request,
                                    &sender,
                                )?;
                            }
                            Event::Done(submission) => {
                                let task = submission.task;
                                handle_worker_done(
                                    shared,
                                    &mut mut_run,
                                    &mut ls,
                                    &mut integrity,
                                    train_rt.as_mut(),
                                    scheduler.as_mut(),
                                    submission,
                                )?;
                                if let Some(mail) = mail.filter(|_| {
                                    ls.alive[task] == 0
                                        && (ls.landed_tasks.contains(&task)
                                            || ls.satisfied.contains(&task))
                                }) {
                                    mail.lock().unwrap().finish(task);
                                }
                            }
                            Event::Spawn(request) => {
                                handle_spawn(
                                    shared,
                                    &mut mut_run,
                                    &mut ls,
                                    scheduler.as_mut(),
                                    request,
                                )?;
                            }
                        }
                    }

                    if let Some(tr) = train_rt.as_mut() {
                        tr.tick(shared, &mut mut_run, &mut ls, &mut integrity, false)?;
                        unland_quarantined(
                            shared,
                            &mut mut_run,
                            &mut ls,
                            scheduler.as_mut(),
                            tr.take_quarantined(),
                        )?;
                    }
                }
                if shared.options.assist.collaboration == crate::assist::Collaboration::Adaptive {
                    if let Some(scheduler) = &scheduler {
                        for park in ls
                            .plan
                            .changes
                            .iter()
                            .filter_map(|change| change.parked.as_ref())
                        {
                            if !scheduler.is_landed(park.after) {
                                state.plan_review.push(format!(
                                    "task '{}' still requires verified prerequisite '{}'",
                                    ls.task_names[park.task], ls.task_names[park.after],
                                ));
                            }
                        }
                    }
                }
                Ok(())
            })();
            if let Err(error) = &scheduled {
                // Without this the scope would wait for every agent to run to
                // completion (unbounded without `--timeout`), each of them
                // being told "moved" by `.swarm/land` for ever.
                eprintln!("swarm: stopping agents and tests after a queue error: {error}");
                shared.ctx.request_stop();
                reviews.abort();
                for req in ls.deferred_lands.drain(..) {
                    let _ = req.reply.send("error".to_owned());
                }
                if let Some(tr) = train_rt.as_mut() {
                    tr.abort_parked_riders();
                }
                for race in ls.races.values() {
                    race.finish_racer(Racer::Primary);
                    race.finish_racer(Racer::Rescue);
                }
            }
            drop(sender);
            // Workers that were mid-request see the closed channel; the ones
            // still running see the stop flag within one poll.
            drop(receiver);
            scheduled?;

            Ok(())
        })
    };

    if baseline_passed {
        state.baseline_pending = false;
    }
    looped?;
    // Preserve eager baseline and identity ratchets for publication retries.
    state.baseline_manifest = integrity.publication_manifest();
    integrity.sync_metrics(&mut state.metrics);
    let held = unsettled_racer_failures(std::mem::take(&mut ls.held_racer_failures));
    for (task, (ws, timing, outcome, queued_s)) in held {
        report_worker_failure(&ls.task_names[task], &ws, &outcome);
        state.metrics.agent_total += timing.agent.as_secs_f64();
        state.metrics.queue_max = state.metrics.queue_max.max(queued_s);
        state.metrics.rejected += 1;
        record_row(&mut state.report, &ws, &timing, queued_s, &outcome)?;
    }
    if !use_train && state.verified_watermark != state.tip {
        state.verified_watermark.clone_from(&state.tip);
        state.integration.record_promoted(&state.tip);
    }
    Ok(())
}

fn advance_dag_scheduler(
    shared: SharedRunRef<'_>,
    mut_run: &mut MutRunRef<'_>,
    ls: &mut LoopState,
    scheduler: &mut DagScheduler,
    train_rt: Option<&TrainRuntime>,
    launch: &mut Vec<usize>,
) -> io::Result<()> {
    for index in 0..ls.total_tasks {
        if !ls.dispatched[index] || ls.resolved[index] {
            continue;
        }
        let fate = dispatched_task_fate(
            ls.landed_tasks.contains(&index) || ls.satisfied.contains(&index),
            train_rt.is_some_and(|tr| tr.has_rider_for(index)),
            ls.alive[index],
            shared.ctx.stopped(),
        );
        if fate == TaskFate::Landed {
            if train_rt.is_some_and(|tr| tr.awaiting_verification(index)) {
                // A fast pass can still be evicted. Do not release dependents
                // or mark this task resolved until the full gate covers it.
                continue;
            }
            ls.resolved[index] = true;
            if let Some(mail) = shared.mail.filter(|_| ls.alive[index] == 0) {
                mail.lock().unwrap().finish(index);
            }
            scheduler.mark_landed(index);
        } else if fate == TaskFate::Failed {
            ls.resolved[index] = true;
            for blocked in scheduler.mark_failed(index) {
                ls.resolved[blocked] = true;
                mut_run.metrics.rejected += 1;
                let agent_id = format!("agent-{}", blocked + 1);
                shared
                    .event_log
                    .block_rejected(&agent_id, "dependency_failed", "");
                record_row(
                    mut_run.report,
                    &shared.paths.directory.join(&agent_id),
                    &WorkerTiming::default(),
                    0.0,
                    &Outcome::new("dependency_failed"),
                )?;
            }
        }
    }
    if shared.ctx.stopped() {
        // Tasks still waiting on a dependency will never start.
        for index in 0..ls.total_tasks {
            if scheduler.is_dormant(index) {
                continue;
            }
            if !ls.dispatched[index] && !ls.resolved[index] {
                ls.resolved[index] = true;
                mut_run.metrics.rejected += 1;
                record_row(
                    mut_run.report,
                    &shared.paths.directory.join(format!("agent-{}", index + 1)),
                    &WorkerTiming::default(),
                    0.0,
                    &Outcome::new("interrupted"),
                )?;
            }
        }
    } else {
        let free = free_job_slots(shared.options.jobs, ls.total_tasks, ls.active_workers);
        let due: Vec<_> = scheduler
            .ready_tasks()
            .into_iter()
            .filter(|&index| {
                train_rt.is_none()
                    || mut_run.tip == mut_run.verified_watermark
                    || !ls.plan.changes.iter().any(|change| {
                        change
                            .added
                            .as_ref()
                            .is_some_and(|added| added.slot == index)
                            || change
                                .parked
                                .as_ref()
                                .is_some_and(|parked| parked.task == index)
                    })
            })
            .take(free)
            .collect();
        for index in due {
            scheduler.mark_running(index);
            launch.push(index);
        }
    }
    Ok(())
}

/// Full verification removed the fast-verified work of `tasks` from the
/// branch. They are no longer landed, so a task that depends on one of them
/// and has not started fails with it instead of starting from a tip that
/// lacks it. The quarantined tasks already have their own rows and counts.
fn unland_quarantined(
    shared: SharedRunRef<'_>,
    mut_run: &mut MutRunRef<'_>,
    ls: &mut LoopState,
    mut scheduler: Option<&mut DagScheduler>,
    tasks: Vec<usize>,
) -> io::Result<()> {
    for task in tasks {
        ls.landed_tasks.remove(&task);
        ls.satisfied.remove(&task);
        let Some(scheduler) = scheduler.as_deref_mut() else {
            continue;
        };
        if let Some(resolved) = ls.resolved.get_mut(task) {
            *resolved = true;
        }
        let started: Vec<String> = scheduler
            .started_dependents(task)
            .into_iter()
            .map(|index| format!("agent-{}", index + 1))
            .collect();
        if !started.is_empty() {
            eprintln!(
                "swarm: agent-{} was removed from the branch by full verification after {} had started from it; check that work, which may rely on changes that are no longer there",
                task + 1,
                started.join(", ")
            );
        }
        for blocked in scheduler.mark_failed(task) {
            ls.resolved[blocked] = true;
            mut_run.metrics.rejected += 1;
            let agent_id = format!("agent-{}", blocked + 1);
            shared
                .event_log
                .block_rejected(&agent_id, "dependency_failed", "");
            record_row(
                mut_run.report,
                &shared.paths.directory.join(&agent_id),
                &WorkerTiming::default(),
                0.0,
                &Outcome::new("dependency_failed"),
            )?;
        }
    }
    Ok(())
}

/// What the dependency scheduler should conclude about a task whose worker
/// was dispatched and that has no verdict yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TaskFate {
    /// Its work is on the branch, or it needed no change.
    Landed,
    /// No verdict yet: a worker is still running, its submission is staged
    /// on or riding a gate train, or the run is stopping.
    Pending,
    /// Every worker for it is gone and nothing of it can still land. The
    /// tasks that depend on it fail with it.
    Failed,
}

fn dispatched_task_fate(
    landed_or_satisfied: bool,
    riding_train: bool,
    alive_workers: usize,
    stopped: bool,
) -> TaskFate {
    if landed_or_satisfied {
        TaskFate::Landed
    } else if riding_train {
        // Its worker has finished, but its submission is still staged on
        // or riding a gate train. It has not failed: the verdict is
        // pending, and so are the tasks that depend on it.
        TaskFate::Pending
    } else if alive_workers == 0 && !stopped {
        TaskFate::Failed
    } else {
        TaskFate::Pending
    }
}

/// How many more workers may start now. Without `--jobs` every task may run
/// at once; `--jobs 0` is treated as one.
fn free_job_slots(jobs: Option<usize>, total_tasks: usize, active_workers: usize) -> usize {
    jobs.map_or(total_tasks, |jobs| jobs.max(1))
        .saturating_sub(active_workers)
}

/// Whether a rescue may still be started for a task: not once it landed, and
/// only one rescue per task.
fn rescue_allowed(task_landed: bool, already_hedged: bool) -> bool {
    !task_landed && !already_hedged
}

fn may_requeue_blocked(primary: bool, task_hedged: bool, stopped: bool, killed: bool) -> bool {
    primary && !task_hedged && !stopped && !killed
}

/// True for the outcomes that leave a task done: its work landed, was already
/// there, or it needed no change. Every other outcome is a rejection.
fn outcome_satisfies_task(label: &str) -> bool {
    matches!(label, "accepted" | "no_changes" | "already_applied")
}

/// A racer of a hedged task (primary or rescue) that failed while the other
/// one is still running, or still has a submission waiting for a gate train,
/// does not get its failure row yet: the other racer may land the task.
pub(super) fn hold_failure_for_sibling(
    task_hedged: bool,
    sibling_in_play: bool,
    label: &str,
) -> bool {
    task_hedged && sibling_in_play && !outcome_satisfies_task(label)
}

/// Return held racer failures in task order.
fn unsettled_racer_failures<T>(held: HashMap<usize, T>) -> Vec<(usize, T)> {
    let mut held: Vec<(usize, T)> = held.into_iter().collect();
    held.sort_by_key(|(task, _)| *task);
    held
}

/// The outcome of a worker that was killed: by its own `budget_usd` it
/// failed, by an operator it was killed.
fn killed_worker_label(stopped_by_budget: bool) -> &'static str {
    if stopped_by_budget {
        "worker_failed"
    } else {
        "killed"
    }
}

/// The outcome of a worker whose runner could not be run or failed.
fn failed_worker_label(run_stopped: bool) -> &'static str {
    match run_stopped {
        true => "interrupted",
        false => "worker_failed",
    }
}

fn report_worker_failure(task_name: &str, workspace: &Path, outcome: &Outcome) {
    if outcome.label == "worker_failed" && !outcome.detail.is_empty() {
        eprintln!(
            "{}",
            worker_failure_line(task_name, workspace, &outcome.detail)
        );
    }
}

/// The one console line for a worker that failed: the task, why, and the log
/// that holds the reason. Without it the row says only `worker_failed`.
fn worker_failure_line(task_name: &str, workspace: &Path, reason: &str) -> String {
    let agent = workspace.file_name().unwrap_or_default().to_string_lossy();
    let task = if task_name.is_empty() || task_name == agent {
        agent.into_owned()
    } else {
        format!("{task_name} ({agent})")
    };
    let reason = reason.replace(char::is_control, " ");
    format!(
        "swarm: {task}: worker failed: {} (see {})",
        reason.trim(),
        workspace.join("worker-error.log").display()
    )
}

fn spawn_primary_worker<'scope, 'env>(
    scope: &'scope Scope<'scope, 'env>,
    shared: SharedRunRef<'env>,
    mut_run: &MutRunRef<'_>,
    ls: &mut LoopState,
    index: usize,
    sender: &mpsc::Sender<Event>,
) -> io::Result<()> {
    ls.dispatched[index] = true;
    ls.alive[index] += 1;
    // A dependent task starts from the verified tip, which holds the
    // work of everything it depends on.
    let worker_base = mut_run.tip.clone();
    let sender = sender.clone();
    let workspace = shared.paths.directory.join(format!("agent-{}", index + 1));
    let worker_id = format!("agent-{}", index + 1);
    let mut timeout = shared.options.timeout;
    let mut plan_patch = None;
    let parked_change = ls.plan.changes.iter().find_map(|change| {
        let parked = change
            .parked
            .as_ref()
            .filter(|parked| parked.task == index)?;
        Some((change, parked))
    });
    let requeue_note = if let Some((change, parked)) = parked_change {
        let patch = change.read_patch(&shared.paths.directory)?;
        let wanted = &ls.task_names[parked.after];
        let note = requeue_note(
            &format!("You paused this task to wait for {wanted}."),
            !patch.is_empty(),
        );
        shared.budget.archive_parked_log(&workspace)?;
        plan_patch = Some(patch);
        timeout = timeout.map(|limit| limit.saturating_sub(parked.elapsed));
        Some(note)
    } else {
        crate::worker_git::read_text_no_follow(&workspace.join("requeue-note"))
            .ok()
            .or_else(|| {
                if super::worker::is_shell_stdin_runner(&shared.task_runners[index])
                    || shared.options.tasks[index].ends_with(".sh")
                {
                    return None;
                }
                ls.retry_notes.remove(&index)
            })
    };
    // Every worker can be raced, because a rescue may be requested
    // by hand even when automatic hedging is off.
    let race = Arc::new(HedgeRace::new());
    watch_slot_owner(&race, &shared.paths.directory, index);
    ls.races.insert(index, Arc::clone(&race));
    let race = Some(race);
    ls.primary_workspaces
        .insert(worker_id, (index, workspace.clone()));
    let worker = Worker {
        repo: &shared.paths.repo,
        base: "",
        runner: &shared.task_runners[index],
        env: shared.slot_env.at(index + 1),
        task: Path::new(&shared.options.tasks[index]),
        index,
        workspace,
        land: shared
            .options
            .land
            .then_some(shared.paths.tip_file.as_path()),
        objects_dir: &shared.paths.objects_dir,
        objects_repo: &shared.integration.objects_repo,
        integration_path: &shared.integration.path,
        warm_manager: shared.warm_manager,
        slot_pool: shared.slot_pool,
        swarm_config: shared.swarm_config,
        sandbox_config: ls.sandbox_config.clone(),
        broker_sock: shared.broker_sock,
        test_sock: shared.test_sock,
        sidecars: shared.sidecars,
        sidecars_root: shared.sidecars_root,
        run_id: shared.run_id,
        heavy_commands: shared.heavy_commands,
        union_mode: shared.union_mode,
        timeout,
        test_timeout: shared.options.test_timeout,
        preserve_tmpdir: shared.preserve_tmpdir,
        slots: shared.slots,
        racer: Racer::Primary,
        race,
        rescue_framing: None,
        assist_opts: &shared.options.assist,
        assist: Some(shared.assist),
        task_name: ls.task_names[index].clone(),
        mailbox: shared
            .mail
            .map(|mail| RunMailbox::start(mail, index))
            .transpose()?,
        requeue_note,
        plan_patch,
        plan_revision: ls.plan.revision,
        restore_from_objects: shared.previous_objects,
    };
    ls.active_workers += 1;
    let event_log_clone = shared.event_log.clone();
    let ctx = shared.ctx;
    let worker_adaptive =
        shared.options.assist.collaboration == crate::assist::Collaboration::Adaptive;
    let adaptive_budget =
        worker_adaptive || ctx.plan_coordinator.is_some() || !ls.plan.changes.is_empty();
    if let Some((change, _)) = parked_change {
        change.record_restart(&shared.paths.directory)?;
    }
    scope.spawn(move || {
        let mut plan_request = None;
        let worker = Worker {
            base: &worker_base,
            ..worker
        };
        let mut timing = WorkerTiming::default();
        if worker.slots.is_some() {
            event_log_clone.worker_phase(&format!("agent-{}", index + 1), "slot", "");
        }
        let acquired = worker.slots.is_none_or(|s| s.take(ctx));
        let result = if acquired {
            let refusal = adaptive_budget
                .then(|| shared.budget.plan_limit_refusal(index))
                .flatten();
            let res = if let Some(reason) = refusal {
                Ok(Worked::Rejected(reason))
            } else {
                run_worker(
                    &worker,
                    &mut timing,
                    &sender,
                    &event_log_clone,
                    ctx,
                    &mut plan_request,
                )
            };
            // A worker that failed part-way may have left its runner running.
            if let Some(race) = &worker.race {
                race.finish_racer(Racer::Primary);
            }
            res
        } else {
            Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "the run was interrupted",
            ))
        };
        drop(worker.mailbox);
        let slot = worker.slots.filter(|_| acquired);
        let (slot_release, released) =
            if slot.is_some() && (worker_adaptive || ctx.plan_coordinator.is_some()) {
                let (release, released) = mpsc::channel();
                (Some(release), Some(released))
            } else {
                if let Some(slot) = slot {
                    slot.give();
                }
                (None, None)
            };
        let _ = sender.send(Event::Done(Submission {
            task: worker.index,
            workspace: worker.workspace,
            timing,
            result,
            plan_request,
            ready: Instant::now(),
            racer: Racer::Primary,
            slot_release,
        }));
        if let (Some(slot), Some(released)) = (slot, released) {
            let _ = released.recv();
            slot.give();
        }
    });
    Ok(())
}

/// While a racer's runner works in a persistent slot, record its process
/// group in the slot, so that a later run can stop it if this coordinator
/// dies without doing so (the slot's lock dies with the coordinator, and the
/// next run would otherwise reset a tree the orphan is still editing).
fn watch_slot_owner(race: &HedgeRace, run_dir: &Path, task: usize) {
    let workspaces = [
        run_dir.join(format!("agent-{}", task + 1)),
        run_dir.join(format!("agent-{}-rescue", task + 1)),
    ];
    let recorded: Mutex<[Option<(PathBuf, u32)>; 2]> = Mutex::new([None, None]);
    race.set_pid_observer(move |racer, pid| {
        let which = usize::from(racer == Racer::Rescue);
        let mut recorded = recorded.lock().unwrap_or_else(|p| p.into_inner());
        if let Some((slot_dir, old)) = recorded[which].take() {
            swarm_workspace::clear_slot_owner(&slot_dir, old);
        }
        let Some(pid) = pid else { return };
        let workspace = &workspaces[which];
        let Some(tree) = super::workspace::recorded_slot_tree(workspace) else {
            return;
        };
        if let Some(slot_dir) = swarm_workspace::slot_dir_of_tree(&tree) {
            if swarm_workspace::record_slot_owner(&slot_dir, pid).is_ok() {
                recorded[which] = Some((slot_dir, pid));
            }
        }
    });
}

fn tick_hedge<'scope, 'env>(
    scope: &'scope Scope<'scope, 'env>,
    shared: SharedRunRef<'env>,
    mut_run: &mut MutRunRef<'_>,
    ls: &mut LoopState,
    sender: &mpsc::Sender<Event>,
) -> io::Result<()> {
    if shared.options.assist.collaboration == crate::assist::Collaboration::Adaptive
        || shared.ctx.stopped()
        || ls.last_hedge_tick.elapsed() < Duration::from_millis(200)
    {
        return Ok(());
    }
    ls.last_hedge_tick = Instant::now();
    let mut triggers: Vec<(String, Option<String>)> = Vec::new();
    for (wid, (task_idx, ws)) in &ls.primary_workspaces {
        if ls.alive[*task_idx] > 0
            && rescue_allowed(
                ls.landed_tasks.contains(task_idx),
                ls.hedged_tasks.contains(task_idx),
            )
        {
            if let Some(hint) = control::consume_rescue_request(ws) {
                triggers.push((wid.clone(), Some(hint)));
            }
        }
    }
    for (wid, hint) in triggers {
        if let Some(&(task_idx, ref primary_ws)) = ls.primary_workspaces.get(&wid) {
            if !rescue_allowed(
                ls.landed_tasks.contains(&task_idx),
                ls.hedged_tasks.contains(&task_idx),
            ) {
                continue;
            }
            mut_run.metrics.hedges += 1;
            ls.hedged_tasks.insert(task_idx);
            let rescue_ws = shared
                .paths
                .directory
                .join(format!("agent-{}-rescue", task_idx + 1));
            let rescue_base = mut_run.tip.clone();
            let rescue_runner = shared.task_runners[task_idx].clone();
            let rescue_env = shared
                .slot_env
                .at(shared.task_count + shared.lane_count + 2 + task_idx);
            ls.alive[task_idx] += 1;
            let primary_ws = primary_ws.clone();
            let base_for_packet = shared.paths.base.clone();
            let race = ls.races.get(&task_idx).cloned();
            let sender = sender.clone();
            let task_path = Path::new(&shared.options.tasks[task_idx]);
            let event_log_clone = shared.event_log.clone();

            ls.active_workers += 1;
            let rescue_task_name = ls.task_names[task_idx].clone();
            let rescue_sandbox_config = ls.sandbox_config.clone();
            let mailbox = shared
                .mail
                .map(|mail| RunMailbox::start(mail, task_idx))
                .transpose()?;
            scope.spawn(move || {
                let mut timing = WorkerTiming::default();
                // `<rescue-workspace>/tree/.swarm` is where the rescue worker
                // looks for the packet before it sets up its own checkout.
                let patch_dst = rescue_ws.join("tree/.swarm/rescue.patch");
                // The primary's checkout is a persistent slot's tree when
                // slots are on, not `<workspace>/tree`.
                let mut rescue_framing = build_run_rescue_packet(
                    &worker_tree_path(&primary_ws),
                    &base_for_packet,
                    "",
                    shared
                        .options
                        .assist
                        .shared_notes()
                        .then(|| crate::assist::run_notes_path(&shared.paths.directory))
                        .as_deref(),
                    &patch_dst,
                    mailbox.is_some(),
                )
                .ok();
                if let Some(hint) = hint.filter(|hint| !hint.is_empty()) {
                    // An earlier rescue attempt may have left anything in
                    // this checkout, a symlink for `.swarm` included.
                    let rescue_tree = rescue_ws.join("tree");
                    if let Err(error) = fs::create_dir_all(&rescue_tree).and_then(|()| {
                        crate::worker_git::write_tree_file(
                            &rescue_tree,
                            RESCUE_HINT,
                            hint.as_bytes(),
                            false,
                        )
                    }) {
                        eprintln!("swarm: could not save the rescue hint: {error}");
                    }
                    rescue_framing
                        .get_or_insert_with(String::new)
                        .push_str(&format!("\nOperator hint: {hint}\n"));
                }
                let worker = Worker {
                    repo: &shared.paths.repo,
                    base: &rescue_base,
                    runner: &rescue_runner,
                    env: rescue_env,
                    task: task_path,
                    index: task_idx,
                    workspace: rescue_ws,
                    land: shared
                        .options
                        .land
                        .then_some(shared.paths.tip_file.as_path()),
                    objects_dir: &shared.paths.objects_dir,
                    objects_repo: &shared.integration.objects_repo,
                    integration_path: &shared.integration.path,
                    warm_manager: shared.warm_manager,
                    slot_pool: None,
                    swarm_config: shared.swarm_config,
                    sandbox_config: rescue_sandbox_config,
                    broker_sock: shared.broker_sock,
                    test_sock: shared.test_sock,
                    sidecars: shared.sidecars,
                    sidecars_root: shared.sidecars_root,
                    run_id: shared.run_id,
                    heavy_commands: shared.heavy_commands,
                    union_mode: shared.union_mode,
                    timeout: shared.options.timeout,
                    test_timeout: shared.options.test_timeout,
                    preserve_tmpdir: shared.preserve_tmpdir,
                    slots: None,
                    racer: Racer::Rescue,
                    race,
                    rescue_framing,
                    assist_opts: &shared.options.assist,
                    assist: Some(shared.assist),
                    task_name: rescue_task_name,
                    mailbox,
                    requeue_note: None,
                    plan_patch: None,
                    plan_revision: 0,
                    restore_from_objects: None,
                };
                let result = run_worker(
                    &worker,
                    &mut timing,
                    &sender,
                    &event_log_clone,
                    shared.ctx,
                    &mut None,
                );
                if let Some(race) = &worker.race {
                    race.finish_racer(Racer::Rescue);
                }
                drop(worker.mailbox);
                let _ = sender.send(Event::Done(Submission {
                    task: worker.index,
                    workspace: worker.workspace,
                    timing,
                    result,
                    ready: Instant::now(),
                    racer: Racer::Rescue,
                    plan_request: None,
                    slot_release: None,
                }));
            });
        }
    }
    Ok(())
}

/// Record in the cone ledger a landing that went through no gate lane (a
/// worker that finished without `.swarm/land`). Returns the tip's new version.
fn record_serial_landing(pool: &mut GatePool, cone: DepCone) -> u64 {
    // No lane has this index, so no lane is released.
    pool.release_lane(pool.lanes(), Some(cone))
        .unwrap_or_else(|| pool.tip_version())
}

/// The ledger version of the commit a `.swarm/land` request is based on.
/// A base that is the current tip is at the ledger's current version even if
/// no version was noted for it; any other unknown base has none, and its
/// worker is told the tip moved.
fn land_base_version(recorded: Option<u64>, base_is_tip: bool, tip_version: u64) -> Option<u64> {
    recorded.or(base_is_tip.then_some(tip_version))
}

fn lane_verification_base<'a>(workspace: &Path, tips: &'a [String], fallback: &'a str) -> &'a str {
    // Coordinator state: a copy in the agent directory would let the worker
    // choose how much of the landed work its own gate re-verifies.
    let initial_base = super::workspace::initial_base(workspace);
    tips.iter()
        .find(|tip| tip.as_str() == initial_base)
        .map_or(fallback, String::as_str)
}

fn lane_accept_tasks(
    tips: &[String],
    landed_tip_tasks: &HashMap<String, usize>,
    verification_base: &str,
    task: usize,
) -> Vec<usize> {
    // A composition can make an intervening task's passing acceptance check fail.
    let mut tasks = tips
        .iter()
        .rev()
        .take_while(|tip| tip.as_str() != verification_base)
        .filter_map(|tip| landed_tip_tasks.get(tip).copied())
        .collect::<Vec<_>>();
    tasks.reverse();
    tasks.push(task);
    tasks
}

/// When `[git] incremental_publish = true` is enabled alongside a
/// `--publish-policy`, advance the target branch (or stage ref) immediately
/// whenever `verified-watermark` advances cleanly during a long run.
pub(super) fn maybe_incremental_publish(shared: SharedRunRef<'_>, mut_run: &mut MutRunRef<'_>) {
    let verified_sha = mut_run.verified_watermark.as_str();
    let enabled = shared
        .swarm_config
        .is_some_and(|c| c.git.incremental_publish);
    if !enabled || !shared.target_existed || verified_sha == mut_run.last_published_sha.as_str() {
        return;
    }
    // Defer branch and stage updates until the combined diff passes its audit.
    if shared.options.effective_mutation_config().mode == crate::mutation::MutationMode::Enforce {
        return;
    }
    let Some(policy) = shared.options.publish_policy else {
        return;
    };
    if shared
        .integration
        .sync_commit_to_objects(verified_sha)
        .is_err()
    {
        return;
    }
    let publisher = CasPublisher::new(
        &shared.paths.repo,
        Some(shared.integration.objects_repo.clone()),
        crate::publish::run_ref_id(&shared.paths.directory),
        policy,
    );
    match publisher.publish_once(
        shared.options.branch,
        mut_run.last_published_sha,
        verified_sha,
    ) {
        Ok(PublishOutcome::Published { new_sha, .. }) => {
            mut_run.last_published_sha.clone_from(&new_sha);
            shared.event_log.publish_event(
                policy.as_str(),
                shared.options.branch,
                "incremental_published",
                &new_sha,
                "watermark advanced",
            );
            let _ = record(
                mut_run.report,
                &format!(
                    "# incremental_published\t{}\t{new_sha}",
                    shared.options.branch
                ),
            );
        }
        Ok(PublishOutcome::Staged {
            ref_name,
            tip_sha,
            reason,
        }) => {
            shared.event_log.publish_event(
                policy.as_str(),
                &ref_name,
                "incremental_staged",
                &tip_sha,
                &reason,
            );
        }
        Ok(PublishOutcome::CasConflict { observed_tip }) => {
            shared.event_log.publish_event(
                policy.as_str(),
                shared.options.branch,
                "incremental_cas_deferred",
                &observed_tip,
                "target moved; will rebase+reverify at run end",
            );
        }
        Err(_) => {}
    }
}

fn finish_single_landing(
    shared: SharedRunRef<'_>,
    mut_run: &mut MutRunRef<'_>,
    ls: &mut LoopState,
    task: usize,
    _agent: Duration,
) -> io::Result<()> {
    mut_run.verified_watermark.clone_from(mut_run.tip);
    mut_run.tips.push(mut_run.tip.clone());
    shared.integration.record_promoted(mut_run.tip);
    publish_tip(&shared.paths.tip_file, mut_run.tip)?;
    if let Some(wm) = shared.warm_manager {
        let _ = wm
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .publish_tip(mut_run.tip, &shared.integration.path);
    }
    ls.landed_tasks.insert(task);
    ls.held_racer_failures.remove(&task);
    mut_run.metrics.landed += 1;
    Ok(())
}

fn handle_gate_lane_done(
    shared: SharedRunRef<'_>,
    mut_run: &mut MutRunRef<'_>,
    ls: &mut LoopState,
    integrity: &mut IntegrityState<'_>,
    mut done: GateLaneDone,
    events_batch: &mut Vec<Option<Event>>,
) -> io::Result<()> {
    ls.active_lanes = ls.active_lanes.saturating_sub(1);
    let worker_id = format!("agent-{}", done.request.task + 1);
    let task_path = Path::new(&shared.options.tasks[done.request.task]);
    let reply = if shared.ctx.stopped() {
        ls.gate_pool.release_lane(done.lane_id, None);
        "error".to_owned()
    } else if ls.landed_tasks.contains(&done.request.task)
        || ls.self_landers.contains(&done.request.workspace)
    {
        ls.gate_pool.release_lane(done.lane_id, None);
        "done".to_owned()
    } else if let Ok(gate_outcome) = &mut done.outcome {
        // Recompose onto current `tip` if another disjoint lane advanced `tip`.
        let recomposed = done.lane_base_tip != *mut_run.tip;
        let merge_started = Instant::now();
        let final_commit = if recomposed {
            compose_commit_on_tip(
                &shared.integration.objects_repo,
                &done.lane_base_tip,
                mut_run.tip,
                &done.merged_commit,
            )
        } else {
            Ok(Some(done.merged_commit.clone()))
        };
        let merge_elapsed = done.merge_elapsed + merge_started.elapsed();
        match final_commit {
            Err(error) => {
                ls.gate_pool.release_lane(done.lane_id, None);
                contain(
                    &shared.integration.path,
                    mut_run.tip,
                    &done.request.workspace,
                    &error,
                    shared.ctx,
                );
                "error".to_owned()
            }
            Ok(None) => {
                ls.gate_pool.release_lane(done.lane_id, None);
                "moved".to_owned()
            }
            Ok(Some(rebased_commit)) => {
                let tree = &shared.integration.path;
                let mut test_elapsed = done.test_elapsed;
                let integrity_res = reset(tree, &rebased_commit, shared.ctx).and_then(|()| {
                    if recomposed {
                        let origin = super::workspace::initial_base(&done.request.workspace);
                        let ssi_base = if origin.is_empty() {
                            done.lane_base_tip.as_str()
                        } else {
                            origin.as_str()
                        };
                        let ssi_check = integrity.check_ssi_candidate(
                            tree,
                            &done.request.workspace,
                            &worker_id,
                            ssi_base,
                            mut_run.tip.as_str(),
                            rebased_commit.as_str(),
                            mut_run.tip,
                        );
                        let mut ssi_note = None;
                        if let Some(hazard) = ssi_check.hazard {
                            if integrity.ssi_mode() == SsiMode::Strict {
                                integrity.acknowledge_ssi_tip(&done.request.workspace);
                                return Ok(Err(("ssi", hazard.summary)));
                            }
                            ssi_note = Some(hazard.summary);
                        }
                        // The old lane verdict describes a different tree. Hold the
                        // current tip steady and run the full gate on the composition.
                        let accept_tasks = lane_accept_tasks(
                            mut_run.tips,
                            &ls.landed_tip_tasks,
                            &done.verification_base,
                            done.request.task,
                        );
                        let full_gate = Gate {
                            tip: Some(&done.verification_base),
                            tier: GateTier::Full,
                            env: shared.slot_env.at(shared.task_count + 1 + done.lane_id),
                            affected: false,
                            accept_tasks: AcceptSel::Many(&accept_tasks),
                            force_full: true,
                            ..shared.gate
                        };
                        let started = Instant::now();
                        *gate_outcome = test(
                            tree,
                            &rebased_commit,
                            full_gate,
                            &done.request.workspace.join("test.log"),
                            shared.ctx,
                        )?;
                        test_elapsed += started.elapsed();
                        if !gate_outcome.passed {
                            let mut detail = lane_failure_detail(
                                &done.request.workspace,
                                tree,
                                mut_run.tip,
                                gate_outcome,
                            );
                            if let Some(note) = ssi_note {
                                detail = format!("{note}\n\n{detail}");
                            }
                            return Ok(Err(("tests", detail)));
                        }
                        reset(tree, &rebased_commit, shared.ctx)?;
                    }
                    integrity.verify_candidate(
                        tree,
                        &done.request.workspace,
                        &worker_id,
                        mut_run.tip,
                        &rebased_commit,
                        None,
                        Some(gate_outcome),
                        shared.warm_manager,
                        shared.ctx,
                    )
                });
                match integrity_res {
                    Err(error) => {
                        ls.gate_pool.release_lane(done.lane_id, None);
                        contain(
                            &shared.integration.path,
                            mut_run.tip,
                            &done.request.workspace,
                            &error,
                            shared.ctx,
                        );
                        "error".to_owned()
                    }
                    Ok(Err((kind, detail))) => {
                        let _ = reset(&shared.integration.path, mut_run.tip, shared.ctx);
                        ls.gate_pool.release_lane(done.lane_id, None);
                        let msg = format!("{kind}\n{detail}");
                        msg
                    }
                    Ok(Ok(())) => {
                        let won_race = integrity.commit_accepted_change(
                            shared.integration,
                            mut_run.tip,
                            &worker_id,
                            task_path,
                            &rebased_commit,
                            ls.races
                                .get(&done.request.task)
                                .map(|race| (race.as_ref(), done.request.racer)),
                            gate_outcome.manifest.as_ref(),
                            "land",
                            None,
                            done.request.timing.agent.as_secs_f64(),
                            test_elapsed.as_secs_f64(),
                        )?;
                        if !won_race {
                            let _ = reset(&shared.integration.path, mut_run.tip, shared.ctx);
                            ls.gate_pool.release_lane(done.lane_id, None);
                            "done".to_owned()
                        } else {
                            finish_single_landing(
                                shared,
                                mut_run,
                                ls,
                                done.request.task,
                                done.request.timing.agent,
                            )?;
                            ls.self_landers.insert(done.request.workspace.clone());
                            ls.landed_tip_tasks
                                .insert(mut_run.tip.clone(), done.request.task);
                            if let Some(new_ver) =
                                ls.gate_pool.release_lane(done.lane_id, Some(done.cone))
                            {
                                ls.tip_versions.insert(mut_run.tip.clone(), new_ver);
                            }

                            mut_run.metrics.submitted += 1;
                            mut_run.metrics.self_landed += 1;
                            mut_run.metrics.agent_total += done.request.timing.agent.as_secs_f64();
                            let mut outcome = Outcome::new("accepted");
                            outcome.resolution = "land";
                            outcome.merge = merge_elapsed;
                            outcome.test = test_elapsed;
                            outcome.commit = mut_run.tip.clone();
                            record_row(
                                mut_run.report,
                                &done.request.workspace,
                                &done.request.timing,
                                0.0,
                                &outcome,
                            )?;
                            maybe_incremental_publish(shared, mut_run);
                            "landed".to_owned()
                        }
                    }
                }
            }
        }
    } else {
        ls.gate_pool.release_lane(done.lane_id, None);
        let msg = format!("tests\n{}", done.outcome.unwrap_err());
        msg
    };
    let _ = done.request.reply.send(reply);

    // Wake deferred lands now that a lane opened.
    if !ls.deferred_lands.is_empty() {
        for req in ls.deferred_lands.drain(..) {
            events_batch.push(Some(Event::Land(req)));
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn record_land_rejection_loop(
    loops: &mut HashMap<usize, crate::repair_digest::LoopDetector>,
    task: usize,
    reply: &str,
) -> bool {
    if matches!(reply, "moved" | "done" | "empty" | "landed" | "error") {
        return false;
    }
    let normalized =
        crate::repair_digest::extract_failure_digest(reply, 4, 512).render_repair_brief(512);
    let signature = if normalized.is_empty() {
        reply.trim()
    } else {
        &normalized
    };
    loops
        .entry(task)
        .or_insert_with(|| crate::repair_digest::LoopDetector::new(3))
        .record_failure("land", 1, signature)
}

#[allow(clippy::too_many_arguments)]
fn handle_land<'scope, 'env>(
    scope: &'scope Scope<'scope, 'env>,
    shared: SharedRunRef<'env>,
    mut_run: &mut MutRunRef<'_>,
    ls: &mut LoopState,
    integrity: &mut IntegrityState<'_>,
    train_rt: Option<&mut TrainRuntime>,
    request: LandRequest,
    sender: &mpsc::Sender<Event>,
) -> io::Result<()> {
    mut_run.metrics.land_calls += 1;
    shared.budget.check(shared.ctx);
    let worker_id = format!("agent-{}", request.task + 1);
    shared
        .event_log
        .land_attempt(&worker_id, mut_run.metrics.land_calls);
    if shared.ctx.stopped() {
        let _ = request.reply.send("error".to_owned());
        return Ok(());
    }
    if ls.landed_tasks.contains(&request.task) || ls.self_landers.contains(&request.workspace) {
        let _ = request.reply.send("done".to_owned());
        return Ok(());
    }

    if let Some(tr) = train_rt {
        return tr.enqueue_land_request(shared, mut_run, request);
    }

    if ls.use_lane_pool {
        let started = Instant::now();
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

        // With persistent slots the worker's checkout is the slot's tree.
        let worker_tree = worker_tree_path(&request.workspace);
        let cone = match integrity.dependency_cone(&worker_tree, &worker_base, &candidate) {
            Ok(cone) => cone,
            Err(error) => {
                contain(
                    &shared.integration.path,
                    mut_run.tip,
                    &request.workspace,
                    &error,
                    shared.ctx,
                );
                let _ = request.reply.send("error".to_owned());
                return Ok(());
            }
        };
        let base_ver = land_base_version(
            ls.tip_versions.get(&worker_base).copied(),
            worker_base == *mut_run.tip,
            ls.gate_pool.tip_version(),
        );
        let acquired = base_ver.map(|bv| ls.gate_pool.try_acquire_disjoint(bv, &cone));

        match acquired {
            Some(Ok(lane_id)) => {
                let merged_commit = if worker_base == *mut_run.tip {
                    Ok(Some(candidate.clone()))
                } else {
                    compose_commit_on_tip(
                        &shared.integration.objects_repo,
                        &worker_base,
                        mut_run.tip,
                        &candidate,
                    )
                };
                match merged_commit {
                    Ok(Some(mc)) => {
                        let lane_base_tip = mut_run.tip.clone();
                        let origin = super::workspace::initial_base(&request.workspace);
                        let ssi_base = if origin.is_empty() {
                            worker_base.as_str()
                        } else {
                            origin.as_str()
                        };
                        let ssi_check = integrity.check_ssi_candidate(
                            &shared.integration.objects_repo,
                            &request.workspace,
                            &worker_id,
                            ssi_base,
                            &lane_base_tip,
                            &mc,
                            mut_run.tip,
                        );
                        let mut ssi_force_full = false;
                        if let Some(hazard) = ssi_check.hazard {
                            if integrity.ssi_mode() == SsiMode::Strict {
                                ls.gate_pool.release_lane(lane_id, None);
                                integrity.acknowledge_ssi_tip(&request.workspace);
                                let mut msg = format!("ssi\n{}", hazard.summary);
                                if record_land_rejection_loop(
                                    &mut ls.land_loops,
                                    request.task,
                                    &msg,
                                ) {
                                    eprintln!("swarm: {worker_id}: identical land failure repeated; loop watchdog triggered");
                                    msg.push_str("\n[loop watchdog] Identical failure repeated; change approach or stop rather than repeating the same edit.");
                                }
                                let _ = request.reply.send(msg);
                                return Ok(());
                            }
                            ssi_force_full = true;
                        }
                        let merge_elapsed = started.elapsed();
                        let verification_base =
                            lane_verification_base(&request.workspace, mut_run.tips, &worker_base);
                        let accept_tasks = lane_accept_tasks(
                            mut_run.tips,
                            &ls.landed_tip_tasks,
                            verification_base,
                            request.task,
                        );
                        let gate = Gate {
                            affected: !ssi_force_full
                                && shared.gate.affected
                                && verification_base == lane_base_tip,
                            force_full: shared.gate.force_full || ssi_force_full,
                            ..shared.gate
                        };
                        ls.active_lanes += 1;
                        spawn_gate_lane(
                            scope,
                            LaneSpawn {
                                lane_id,
                                task_count: shared.task_count,
                                request,
                                verification_base: verification_base.to_owned(),
                                merged_commit: mc,
                                lane_base_tip,
                                cone,
                                merge_elapsed,
                                gate,
                                accept_tasks,
                                repo: &shared.paths.repo,
                                objects_dir: &shared.paths.objects_dir,
                                integration_path: &shared.integration.path,
                                directory: &shared.paths.directory,
                                warm_manager: shared.warm_manager,
                                sender: sender.clone(),
                                ctx: shared.ctx,
                            },
                        );
                    }
                    Ok(None) => {
                        ls.gate_pool.release_lane(lane_id, None);
                        let _ = request.reply.send("moved".to_owned());
                    }
                    Err(err) => {
                        ls.gate_pool.release_lane(lane_id, None);
                        contain(
                            &shared.integration.path,
                            mut_run.tip,
                            &request.workspace,
                            &err,
                            shared.ctx,
                        );
                        let _ = request.reply.send("error".to_owned());
                    }
                }
            }
            _ => {
                if ls.active_lanes > 0 && worker_base == *mut_run.tip {
                    ls.deferred_lands.push(request);
                } else {
                    let _ = request.reply.send("moved".to_owned());
                }
            }
        }
        return Ok(());
    }

    // Standard serial `--land` path (one gate lane).
    let task_path = Path::new(&shared.options.tasks[request.task]);
    let verdict = land(
        &shared.integration.path,
        &request.workspace,
        &worker_id,
        mut_run.tip,
        Gate {
            accept_tasks: AcceptSel::One(request.task),
            ..shared.gate
        },
        task_path,
        integrity,
        shared.warm_manager,
        shared.ctx,
    );
    let reply = match verdict {
        Err(error) => {
            contain(
                &shared.integration.path,
                mut_run.tip,
                &request.workspace,
                &error,
                shared.ctx,
            );
            "error".to_owned()
        }
        Ok(Landing::Landed(outcome)) => {
            ls.land_loops.remove(&request.task);
            let won_race = integrity.commit_accepted_change(
                shared.integration,
                mut_run.tip,
                &worker_id,
                task_path,
                &outcome.commit,
                ls.races
                    .get(&request.task)
                    .map(|race| (race.as_ref(), request.racer)),
                outcome.manifest.as_ref(),
                outcome.resolution,
                None,
                request.timing.agent.as_secs_f64(),
                outcome.test.as_secs_f64(),
            )?;
            if !won_race {
                let _ = reset(&shared.integration.path, mut_run.tip, shared.ctx);
                "done".to_owned()
            } else {
                finish_single_landing(shared, mut_run, ls, request.task, request.timing.agent)?;
                ls.self_landers.insert(request.workspace.clone());

                mut_run.metrics.submitted += 1;
                mut_run.metrics.self_landed += 1;
                mut_run.metrics.agent_total += request.timing.agent.as_secs_f64();
                record_row(
                    mut_run.report,
                    &request.workspace,
                    &request.timing,
                    0.0,
                    &outcome,
                )?;
                maybe_incremental_publish(shared, mut_run);
                "landed".to_owned()
            }
        }
        Ok(Landing::Refused(mut reply)) => {
            if record_land_rejection_loop(&mut ls.land_loops, request.task, &reply) {
                eprintln!(
                    "swarm: {worker_id}: identical land failure repeated; loop watchdog triggered"
                );
                reply.push_str("\n[loop watchdog] Identical failure repeated; change approach or stop rather than repeating the same edit.");
            }
            reply
        }
    };
    let _ = request.reply.send(reply);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn handle_worker_done(
    shared: SharedRunRef<'_>,
    mut_run: &mut MutRunRef<'_>,
    ls: &mut LoopState,
    integrity: &mut IntegrityState<'_>,
    train_rt: Option<&mut TrainRuntime>,
    scheduler: Option<&mut DagScheduler>,
    mut submission: Submission,
) -> io::Result<()> {
    let slot_release = submission.slot_release.take();
    ls.active_workers = ls.active_workers.saturating_sub(1);
    ls.alive[submission.task] = ls.alive[submission.task].saturating_sub(1);
    shared.budget.check(shared.ctx);
    let worker_id = format!("agent-{}", submission.task + 1);
    shared
        .budget
        .note_finished(submission.task, &submission.workspace);
    let mut scheduler = scheduler;
    if let Some(scheduler) = scheduler.as_deref_mut() {
        if let Some(request) = submission.plan_request.take() {
            if super::plan::handle_worker_proposal(
                shared,
                mut_run,
                ls,
                scheduler,
                &mut submission,
                *request,
            )? {
                return Ok(());
            }
        } else if apply_accepted_proposal(shared, mut_run, ls, scheduler, &mut submission) {
            return Ok(());
        }
    }
    drop(slot_release);
    // A worker that landed itself, or was hedged out by its winning sibling,
    // already has its row or needs no rejection row.
    if matches!(submission.result, Ok(Worked::Landed | Worked::HedgedOut)) {
        return Ok(());
    }
    if ls.landed_tasks.contains(&submission.task) {
        return Ok(());
    }
    let queued = submission.ready.elapsed();
    let task_is_hedged = ls.hedged_tasks.contains(&submission.task);
    // The other racer of a hedged task: still running, or finished with its
    // submission waiting for a gate train.
    let sibling_in_play = ls.alive[submission.task] > 0
        || train_rt
            .as_ref()
            .is_some_and(|tr| tr.has_rider_for(submission.task));
    if let Some(scheduler) = scheduler {
        if shared.options.assist.collaboration != crate::assist::Collaboration::Adaptive
            && !matches!(submission.result, Ok(Worked::Rejected(_)))
            && may_requeue_blocked(
                submission.racer == Racer::Primary,
                task_is_hedged,
                shared.ctx.stopped(),
                matches!(submission.result, Ok(Worked::Killed)),
            )
            && try_requeue_blocked(shared, mut_run, ls, scheduler, &submission)?
        {
            return Ok(());
        }
    }
    let mut goal_rejection = None;
    let mut outcome = match submission.result {
        Ok(Worked::Landed | Worked::HedgedOut) => return Ok(()),
        Ok(Worked::Rejected(reason)) => {
            let reason = reason.replace(char::is_control, " ");
            eprintln!("swarm: rejected {worker_id} before integration: {reason}");
            goal_rejection = Some(reason);
            Outcome::new("integration_error")
        }
        // Nothing more is tested or landed once the run is interrupted.
        Ok(Worked::Commit(_)) if shared.ctx.stopped() => Outcome::new("interrupted"),
        Ok(Worked::Commit(commit))
            if !git(
                &worker_tree_path(&submission.workspace),
                &["rev-parse", &format!("{commit}~1")],
            )
            .or_else(|_| {
                git(
                    &shared.integration.objects_repo,
                    &["rev-parse", &format!("{commit}~1")],
                )
            })
            .is_ok_and(|parent| mut_run.tips.contains(&parent)) =>
        {
            let error = io::Error::other("submission is not based on a commit of this run");
            contain(
                &shared.integration.path,
                mut_run.tip,
                &submission.workspace,
                &error,
                shared.ctx,
            );
            Outcome::new("worker_failed").with_detail(&error.to_string())
        }
        Ok(Worked::Commit(commit)) => {
            mut_run.metrics.submitted += 1;
            if let Some(tr) = train_rt {
                tr.enqueue_submission(
                    shared,
                    submission.task,
                    submission.workspace,
                    submission.timing,
                    submission.ready,
                    commit,
                    submission.racer,
                )?;
                return Ok(());
            }
            let task_path = Path::new(&shared.options.tasks[submission.task]);
            let verification_base = ls
                .use_lane_pool
                .then(|| lane_verification_base(&submission.workspace, mut_run.tips, mut_run.tip))
                .filter(|base| *base != mut_run.tip.as_str());
            let combined_accept_tasks = verification_base.map(|base| {
                lane_accept_tasks(mut_run.tips, &ls.landed_tip_tasks, base, submission.task)
            });
            let gate_env = if ls.use_lane_pool {
                shared
                    .slot_env
                    .at(shared.task_count + shared.lane_count + 1)
            } else {
                shared.gate.env
            };
            let mut policy = shared.submission_policy(
                submission.task,
                Gate {
                    tip: verification_base,
                    env: gate_env,
                    affected: shared.gate.affected && verification_base.is_none(),
                    accept_tasks: combined_accept_tasks
                        .as_deref()
                        .map_or(AcceptSel::One(submission.task), AcceptSel::Many),
                    ..shared.gate
                },
            );
            policy.adaptive_paths = super::plan::assignment_paths(ls, submission.task);
            let mut outcome = integrate(
                &shared.integration.path,
                &submission.workspace,
                &worker_id,
                mut_run.tip,
                &commit,
                &policy,
                integrity,
                shared.ctx,
            )
            .unwrap_or_else(|error| {
                if shared.ctx.goal.is_some() {
                    goal_rejection = Some(error.to_string().replace(['\t', '\r', '\n'], " "));
                }
                contain(
                    &shared.integration.path,
                    mut_run.tip,
                    &submission.workspace,
                    &error,
                    shared.ctx,
                );
                Outcome::new("integration_error")
            });
            if shared.ctx.stopped() && outcome.label != "accepted" {
                // Its test or repair run was cut short.
                outcome = Outcome::new("interrupted");
            }
            if outcome.label == "accepted" {
                let old_tip = mut_run.tip.clone();
                let won_race = integrity.commit_accepted_change(
                    shared.integration,
                    mut_run.tip,
                    &worker_id,
                    task_path,
                    &outcome.commit,
                    ls.races
                        .get(&submission.task)
                        .map(|race| (race.as_ref(), submission.racer)),
                    outcome.manifest.as_ref(),
                    outcome.resolution,
                    None,
                    submission.timing.agent.as_secs_f64(),
                    outcome.test.as_secs_f64(),
                )?;
                if !won_race {
                    let _ = reset(&shared.integration.path, mut_run.tip, shared.ctx);
                    return Ok(());
                }
                finish_single_landing(
                    shared,
                    mut_run,
                    ls,
                    submission.task,
                    submission.timing.agent,
                )?;
                if ls.use_lane_pool {
                    ls.landed_tip_tasks
                        .insert(mut_run.tip.clone(), submission.task);
                    // This landing used no gate lane. Without a ledger
                    // version for the new tip, every later `.swarm/land`
                    // based on it would be told the tip moved.
                    let cone = integrity.dependency_cone(
                        &shared.integration.path,
                        &old_tip,
                        mut_run.tip,
                    )?;
                    let version = record_serial_landing(&mut ls.gate_pool, cone);
                    ls.tip_versions.insert(mut_run.tip.clone(), version);
                }

                mut_run.metrics.unioned += usize::from(outcome.resolution.contains("union"));
                mut_run.metrics.structural_merges += usize::from(outcome.structural_hunks > 0);
                mut_run.metrics.repaired += usize::from(outcome.resolution.ends_with("repair"));
            } else if shared.options.restore_failed_edits && outcome.label == "tests_failed" {
                let _ = fetch_submission(&shared.integration.objects_repo, &submission.workspace);
                super::submission::save_failed_candidate(
                    &shared.integration.objects_repo,
                    submission.task,
                    &commit,
                );
            }
            mut_run.metrics.conflicts += usize::from(outcome.conflicted);
            outcome
        }
        Ok(Worked::Nothing) => {
            let gate = Gate {
                env: if ls.use_lane_pool {
                    shared
                        .slot_env
                        .at(shared.task_count + shared.lane_count + 1)
                } else {
                    shared.gate.env
                },
                accept_tasks: AcceptSel::One(submission.task),
                ..shared.gate
            };
            verify_no_changes(
                &shared.integration.path,
                mut_run.tip,
                &submission.workspace,
                gate,
                shared.ctx,
            )
        }
        Ok(Worked::Killed) => {
            // Stopped by the task's own `budget_usd`, or by an operator.
            let reason = shared.budget.task_stop_reason(&submission.workspace);
            if let Some(reason) = &reason {
                let _ = crate::worker_git::write_no_follow(
                    &submission.workspace.join("worker-error.log"),
                    format!("{reason}\n"),
                );
            }
            Outcome::new(killed_worker_label(reason.is_some()))
                .with_detail(reason.as_deref().unwrap_or_default())
        }
        Err(error) => {
            let _ = fs::create_dir_all(&submission.workspace);
            let _ = crate::worker_git::write_no_follow(
                &submission.workspace.join("worker-error.log"),
                format!("{error}\n"),
            );
            let label = failed_worker_label(shared.ctx.stopped());
            if label == "worker_failed" {
                Outcome::new(label).with_detail(&error.to_string())
            } else {
                Outcome::new(label)
            }
        }
    };

    // If one racer of a hedged task failed while the other can still land
    // the task, hold the failure row until that one lands or also fails.
    if hold_failure_for_sibling(task_is_hedged, sibling_in_play, outcome.label) {
        ls.held_racer_failures.insert(
            submission.task,
            (
                submission.workspace,
                submission.timing,
                outcome,
                queued.as_secs_f64(),
            ),
        );
        return Ok(());
    }

    mut_run.metrics.agent_total += submission.timing.agent.as_secs_f64();
    mut_run.metrics.queue_max = mut_run.metrics.queue_max.max(queued.as_secs_f64());
    if !outcome_satisfies_task(outcome.label) {
        mut_run.metrics.rejected += 1;
        if outcome.label == "tests_failed" && !outcome.accept_failed.is_empty() {
            // A rescue worker has its own directory and results row.
            let agent = submission
                .workspace
                .file_name()
                .unwrap_or_default()
                .to_string_lossy();
            let log = format!("{agent}/{}", outcome.test_log);
            let full_log = submission.workspace.join(outcome.test_log);
            outcome.detail = format!("Acceptance check failed (see {log})");
            for &task in &outcome.accept_failed {
                if let Some(command) = shared.assist.accept_for(task) {
                    eprintln!(
                        "swarm: {}: acceptance check failed: `{command}` (see {})",
                        ls.task_names[task],
                        full_log.display()
                    );
                }
            }
            // The PR may be shared. Keep commands and local paths on stderr.
            shared
                .event_log
                .block_rejected(&agent, outcome.label, &outcome.detail);
        } else if outcome.label == "tests_failed" {
            let log = submission.workspace.join(outcome.test_log);
            if outcome.detail.is_empty() && log.is_file() {
                outcome.detail = format!("Test gate failed (see {worker_id}/{})", outcome.test_log);
                eprintln!(
                    "swarm: {}: test gate failed (see {})",
                    ls.task_names[submission.task],
                    log.display()
                );
            } else if !outcome.detail.is_empty() {
                eprintln!(
                    "swarm: {}: {}",
                    ls.task_names[submission.task], outcome.detail
                );
            }
        }
    } else {
        ls.satisfied.insert(submission.task);
    }
    // Only report failures that stand for the task, after the sibling check.
    report_worker_failure(
        &ls.task_names[submission.task],
        &submission.workspace,
        &outcome,
    );
    ls.held_racer_failures.remove(&submission.task);
    record_row(
        mut_run.report,
        &submission.workspace,
        &submission.timing,
        queued.as_secs_f64(),
        &outcome,
    )?;
    if outcome.label == "accepted" {
        maybe_incremental_publish(shared, mut_run);
    }
    if let Some(reason) = goal_rejection {
        record(
            mut_run.report,
            &format!("# task_final\t{worker_id}\t{}\t\t{reason}", outcome.label),
        )?;
    }
    Ok(())
}

/// Keep `<run-dir>/task-names` current for `.swarm/blocked-on`.
pub(super) fn write_task_names(run_dir: &Path, names: &[String]) {
    let text: String = names
        .iter()
        .filter(|name| !name.is_empty())
        .map(|name| format!("{name}\n"))
        .collect();
    let _ = fs::write(run_dir.join("task-names"), text);
}

fn requeue_note(intro: &str, has_patch: bool) -> String {
    let recovery = if has_patch {
        "Your earlier edits are saved in `.swarm/rescue.patch`; reuse them with `git apply --3way .swarm/rescue.patch` if they still fit."
    } else {
        "You had made no edits yet."
    };
    format!(
        "{intro} That task has now landed, and your checkout starts from the shared branch that contains it. {recovery} You cannot pause again: finish the task now.\n"
    )
}

fn apply_accepted_proposal(
    shared: SharedRunRef<'_>,
    mut_run: &mut MutRunRef<'_>,
    ls: &mut LoopState,
    scheduler: &mut DagScheduler,
    submission: &mut Submission,
) -> bool {
    let Some(coordinator) = shared.ctx.plan_coordinator.as_ref() else {
        return false;
    };
    let task = submission.task;
    if submission.racer != Racer::Primary {
        return false;
    }
    let restarted = ls.requeues[task] > 0;
    let Some(request) = coordinator.proposal(PlanRequester {
        task,
        name: &ls.task_names[task],
        revision: ls.plan.revision,
        restarted,
    }) else {
        return false;
    };
    match commit_proposal(shared, mut_run, ls, scheduler, submission, &request) {
        Ok((parked, outcome)) => {
            coordinator.resolved(&request.operation_id, outcome);
            parked
        }
        Err(reason) => {
            refuse_proposal(shared, submission, request.proposal.blocking, &reason);
            coordinator.resolved(&request.operation_id, ApplyOutcome::Refused(reason));
            false
        }
    }
}

pub(super) fn refuse_proposal(
    shared: SharedRunRef<'_>,
    submission: &mut Submission,
    required: bool,
    reason: &str,
) {
    if required && matches!(submission.result, Ok(Worked::Commit(_) | Worked::Nothing)) {
        submission.result = Ok(Worked::Rejected(format!("plan request refused: {reason}")));
    }
    shared.event_log.worker_phase(
        &format!("agent-{}", submission.task + 1),
        "plan_refused",
        reason,
    );
}

pub(super) fn commit_proposal(
    shared: SharedRunRef<'_>,
    mut_run: &mut MutRunRef<'_>,
    ls: &mut LoopState,
    scheduler: &mut DagScheduler,
    submission: &Submission,
    request: &AcceptedProposal,
) -> Result<(bool, ApplyOutcome), String> {
    let task = submission.task;
    if let Some(revision) = ls.plan.committed(task, request)? {
        return Ok((false, ApplyOutcome::AlreadyCommitted { revision }));
    }
    let restarted = ls.requeues[task] > 0;
    check_plan_request(shared, ls, submission)?;
    let (change, projected) = ls.plan.prepare(
        request,
        task,
        &ls.task_names,
        restarted,
        submission.timing.agent,
        scheduler,
    )?;
    if change.added.is_some() && shared.ctx.goal.is_some() {
        return Err("the pinned goal has no authorized assignment for a new task".to_owned());
    }
    let directory = &shared.paths.directory;
    change
        .stage(directory)
        .map_err(|e| format!("could not prepare plan operation: {e}"))?;
    if change.parked.is_some() {
        if let Ok(Worked::Commit(commit)) = &submission.result {
            crate::worker_git::require_object_id(commit, "parked submission")
                .and_then(|()| {
                    git(
                        &shared.integration.objects_repo,
                        &[
                            "update-ref",
                            &format!("refs/swarm/plan-drafts/agent-{}", task + 1),
                            commit,
                        ],
                    )
                })
                .map_err(|e| format!("could not retain the requesting task's draft: {e}"))?;
        }
        let patch = partial_patch(shared, submission)
            .map_err(|e| format!("could not save earlier edits: {e}"))?;
        store_patch(directory, &change, &patch)
            .map_err(|e| format!("could not save earlier edits: {e}"))?;
    }
    if let Some(added) = &change.added {
        write_proposed_task(shared, request, added.slot)?;
    }
    check_plan_limits(shared, submission)?;
    change
        .commit(directory)
        .map_err(|e| format!("could not commit plan revision: {e}"))?;
    let revision = change.revision;
    *scheduler = projected;
    if let Some(added) = &change.added {
        register_spawn(shared, ls, added.slot, &added.name, task, &added.deps);
    }
    let parked = change.parked.is_some();
    if let Some(park) = &change.parked {
        mark_parked(shared, mut_run, ls, submission, park.after);
    }
    ls.plan.revision = revision;
    ls.plan.changes.push(change);
    Ok((parked, ApplyOutcome::Committed { revision }))
}

pub(super) fn check_plan_request(
    shared: SharedRunRef<'_>,
    ls: &LoopState,
    submission: &Submission,
) -> Result<(), String> {
    let task = submission.task;
    if ls.hedged_tasks.contains(&task)
        || ls.landed_tasks.contains(&task)
        || ls.satisfied.contains(&task)
        || !matches!(submission.result, Ok(Worked::Commit(_) | Worked::Nothing))
    {
        return Err("requester has no eligible primary submission for a plan change".to_owned());
    }
    check_plan_limits(shared, submission)
}

fn check_plan_limits(shared: SharedRunRef<'_>, submission: &Submission) -> Result<(), String> {
    shared.budget.check(shared.ctx);
    if let Some(reason) = shared.budget.task_stop_reason(&submission.workspace) {
        return Err(reason);
    }
    if shared.ctx.stopped() {
        return Err("run is stopping or its deadline or cost cap has been reached".into());
    }
    if let Some(reason) = shared.budget.plan_limit_refusal(submission.task) {
        return Err(reason);
    }
    if shared
        .options
        .timeout
        .is_some_and(|limit| submission.timing.agent >= limit)
    {
        return Err("requester's original runner time limit is exhausted".into());
    }
    Ok(())
}

fn partial_patch(shared: SharedRunRef<'_>, submission: &Submission) -> io::Result<Vec<u8>> {
    match &submission.result {
        Ok(Worked::Nothing) => Ok(Vec::new()),
        Ok(Worked::Commit(commit)) => {
            crate::worker_git::require_object_id(commit, "parked submission")?;
            let parent = format!("{commit}~1");
            let output = checked(
                git_command(&shared.integration.objects_repo).args([
                    "diff",
                    "--binary",
                    "--full-index",
                    "--no-ext-diff",
                    "--no-textconv",
                    "--no-color",
                    "--src-prefix=a/",
                    "--dst-prefix=b/",
                    &parent,
                    commit,
                    "--",
                ]),
                "save patch from packaged submission",
            )?;
            Ok(output.stdout)
        }
        _ => Err(io::Error::other(
            "requesting worker did not finish packaging its edits",
        )),
    }
}

fn write_proposed_task(
    shared: SharedRunRef<'_>,
    request: &AcceptedProposal,
    slot: usize,
) -> Result<(), String> {
    let proposal = &request.proposal;
    let input = format!(
        "# {}\n\n{}\n\nPaths in scope:\n- {}\n",
        proposal.name,
        proposal.reason,
        proposal.paths.join("\n- ")
    );
    if input.len() as u64 > SPAWN_TASK_MAX {
        return Err(format!(
            "proposed task '{}' exceeds {SPAWN_TASK_MAX} bytes",
            proposal.name
        ));
    }
    swarm_workspace::write_atomic(Path::new(&shared.options.tasks[slot]), input.as_bytes())
        .map_err(|e| format!("could not store proposed task '{}': {e}", proposal.name))
}

fn mark_parked(
    shared: SharedRunRef<'_>,
    mut_run: &mut MutRunRef<'_>,
    ls: &mut LoopState,
    submission: &Submission,
    dep: usize,
) {
    let task = submission.task;
    for stale in [
        "land-request",
        "land-response",
        "land-conflict",
        "land-origin",
        "land-base",
        "blocked-on",
    ] {
        let _ = fs::remove_file(submission.workspace.join(stale));
    }
    let _ = crate::worker_git::write_no_follow(&submission.workspace.join("requeued"), "1\n");
    crate::progress::task(shared.event_log, task, &ls.task_names[task], &[dep], false);
    ls.requeues[task] += 1;
    ls.dispatched[task] = false;
    ls.races.remove(&task);
    shared
        .assist
        .counters
        .requeued
        .fetch_add(1, Ordering::Relaxed);
    mut_run.metrics.agent_total += submission.timing.agent.as_secs_f64();
    let agent_id = format!("agent-{}", task + 1);
    shared.event_log.worker_phase(
        &agent_id,
        "requeued",
        &format!("after {}", ls.task_names[dep]),
    );
}

/// A worker that ran `.swarm/blocked-on <task>` and stopped is put back in
/// the queue behind that task instead of being counted as finished. Returns
/// true when the task was requeued.
fn try_requeue_blocked(
    shared: SharedRunRef<'_>,
    mut_run: &mut MutRunRef<'_>,
    ls: &mut LoopState,
    scheduler: &mut DagScheduler,
    submission: &Submission,
) -> io::Result<bool> {
    let task = submission.task;
    let marker = submission.workspace.join("blocked-on");
    // Written by `.swarm/blocked-on`, which runs as the worker.
    let Some(wanted) = crate::worker_git::read_control_file(&marker) else {
        return Ok(false);
    };
    let _ = fs::remove_file(&marker);
    let wanted = wanted.trim().to_owned();
    if !shared.options.assist.dynamic_dag() || ls.requeues[task] > 0 {
        return Ok(false);
    }
    let Some(dep) = ls.task_names.iter().position(|name| *name == wanted) else {
        return Ok(false);
    };
    if dep == task || scheduler.requeue(task, Some(dep)).is_err() {
        return Ok(false);
    }
    let revision = ls.plan.revision + 1;
    save_requeued_dependency(&shared.paths.directory, task, dep, Some(revision))?;
    ls.plan.revision = revision;

    // Keep what the agent had done so far for its restart.
    let patch_path = submission.workspace.join("requeue.patch");
    let _ = fs::remove_file(&patch_path);
    if let Ok(Worked::Commit(commit)) = &submission.result {
        let parent = format!("{commit}~1");
        let diff = git(
            &worker_tree_path(&submission.workspace),
            &["diff", "--binary", &parent, commit],
        )
        .or_else(|_| {
            git(
                &shared.integration.objects_repo,
                &["diff", "--binary", &parent, commit],
            )
        });
        if let Ok(diff) = diff {
            if !diff.trim().is_empty() {
                let _ = crate::worker_git::write_no_follow(&patch_path, format!("{diff}\n"));
            }
        }
    }
    let _ = crate::worker_git::write_no_follow(
        &submission.workspace.join("requeue-note"),
        requeue_note(
            &format!(
                "You started this task earlier and paused it with `.swarm/blocked-on {wanted}`."
            ),
            patch_path.exists(),
        ),
    );
    mark_parked(shared, mut_run, ls, submission, dep);
    let agent_id = format!("agent-{}", task + 1);
    record(
        mut_run.report,
        &format!("# requeued\t{agent_id}\tafter={wanted}"),
    )?;
    Ok(true)
}

/// Largest follow-up task file accepted from a worker.
const SPAWN_TASK_MAX: u64 = 1024 * 1024;

/// Answer a `.swarm/spawn` request: give the follow-up task a reserved slot,
/// or say why not.
fn handle_spawn(
    shared: SharedRunRef<'_>,
    mut_run: &mut MutRunRef<'_>,
    ls: &mut LoopState,
    scheduler: Option<&mut DagScheduler>,
    request: SpawnRequest,
) -> io::Result<()> {
    // `<agent>/spawn/` is made by `.swarm/spawn`, which runs as the worker:
    // the reply is written into that directory itself, never through a
    // symlink in its place.
    let answer = |text: &str| {
        if let (Some(dir), Some(name)) = (
            request.reply.parent(),
            request.reply.file_name().and_then(|name| name.to_str()),
        ) {
            let _ = crate::worker_git::write_private_file(
                dir,
                name,
                format!("{text}\n").as_bytes(),
                false,
            );
        }
    };
    let Some(scheduler) = scheduler else {
        answer("REJECTED: follow-up tasks are not enabled in this run. Do the work yourself or leave it out.");
        return Ok(());
    };
    if shared.ctx.stopped() {
        answer("REJECTED: the run is stopping.");
        return Ok(());
    }
    let Some(slot) = (0..ls.total_tasks).find(|&index| scheduler.is_dormant(index)) else {
        answer(&format!(
            "REJECTED: this run's budget of {} follow-up tasks is used up. Do the work yourself or leave it out.",
            shared.options.assist.max_spawn
        ));
        return Ok(());
    };
    let raw = crate::worker_git::read_no_follow(&request.file, SPAWN_TASK_MAX)
        .ok()
        .and_then(|bytes| String::from_utf8(bytes).ok());
    let Some(raw) = raw else {
        answer("REJECTED: the task file could not be read.");
        return Ok(());
    };
    let (meta, body) = crate::dag::parse_task_frontmatter(&raw);
    if body.trim().is_empty() {
        answer("REJECTED: the task file has no instructions.");
        return Ok(());
    }
    let parent_name = ls.task_names[request.parent].clone();
    let mut name = meta
        .name
        .clone()
        .unwrap_or_else(|| format!("{parent_name}-followup"));
    if ls.task_names.contains(&name) {
        name = format!("{name}-{}", slot + 1);
    }
    let mut deps = Vec::new();
    for wanted in &meta.depends_on {
        let found = if wanted == "self" || wanted == "parent" || *wanted == parent_name {
            Some(request.parent)
        } else {
            ls.task_names.iter().position(|known| known == wanted)
        };
        match found {
            Some(dep) => deps.push(dep),
            None => {
                let known: Vec<&str> = ls
                    .task_names
                    .iter()
                    .filter(|n| !n.is_empty())
                    .map(String::as_str)
                    .collect();
                answer(&format!(
                    "REJECTED: unknown task '{wanted}' in depends_on. Tasks in this run: {}",
                    known.join(", ")
                ));
                return Ok(());
            }
        }
    }
    if let Err(error) = fs::write(&shared.options.tasks[slot], &raw) {
        answer(&format!("REJECTED: could not store the task ({error})."));
        return Ok(());
    }
    if let Err(reason) = scheduler.activate(slot, &deps) {
        let _ = fs::remove_file(&shared.options.tasks[slot]);
        answer(&format!("REJECTED: {reason}."));
        return Ok(());
    }
    let revision = ls.plan.revision + 1;
    save_spawned_task(
        &shared.paths.directory,
        slot,
        &SpawnedTask {
            name: name.clone(),
            dependencies: deps.clone(),
            legacy_dependencies: Vec::new(),
        },
        Some(revision),
    )?;
    ls.plan.revision = revision;
    shared.budget.set_task_budget_and_model(
        slot,
        meta.budget_usd,
        meta.model
            .clone()
            .or_else(|| crate::cost::model_hint_from_runner(&shared.task_runners[slot])),
    );
    // An `accept:` line in a spawned task is ignored on purpose: the queue
    // runs acceptance commands outside the runner's sandbox, so they are only
    // taken from task files the user supplied.
    register_spawn(shared, ls, slot, &name, request.parent, &deps);
    let agent_id = format!("agent-{}", slot + 1);
    let after: Vec<&str> = deps.iter().map(|&d| ls.task_names[d].as_str()).collect();
    record(
        mut_run.report,
        &format!(
            "# spawned\t{agent_id}\tname={name}\tby=agent-{}\tdepends_on={}",
            request.parent + 1,
            after.join(",")
        ),
    )?;
    answer(&format!(
        "QUEUED as task '{name}' ({agent_id}). Another agent will do it{}. Do not do that work yourself.",
        if after.is_empty() {
            String::new()
        } else {
            format!(" after {} lands", after.join(", "))
        }
    ));
    Ok(())
}

fn register_spawn(
    shared: SharedRunRef<'_>,
    ls: &mut LoopState,
    slot: usize,
    name: &str,
    parent: usize,
    deps: &[usize],
) {
    crate::progress::task(shared.event_log, slot, name, deps, false);
    ls.task_names[slot] = name.to_owned();
    write_task_names(&shared.paths.directory, &ls.task_names);
    let _ = crate::worker_git::write_no_follow(
        &shared
            .paths
            .directory
            .join("spawned")
            .join(format!("parent-agent-{}.txt", slot + 1)),
        format!("agent-{}\n", parent + 1),
    );
    shared
        .assist
        .counters
        .spawned
        .fetch_add(1, Ordering::Relaxed);
    if let Some(mail) = shared.mail {
        mail.lock().unwrap().add_task(slot, name);
    }
    shared.event_log.worker_phase(
        &format!("agent-{}", slot + 1),
        "spawned",
        &format!("by agent-{}", parent + 1),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn land_loop_watchdog_controls_never_trip() {
        let mut loops = HashMap::new();
        for reply in ["moved", "done", "empty", "landed", "error"] {
            for _ in 0..4 {
                assert!(!record_land_rejection_loop(&mut loops, 1, reply));
            }
        }
        assert!(loops.is_empty());
    }

    #[test]
    fn land_loop_watchdog_threshold_and_distinct_failures() {
        let mut loops = HashMap::new();
        assert!(!record_land_rejection_loop(&mut loops, 1, "failure A"));
        assert!(!record_land_rejection_loop(&mut loops, 1, "failure A"));
        assert!(!record_land_rejection_loop(&mut loops, 2, "failure A"));
        assert!(!record_land_rejection_loop(&mut loops, 2, "failure B"));
        assert!(!record_land_rejection_loop(&mut loops, 2, "failure C"));
    }

    #[test]
    fn land_loop_watchdog_trips_on_three_identical_refusals_and_resets() {
        let mut loops = HashMap::new();
        assert!(!record_land_rejection_loop(&mut loops, 1, "refused: same"));
        assert!(!record_land_rejection_loop(&mut loops, 1, "refused: same"));
        assert!(record_land_rejection_loop(&mut loops, 1, "refused: same"));
        loops.remove(&1);
        assert!(!record_land_rejection_loop(&mut loops, 1, "refused: same"));
    }

    #[test]
    fn a_dispatched_task_is_landed_pending_or_failed() {
        use TaskFate::{Failed, Landed, Pending};
        // (landed or satisfied, riding a train, alive workers, stopped)
        let cases = [
            // On the branch already, whatever else is true.
            ((true, false, 0, false), Landed),
            ((true, true, 2, true), Landed),
            // Its worker is gone but its submission rides a train: no verdict.
            ((false, true, 0, false), Pending),
            ((false, true, 0, true), Pending),
            // Still being worked on (a primary, or a rescue after it).
            ((false, false, 1, false), Pending),
            ((false, false, 2, false), Pending),
            // Nobody is left and nothing is queued: it failed.
            ((false, false, 0, false), Failed),
            // A stopping run rejects nothing as failed; rows say "interrupted".
            ((false, false, 0, true), Pending),
        ];
        for ((landed, riding, alive, stopped), expected) in cases {
            assert_eq!(
                dispatched_task_fate(landed, riding, alive, stopped),
                expected,
                "landed={landed} riding={riding} alive={alive} stopped={stopped}"
            );
        }
    }

    #[test]
    fn job_slots_count_every_running_worker_including_rescues() {
        // (--jobs, tasks, active workers) -> free slots
        let cases = [
            ((None, 5, 0), 5),
            ((None, 5, 3), 2),
            // Rescues can push the active count past the task count.
            ((None, 2, 3), 0),
            ((Some(2), 5, 0), 2),
            ((Some(2), 5, 1), 1),
            ((Some(2), 5, 2), 0),
            // A manual rescue ignores `--jobs`: the count may exceed it.
            ((Some(2), 5, 3), 0),
            // `--jobs 0` still runs one worker.
            ((Some(0), 5, 0), 1),
            ((Some(8), 3, 0), 8),
        ];
        for ((jobs, total, active), expected) in cases {
            assert_eq!(
                free_job_slots(jobs, total, active),
                expected,
                "jobs={jobs:?} total={total} active={active}"
            );
        }
    }

    #[test]
    fn a_task_is_rescued_once_and_only_before_it_lands() {
        assert!(rescue_allowed(false, false));
        assert!(!rescue_allowed(true, false));
        assert!(!rescue_allowed(false, true));
        assert!(!rescue_allowed(true, true));
    }

    #[test]
    fn only_an_unhedged_live_primary_may_requeue_behind_a_blocker() {
        // (primary, task hedged, run stopped, worker killed)
        let cases = [
            ((true, false, false, false), true),
            ((false, false, false, false), false),
            ((true, true, false, false), false),
            ((true, false, true, false), false),
            ((true, false, false, true), false),
        ];
        for ((primary, hedged, stopped, killed), expected) in cases {
            assert_eq!(
                may_requeue_blocked(primary, hedged, stopped, killed),
                expected,
                "primary={primary} hedged={hedged} stopped={stopped} killed={killed}"
            );
        }
    }

    #[test]
    fn outcome_labels_map_to_done_rejected_or_held() {
        for label in ["accepted", "no_changes", "already_applied"] {
            assert!(outcome_satisfies_task(label), "{label}");
            // Nothing to hold back: the task is done.
            assert!(!hold_failure_for_sibling(true, true, label), "{label}");
        }
        for label in [
            "tests_failed",
            "conflict",
            "worker_failed",
            "integration_error",
            "interrupted",
            "killed",
            "protected",
        ] {
            assert!(!outcome_satisfies_task(label), "{label}");
            // A failed racer, primary or rescue, waits for the other's verdict.
            assert!(hold_failure_for_sibling(true, true, label), "{label}");
            // Without a rescue, or for the last racer standing, the row is final.
            assert!(!hold_failure_for_sibling(false, true, label), "{label}");
            assert!(!hold_failure_for_sibling(true, false, label), "{label}");
        }
    }

    #[test]
    fn a_landing_outside_the_gate_lanes_gives_the_new_tip_a_ledger_version() {
        let mut pool = GatePool::new(2);
        let base = pool.tip_version();
        let lane = pool
            .try_acquire_disjoint(base, &DepCone::new().with_write_path("busy.rs"))
            .expect("free lane");
        let version = record_serial_landing(&mut pool, DepCone::new().with_write_path("a.rs"));
        assert_eq!(version, base + 1);
        assert_eq!(pool.tip_version(), version);
        // The busy lane was not released by it.
        assert_eq!(pool.busy_lanes(), 1);
        // A request from the old base that wrote the same file is not disjoint.
        assert!(pool
            .try_acquire_disjoint(base, &DepCone::new().with_write_path("a.rs"))
            .is_err());
        // One based on the new tip is.
        assert!(pool
            .try_acquire_disjoint(version, &DepCone::new().with_write_path("a.rs"))
            .is_ok());
        pool.release_lane(lane, None);
    }

    #[test]
    fn a_land_request_based_on_the_tip_always_has_a_version() {
        assert_eq!(land_base_version(Some(4), true, 7), Some(4));
        assert_eq!(land_base_version(Some(4), false, 7), Some(4));
        // The tip itself is at the ledger's current version.
        assert_eq!(land_base_version(None, true, 7), Some(7));
        // An unknown older base: the worker is told the tip moved.
        assert_eq!(land_base_version(None, false, 7), None);
    }

    #[test]
    fn a_dead_worker_is_killed_failed_or_interrupted() {
        assert_eq!(killed_worker_label(true), "worker_failed");
        assert_eq!(killed_worker_label(false), "killed");
        assert_eq!(failed_worker_label(true), "interrupted");
        assert_eq!(failed_worker_label(false), "worker_failed");
    }
}
