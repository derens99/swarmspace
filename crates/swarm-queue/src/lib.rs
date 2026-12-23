//! Integration queue: the only writer to trunk.
//!
//! A local run starts workers concurrently and integrates their submissions
//! serially.

mod activity;
pub mod adapter;
pub mod adaptive;
pub mod affected;
pub mod assist;
pub mod autopilot;
mod blocks;
pub mod broker;
pub mod calibrate;
pub mod cochange;
pub mod communication;
pub mod config;
pub mod context_pack;
pub mod contract;
pub mod control;
pub mod cost;
mod run_record;
pub use swarm_core::dag;
mod dashboard;
pub use swarm_checks::delegated;
pub mod effort;
pub mod events;
pub mod gate_cache;
pub mod gate_pool;
pub mod goal;
mod goal_guard;
pub mod goal_session;
pub mod hedge;
pub mod init;
pub mod inspection;
pub mod intent;
pub mod interaction;
pub mod ledger;
pub use swarm_core::json;
pub mod lifecycle;
pub mod mcp;
pub mod mutation;
pub mod plan;
pub mod pr;
/// Preserve the public process API while keeping the implementation independent of runs.
pub mod process {
    pub use crate::run::context::{wait_limited, RunContext};
    pub(crate) use swarm_exec::process::*;
    pub use swarm_exec::process::{
        detach_dead_stdio, git_command, kill_group, kill_spawned_group, kill_tracked_groups,
        spawn_in_group, terminate_group_remnants, track_group, watch_signals,
    };
}
mod progress;
pub mod protect;
pub mod publish;
pub use swarm_core::repair_digest;
pub mod replan;
mod repository;
pub mod reproduce;
pub mod review;
mod rollback;
pub mod run;
pub mod run_registry;
mod run_results;
pub mod runner;
pub use swarm_exec::sandbox;
pub mod semantic;
pub(crate) use swarm_core::sha256;
pub mod sidecar;
pub mod slot_status;
pub use swarm_syntax as syntax;
pub mod telemetry;
pub use swarm_checks::test_manifest;
pub mod test_service;
pub mod test_trace;
pub use swarm_core::toml_lite;
pub mod train;
pub mod trunk;
pub mod union;
pub use swarm_core::util;
pub mod viz;
pub mod watermark;
pub mod worker_git {
    pub(crate) use swarm_exec::worker_git::*;
    pub use swarm_exec::worker_git::{
        ensure_state_dir, is_object_id, read_control_file, read_reported_commit, require_object_id,
        shadow_dir, state_dir, STATE_DIR,
    };
}

pub use adaptive::{analyze_static_routing, CouplingEdge, CouplingReport, StaticRouting};
pub use context_pack::{build_context_pack, ContextFileBrief, ContextPack, ContextPackOptions};
pub use contract::{
    build_contract_wave_prompt, detect_interface_hazards, wrap_tasks_with_contract_wave,
    InterfaceHazard,
};
pub use effort::{
    assess_goal_readiness, recommend_effort, recommend_effort_for_task, EffortDecision,
    EffortInput, EffortTier, GoalReadiness,
};
pub use gate_pool::{GatePool, WarmCheckpointManager};
pub use hedge::{HedgeRace, Racer};
pub use init::{detect_repo_init, DetectedTool, RepoInitPlan, ToolRole};
pub use intent::{
    compute_blast_radius, extract_blamed_paths, extract_diagnostic, BlastRadius, PeerCommit,
    ReturnTypeChange, SignatureMutation,
};
pub use interaction::{InteractionGuardMode, InteractionHazard, InteractionHazardKind};
pub use mutation::{MutationConfig, MutationMode, MutationReport};
pub use process::RunContext;
pub use protect::{CoverageLedger, ProtectCheck, ProtectMode, ProtectVerdict};
pub use repair_digest::{
    check_scope_drift, extract_failure_digest, FailureDigest, FailureItem, LoopDetector,
    ScopeDriftReport,
};
pub use run::{
    check_run_request, resume_with_context, resume_with_options, run, run_with_context,
    run_with_options, Run, RunOptions,
};
pub use sandbox::{SandboxConfig, SandboxMode, SandboxRole};
pub use semantic::{Monotonicity, SemanticCone, SsiGuard, SsiHazard, SsiMode, SsiStats};
pub use sidecar::{SidecarKind, SidecarLease, SidecarSpec};
pub use union::{StructuralStats, UnionMode};

/// One tool inventory feeds both discovery checks and JSON-RPC.
fn tools_list_json() -> &'static str {
    include_str!("tools.json").trim_end()
}
