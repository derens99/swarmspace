//! Shared runtime state, metrics, paths, and event/outcome message types
//! passed across the `run/` submodules.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::PathBuf;
use std::sync::{mpsc, Arc, RwLock};
use std::time::{Duration, Instant};

use swarm_coord::DepCone;
use swarm_workspace::SlotPool;

use crate::assist::AssistRuntime;
#[cfg(unix)]
use crate::broker::BrokerClient;
use crate::delegated::DelegatedGateConfig;
use crate::events::EventLog;
use crate::gate_cache::GateCache;
use crate::gate_pool::WarmCheckpointManager;
use crate::hedge::Racer;
use crate::process::RunContext;
use crate::test_manifest::TestManifest;
use crate::trunk::TrunkSyncConfig;
use crate::union::UnionMode;

use super::config::{Budget, RunOptions, SlotEnv};
use super::gate::{GateOutcome, GateTelemetry};
use super::worker::DynamicSlots;
use super::workspace::Integration;

/// Filesystem and Git ref paths owned by a single run.
pub(super) struct RunPaths {
    pub repo: PathBuf,
    pub directory: PathBuf,
    pub tip_file: PathBuf,
    pub objects_dir: PathBuf,
    pub branch: String,
    pub base: String,
    /// Trunk ancestor used to replay both carried and newly added commits.
    pub trunk_base: String,
}

/// Cumulative counters and timings reported in `results.tsv` and `summary.json`.
#[derive(Default)]
pub(super) struct RunMetrics {
    pub landed: usize,
    pub conflicts: usize,
    pub rejected: usize,
    pub submitted: usize,
    pub unioned: usize,
    pub repaired: usize,
    pub land_calls: usize,
    pub self_landed: usize,
    pub hedges: usize,
    pub agent_total: f64,
    pub queue_max: f64,
    pub ssi_hazards: usize,
    pub monotone_landings: usize,
    pub structural_merges: usize,
    pub mutants_killed: usize,
    pub mutants_survived: usize,
}

/// Consolidated state for an active run, replacing loose local variables across
/// event-loop, train, and publish phases.
pub(super) struct RunState<'a> {
    pub options: RunOptions<'a>,
    pub run_id: String,
    pub target_existed: bool,
    pub budget: &'a Budget<'a>,
    pub ctx: &'a RunContext,
    pub start: Instant,
    pub union_mode: UnionMode,
    pub trunk_sync: Option<TrunkSyncConfig>,
    pub paths: RunPaths,
    pub task_runners: Vec<Vec<String>>,
    pub task_allow_test_changes: BTreeMap<String, BTreeSet<String>>,
    pub task_count: usize,
    pub lane_count: usize,
    pub slot_env: SlotEnv,
    pub preserve_tmpdir: bool,
    pub integration: Integration,
    pub report: super::report::Report,
    pub gate_cache: Option<GateCache>,
    pub tip: String,
    pub verified_watermark: String,
    pub last_published_sha: String,
    pub tips: Vec<String>,
    pub event_log: EventLog,
    pub warm_manager: Option<RwLock<WarmCheckpointManager>>,
    pub slots: Option<Arc<DynamicSlots>>,
    pub slot_pool: Option<Arc<SlotPool>>,
    pub gate_cache_env: BTreeMap<String, String>,
    pub delegated_config: Option<DelegatedGateConfig>,
    pub toolchain_fingerprint: String,
    pub broker_sock: Option<PathBuf>,
    pub test_sock: Option<PathBuf>,
    #[cfg(unix)]
    pub broker_client: Option<BrokerClient>,
    pub gate_telemetry: Arc<GateTelemetry>,
    pub heavy_commands: Vec<String>,
    pub sidecars: Vec<crate::sidecar::SidecarSpec>,
    pub sidecars_root: Option<PathBuf>,
    pub baseline_manifest: Option<TestManifest>,
    /// `--eager-workers`: the baseline test run has not happened yet. The run
    /// loop does it after starting the first agents, before it reads any of
    /// their submissions.
    pub baseline_pending: bool,
    pub metrics: RunMetrics,
    pub plan_review: Vec<String>,
    pub original_paths: Vec<std::collections::BTreeSet<String>>,
    pub assist: AssistRuntime,
    /// Task names by index. Reserved spawn slots have an empty name.
    pub task_names: Vec<String>,
    /// Active tasks at start, including restored follow-ups. The rest of
    /// `options.tasks` are reserved slots for `.swarm/spawn`.
    pub real_task_count: usize,
    /// Tasks whose outcome is already satisfied by the resume base.
    pub completed: Vec<bool>,
    /// Previous run's `objects.git` when resuming with `restore_failed_edits`.
    pub previous_objects: Option<PathBuf>,
}

#[derive(Default)]
pub(super) struct WorkerTiming {
    pub checkout: Duration,
    pub agent: Duration,
}

pub(super) struct Submission {
    pub task: usize,
    pub workspace: PathBuf,
    pub timing: WorkerTiming,
    pub result: io::Result<Worked>,
    pub plan_request: Option<Box<super::plan::WorkerProposal>>,
    pub ready: Instant,
    pub racer: Racer,
    /// An adaptive primary holds its job until the queue handles its submission.
    pub slot_release: Option<std::sync::mpsc::Sender<()>>,
}

pub(super) struct GateLaneDone {
    pub lane_id: usize,
    pub request: LandRequest,
    pub verification_base: String,
    pub lane_base_tip: String,
    pub merged_commit: String,
    pub cone: DepCone,
    pub outcome: Result<GateOutcome, String>,
    pub merge_elapsed: Duration,
    pub test_elapsed: Duration,
}

pub(super) enum Worked {
    /// The agent exited and its files were packaged as this commit.
    Commit(String),
    /// The coordinator could not prove that the submission belongs to its task.
    Rejected(String),
    Nothing,
    /// The agent landed its own work through `.swarm/land`.
    Landed,
    /// The sibling racer landed first and cancelled this worker.
    HedgedOut,
    /// Someone stopped this worker with `control::kill_worker`.
    Killed,
}

pub(super) enum Event {
    Done(Submission),
    Land(LandRequest),
    GateLaneDone(Box<GateLaneDone>),
    Spawn(SpawnRequest),
}

/// A running worker asking, through `.swarm/spawn`, for a follow-up task.
pub(super) struct SpawnRequest {
    /// The task whose worker asked.
    pub parent: usize,
    /// The task file the worker wrote.
    pub file: PathBuf,
    /// Where the scheduler writes its answer for the waiting script.
    pub reply: PathBuf,
}

/// A running worker asking the queue to land its checkout as it stands.
pub(super) struct LandRequest {
    pub task: usize,
    pub workspace: PathBuf,
    pub timing: WorkerTiming,
    pub reply: mpsc::Sender<String>,
    pub racer: Racer,
}

pub(super) enum Landing {
    Landed(Outcome),
    /// The first line tells the worker's script what to do next.
    Refused(String),
}

pub(super) struct Outcome {
    pub label: &'static str,
    pub accept_failed: Vec<usize>,
    pub test_log: &'static str,
    pub merge: Duration,
    pub test: Duration,
    pub commit: String,
    /// The cherry-pick hit a textual conflict, whether or not it was resolved.
    pub conflicted: bool,
    /// How a conflict or failing gate was overcome: union, repair or union+repair.
    pub resolution: &'static str,
    pub repair: Duration,
    pub repair_runs: u32,
    /// A repair was thrown away because it rewrote protected lines.
    pub protected: bool,
    /// A resolved conflict turned out to match the tip.
    pub applied: bool,
    /// Optional parsed test manifest from the passing gate run.
    pub manifest: Option<TestManifest>,
    /// Why the worker failed, for the row's detail. Empty when there is
    /// nothing to add to the label.
    pub detail: String,
    /// Number of conflict hunks resolved structurally (`UnionMode::Structural`).
    pub structural_hunks: usize,
}

impl Outcome {
    pub(super) fn new(label: &'static str) -> Self {
        Self {
            label,
            accept_failed: Vec::new(),
            test_log: "test.log",
            merge: Duration::ZERO,
            test: Duration::ZERO,
            commit: String::new(),
            conflicted: false,
            resolution: "-",
            repair: Duration::ZERO,
            repair_runs: 0,
            protected: false,
            applied: false,
            manifest: None,
            detail: String::new(),
            structural_hunks: 0,
        }
    }

    /// The same outcome with the reason a worker failed, on one line.
    pub(super) fn with_detail(mut self, detail: &str) -> Self {
        self.detail = detail.replace(char::is_control, " ").trim().to_owned();
        self
    }

    pub(super) fn repaired(&self) -> bool {
        self.repair_runs > 0
    }
}
