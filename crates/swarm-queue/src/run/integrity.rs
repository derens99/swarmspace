//! Post-gate integrity verification: `--protect` and coverage non-erosion.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::RwLock;
#[cfg(unix)]
use std::time::Instant;

#[cfg(unix)]
use swarm_coord::{AcquireRequest, BuildPriority};
use swarm_workspace::CheckpointStore;

use crate::assist::AssistRuntime;
#[cfg(unix)]
use crate::broker::{AcquireResult, ENV_BROKER_SOCK, ENV_HEAVY_TOKEN_HELD};
use crate::cochange::CoChangeGraph;
use crate::events::EventLog;
use crate::gate_pool::WarmCheckpointManager;
use crate::intent::extract_task_summary;
use crate::interaction::{format_interaction_diagnostic, InteractionGuardMode, InteractionTracker};
use crate::mutation::{
    run_mutation_gate_with_env, MutationConfig, MutationEnv, MutationMode, MutationReport,
};
use crate::process::{checked, git, git_command, RunContext};
/// Executed lines per file, as the coverage collectors report them.
type CoverageHits = std::collections::BTreeMap<std::path::PathBuf, BTreeSet<usize>>;

use crate::protect::{
    collect_line_coverage_with_timeout, verify_protection, CoverageLedger, ProtectCheck,
    ProtectMode,
};
use crate::semantic::{extract_semantic_cone, SsiGuard, SsiHazard, SsiMode};
use crate::test_manifest::{
    check_test_diff_assertion_balance, GateScope, TestIdentityGuard, TestManifest,
};

use super::gate::{Gate, GateOutcome};
use super::state::RunMetrics;
use super::workspace::{initial_base, land_origin};

pub(super) struct IntegrityState<'a> {
    protect: Option<&'a str>,
    protect_mode: ProtectMode,
    identity_guard: TestIdentityGuard,
    // One pending verification per rider. Trains must finish all
    // preflight checks before any rider can advance the tip.
    verified: HashMap<String, String>,
    assertion_balance: bool,
    task_allow_test_changes: BTreeMap<String, BTreeSet<String>>,
    coverage_ledger: CoverageLedger,
    /// The candidate whose coverage `verify_candidate` measured last, so a
    /// chain can record that rider without running the tests again.
    last_coverage: Option<(String, CoverageHits)>,
    ctx: &'a RunContext,
    gate: Gate<'a>,
    event_log: EventLog,
    ssi_guard: SsiGuard,
    ssi_tip_versions: HashMap<String, u64>,
    ssi_ack_versions: HashMap<PathBuf, u64>,
    cochange: Option<CoChangeGraph>,
    mutation: MutationConfig,
    interaction: InteractionTracker,
    ssi_hazards: usize,
    monotone_landings: usize,
    mutants_killed: usize,
    mutants_survived: usize,
}

pub(super) struct SsiCheckResult {
    pub hazard: Option<SsiHazard>,
}

fn conflict_reason_str(reason: &swarm_coord::ConflictReason) -> &'static str {
    match reason {
        swarm_coord::ConflictReason::WriteWrite => "write_write",
        swarm_coord::ConflictReason::ReadWrite => "read_write",
        swarm_coord::ConflictReason::WriteSkew => "write_skew",
        swarm_coord::ConflictReason::ActiveGateConflict => "active_gate_conflict",
        swarm_coord::ConflictReason::InvalidBaseVersion => "invalid_base_version",
    }
}

/// Record killed-mutant `(file -> killing_tests)` causal edges into `RunMemory`.
pub(super) fn record_mutation_sensitivity(assist: &AssistRuntime, report: &MutationReport) {
    let mut by_file: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (file, test_id) in report.causal_test_edges() {
        by_file.entry(file).or_default().push(test_id);
    }
    for (file, tests) in by_file {
        assist.record_sensitivity(&file, &tests, "mutant");
    }
}

impl<'a> IntegrityState<'a> {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        protect: Option<&'a str>,
        protect_mode: ProtectMode,
        assertion_balance: bool,
        ctx: &'a RunContext,
        gate: Gate<'a>,
        event_log: EventLog,
    ) -> Self {
        Self {
            protect,
            protect_mode,
            identity_guard: TestIdentityGuard::new(),
            verified: HashMap::new(),
            assertion_balance,
            task_allow_test_changes: BTreeMap::new(),
            coverage_ledger: CoverageLedger::new(),
            last_coverage: None,
            ctx,
            gate,
            event_log,
            ssi_guard: SsiGuard::new(SsiMode::Off),
            ssi_tip_versions: HashMap::new(),
            ssi_ack_versions: HashMap::new(),
            cochange: None,
            mutation: MutationConfig::default(),
            interaction: InteractionTracker::new(InteractionGuardMode::Off),
            ssi_hazards: 0,
            monotone_landings: 0,
            mutants_killed: 0,
            mutants_survived: 0,
        }
    }

    /// Configure v0.3 SSI guard, mutation gate, and optional co-change graph.
    pub(super) fn configure_v03(
        &mut self,
        base: &str,
        ssi_mode: SsiMode,
        mutation: MutationConfig,
        cochange: Option<CoChangeGraph>,
    ) {
        self.ssi_guard = SsiGuard::new(ssi_mode);
        self.ssi_tip_versions.clear();
        self.ssi_tip_versions
            .insert(base.to_owned(), self.ssi_guard.tip_version());
        self.ssi_ack_versions.clear();
        self.cochange = cochange;
        self.mutation = mutation;
    }

    pub(super) fn configure_interaction(&mut self, mode: InteractionGuardMode) {
        self.interaction = InteractionTracker::new(mode);
    }

    pub(super) fn ssi_mode(&self) -> SsiMode {
        self.ssi_guard.mode()
    }

    pub(super) fn ssi_version_for_commit(&self, commit: &str, current_tip: &str) -> u64 {
        self.ssi_tip_versions
            .get(commit)
            .copied()
            .unwrap_or_else(|| {
                if commit == current_tip {
                    self.ssi_guard.tip_version()
                } else {
                    0
                }
            })
    }

    pub(super) fn ssi_base_version_for_workspace(
        &self,
        workspace: &Path,
        commit_base: &str,
        current_tip: &str,
    ) -> u64 {
        let from_commit = self.ssi_version_for_commit(commit_base, current_tip);
        self.ssi_ack_versions
            .get(workspace)
            .copied()
            .map_or(from_commit, |ack| ack.max(from_commit))
    }

    /// Record that `workspace` has now seen the current tip after an SSI
    /// rejection so its adapted retry on that tip is not rejected again for
    /// the same already-surfaced peer commit.
    pub(super) fn acknowledge_ssi_tip(&mut self, workspace: &Path) {
        self.ssi_ack_versions
            .insert(workspace.to_path_buf(), self.ssi_guard.tip_version());
    }

    /// Check `diff_base..candidate` against the SSI ledger relative to the
    /// worker's `base_commit_for_ver`. Emits `ssi_hazard` and updates SSI
    /// escalation/rejection counters when a hazard fires.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn check_ssi_candidate(
        &mut self,
        repo: &Path,
        workspace: &Path,
        task_id: &str,
        base_commit_for_ver: &str,
        diff_base: &str,
        candidate: &str,
        current_tip: &str,
    ) -> SsiCheckResult {
        if !self.ssi_guard.mode().is_enabled() || diff_base == candidate {
            return SsiCheckResult { hazard: None };
        }
        let Ok(cone) = extract_semantic_cone(repo, diff_base, candidate, self.cochange.as_ref())
        else {
            return SsiCheckResult { hazard: None };
        };
        let base_ver =
            self.ssi_base_version_for_workspace(workspace, base_commit_for_ver, current_tip);
        let hazard = self.ssi_guard.check_candidate(task_id, base_ver, &cone);
        if let Some(ref h) = hazard {
            self.ssi_hazards += 1;
            self.event_log.ssi_hazard(
                task_id,
                self.ssi_guard.mode().as_str(),
                conflict_reason_str(&h.reason),
                &h.conflicting_symbols,
                &h.peer_tasks,
                &h.summary,
            );
            match self.ssi_guard.mode() {
                SsiMode::Escalate => self.ssi_guard.record_escalation(),
                SsiMode::Strict => self.ssi_guard.record_rejection(),
                SsiMode::Off => {}
            }
        }
        SsiCheckResult { hazard }
    }

    /// Check every rider in an assembled train against both previously landed
    /// commits and earlier co-riders in the same train. Returns `(rider_idx, hazard)`
    /// for every rider that triggered an SSI hazard.
    pub(super) fn check_train_ssi(
        &mut self,
        tree: &Path,
        base_tip: &str,
        riders: &[(usize, String, &str, &Path, &str)],
    ) -> Vec<(usize, SsiHazard)> {
        if !self.ssi_guard.mode().is_enabled() || riders.is_empty() {
            return Vec::new();
        }
        let mode = self.ssi_guard.mode();
        let mut scratch = self.ssi_guard.clone();
        let mut hazards = Vec::new();
        for &(idx, ref commit_sha, worker_id, workspace, base_commit) in riders {
            let parent = git(tree, &["rev-parse", &format!("{commit_sha}~1")])
                .unwrap_or_else(|_| base_tip.to_owned());
            if parent == *commit_sha {
                continue;
            }
            let Ok(sem) = extract_semantic_cone(tree, &parent, commit_sha, self.cochange.as_ref())
            else {
                continue;
            };
            let base_ver = self.ssi_base_version_for_workspace(workspace, base_commit, base_tip);
            if let Some(hazard) = scratch.check_candidate(worker_id, base_ver, &sem) {
                self.ssi_hazards += 1;
                self.event_log.ssi_hazard(
                    worker_id,
                    mode.as_str(),
                    conflict_reason_str(&hazard.reason),
                    &hazard.conflicting_symbols,
                    &hazard.peer_tasks,
                    &hazard.summary,
                );
                match mode {
                    SsiMode::Escalate => {
                        self.ssi_guard.record_escalation();
                        scratch.record_landed(worker_id, sem);
                    }
                    SsiMode::Strict => {
                        self.ssi_guard.record_rejection();
                    }
                    SsiMode::Off => {}
                }
                hazards.push((idx, hazard));
            } else {
                scratch.record_landed(worker_id, sem);
            }
        }
        hazards
    }

    /// Copy accumulated v0.3 integrity counters into `RunMetrics`.
    pub(super) fn sync_metrics(&self, metrics: &mut RunMetrics) {
        metrics.ssi_hazards = self.ssi_hazards;
        metrics.monotone_landings = self.monotone_landings;
        metrics.mutants_killed = self.mutants_killed;
        metrics.mutants_survived = self.mutants_survived;
    }

    /// Configure per-task `allow_test_changes` allowlists parsed from task frontmatter.
    pub(super) fn set_allow_test_changes(&mut self, map: BTreeMap<String, BTreeSet<String>>) {
        self.task_allow_test_changes = map;
    }

    pub(super) fn has_test_waiver(&self, task_id: &str) -> bool {
        self.protect_mode == ProtectMode::Identity
            && self.task_allow_test_changes.contains_key(task_id)
    }

    fn allowed_test_changes_for(&self, task_id: &str) -> &BTreeSet<String> {
        if let Some(set) = self.task_allow_test_changes.get(task_id) {
            return set;
        }
        static EMPTY: std::sync::OnceLock<BTreeSet<String>> = std::sync::OnceLock::new();
        EMPTY.get_or_init(BTreeSet::new)
    }

    pub(super) fn dependency_cone(
        &self,
        tree: &Path,
        base: &str,
        commit: &str,
    ) -> io::Result<swarm_coord::DepCone> {
        crate::gate_pool::extract_dep_cone_with_cochange(tree, base, commit, self.cochange.as_ref())
    }

    /// Start judging a chain of changes that share one gate run (a gate
    /// train). Coverage non-erosion compares a change with the
    /// changes before it, and the riders of one chain are not recorded as
    /// landed until the whole chain is: without this, a rider was never
    /// checked against the lines its co-riders ahead of it added. The value
    /// returned must go back to [`Self::end_chain`].
    pub(super) fn begin_chain(&mut self, riders: usize) -> Option<CoverageLedger> {
        self.last_coverage = None;
        (riders > 1 && self.protect_mode == ProtectMode::Semantic && self.protect.is_some())
            .then(|| self.coverage_ledger.clone())
    }

    /// The rider `commit` (applied onto `parent`, checked out in `tree`)
    /// passed its guards: the riders behind it in the same chain are checked
    /// against the lines it adds and its tests execute, exactly as if it had
    /// landed before them.
    pub(super) fn chain_rider_passed(
        &mut self,
        chain: &Option<CoverageLedger>,
        tree: &Path,
        task_id: &str,
        parent: &str,
        commit: &str,
        ctx: &RunContext,
    ) {
        if chain.is_none() {
            return;
        }
        let _ = self
            .coverage_ledger
            .record_task_diff(task_id, tree, parent, commit);
        let hits = match self.last_coverage.take() {
            Some((measured, hits)) if measured == commit => Some(hits),
            _ => collect_line_coverage_with_timeout(tree, self.gate.script, self.gate.timeout, ctx),
        };
        if let Some(hits) = hits.filter(|hits| !hits.is_empty()) {
            self.coverage_ledger.retain_executed(task_id, &hits);
        }
    }

    /// The chain has been judged. What its riders added is recorded for good
    /// when they land ([`Self::record_landed_with_telemetry`]); a rider that
    /// was evicted, or a chain that is assembled again, leaves no trace.
    pub(super) fn end_chain(&mut self, chain: Option<CoverageLedger>) {
        if let Some(ledger) = chain {
            self.coverage_ledger = ledger;
        }
        self.last_coverage = None;
    }

    /// True when the baseline test run named its tests, so a later run that
    /// names none can be told from one whose output is simply not understood.
    pub(super) fn reports_test_names(&self) -> bool {
        self.identity_guard.is_seeded()
    }

    /// Seed the ratcheting test-identity guard from the baseline gate's manifest.
    pub(super) fn seed_baseline_manifest(&mut self, manifest: Option<TestManifest>) {
        if let Some(m) = manifest {
            self.identity_guard.seed_baseline(m);
        }
    }

    /// Run Layer 1 (`TestIdentityGuard`) + Layer 2 (`check_test_diff_assertion_balance`)
    /// directly on a candidate commit (used both by `verify_candidate` and train gates).
    pub(super) fn verify_identity(
        &self,
        tree: &Path,
        task_id: &str,
        tip: &str,
        candidate: &str,
        gate_outcome: Option<&GateOutcome>,
    ) -> io::Result<Result<(), (&'static str, String)>> {
        if self.protect_mode != ProtectMode::Identity {
            return Ok(Ok(()));
        }
        let allowed = self.allowed_test_changes_for(task_id);
        // Layer 1: Manifest test-identity verification (Full vs Narrowed scope).
        if self.identity_guard.is_seeded() {
            let scope = match gate_outcome {
                Some(outcome) if outcome.narrowed && !outcome.escalated_to_full => {
                    GateScope::Narrowed {
                        targets: BTreeSet::new(),
                        changed_files: outcome.changed_files.iter().cloned().collect(),
                    }
                }
                _ => GateScope::Full,
            };
            let Some(cand_manifest) = gate_outcome.and_then(|o| o.manifest.as_ref()) else {
                let reason =
                    "candidate gate returned no test manifest after the baseline named tests";
                self.event_log
                    .guard_verdict(task_id, "identity", false, reason);
                return Ok(Err(("protected", reason.to_owned())));
            };
            {
                let verdict = self
                    .identity_guard
                    .verify_candidate(cand_manifest, &scope, allowed);
                if !verdict.is_pass() {
                    let reasons: Vec<String> = verdict
                        .violations()
                        .iter()
                        .map(ToString::to_string)
                        .collect();
                    let summary = reasons.join("; ");
                    self.event_log
                        .guard_verdict(task_id, "identity", false, &summary);
                    return Ok(Err((
                        "protected",
                        format!(
                            "Test-identity protection check rejected your change:\n{}\n",
                            reasons.join("\n")
                        ),
                    )));
                }
            }
        }
        // Layer 2 needs both revisions to locate Rust tests outside hunk context.
        if self.assertion_balance {
            let diff = git(
                tree,
                &[
                    "-c",
                    "core.quotePath=false",
                    "diff",
                    "--full-index",
                    "--no-renames",
                    tip,
                    candidate,
                ],
            )?;
            let verdict = if diff.contains(".rs") {
                crate::test_manifest::check_assertions_with_blobs(
                    &diff,
                    allowed,
                    &[],
                    Some(&|oid| git(tree, &["cat-file", "blob", oid])),
                )?
            } else {
                check_test_diff_assertion_balance(&diff, allowed, &[])
            };
            if !verdict.is_pass() {
                let reasons: Vec<String> = verdict
                    .violations()
                    .iter()
                    .map(ToString::to_string)
                    .collect();
                let summary = reasons.join("; ");
                self.event_log
                    .guard_verdict(task_id, "assertion_balance", false, &summary);
                return Ok(Err((
                    "protected",
                    format!(
                        "Test assertion-balance check rejected your change:\n{}\n",
                        reasons.join("\n")
                    ),
                )));
            }
        }
        Ok(Ok(()))
    }

    /// Ratchet accepted passing test IDs into `TestIdentityGuard`.
    pub(super) fn ratchet_manifest(&mut self, manifest: Option<&TestManifest>) {
        if let Some(m) = manifest {
            self.identity_guard.ratchet(m);
        }
    }

    pub(super) fn warm_checkpoint_snapshot(
        warm_manager: Option<&RwLock<WarmCheckpointManager>>,
    ) -> (Option<CheckpointStore>, Option<String>) {
        let Some(wm) = warm_manager else {
            return (None, None);
        };
        let guard = wm.read().unwrap_or_else(|p| p.into_inner());
        let key = guard.latest_tip().map(str::to_owned);
        let store = key.as_ref().map(|_| guard.store().clone());
        (store, key)
    }

    pub(super) fn run_mutation(
        &self,
        tree: &Path,
        task_id: &str,
        tip: &str,
        candidate: &str,
    ) -> io::Result<crate::mutation::MutationProof> {
        let ctx = self.ctx;
        if ctx.stopped() {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "run stopped before mutation audit",
            ));
        }
        let full_cmd = self
            .gate
            .delegated
            .map_or(self.gate.script, |d| d.full_cmd.as_str());
        let mut accept_cmds = Vec::new();
        if let Some(assist) = self.gate.assist {
            if let Some(task_idx) = task_id
                .strip_prefix("agent-")
                .and_then(|n| n.parse::<usize>().ok())
                .and_then(|n| n.checked_sub(1))
            {
                if let Some(cmd) = assist.accept_for(task_idx) {
                    accept_cmds.push(cmd);
                }
            }
        }
        let mut extra_env: BTreeMap<String, String> =
            self.gate.cache_env.cloned().unwrap_or_default();
        #[cfg(unix)]
        let broker_started = Instant::now();
        #[cfg(unix)]
        let broker_lease = if let Some(gb) = self.gate.broker {
            let priority = if self.gate.delegated.is_some_and(|d| d.fast_cmd.is_some()) {
                BuildPriority::GateFast
            } else {
                BuildPriority::GateFull
            };
            let req = AcquireRequest {
                priority,
                cost: 1,
                worker: format!("mutation-{task_id}"),
                run_id: gb.run_id.to_owned(),
                key: None,
                preemptable: false,
                pid: std::process::id(),
            };
            extra_env.insert(ENV_HEAVY_TOKEN_HELD.to_owned(), "1".to_owned());
            extra_env.insert(
                ENV_BROKER_SOCK.to_owned(),
                gb.client.socket_path().to_string_lossy().into_owned(),
            );
            match gb.client.acquire_with_context(&req, None, ctx) {
                Ok(AcquireResult::Granted(lease)) => Some(lease),
                Err(err) if ctx.stopped() => return Err(err),
                _ => None,
            }
        } else {
            None
        };
        let mut_env = MutationEnv {
            extra_env: (!extra_env.is_empty()).then_some(&extra_env),
            delegated: self.gate.delegated,
            full_timeout: self.gate.timeout,
            baseline_timeout: self.gate.timeout,
        };
        let report_res = run_mutation_gate_with_env(
            tree,
            tip,
            candidate,
            full_cmd,
            &accept_cmds,
            &self.mutation,
            &mut_env,
            ctx,
        );
        #[cfg(unix)]
        if let Some(lease) = broker_lease {
            let wall_ms = broker_started.elapsed().as_millis().min(u64::MAX as u128) as u64;
            let code = if report_res.is_ok() { 0 } else { 1 };
            let _ = lease.release(code, wall_ms, false);
        }
        report_res
    }

    pub(super) fn publication_manifest(&self) -> Option<TestManifest> {
        self.reports_test_names()
            .then(|| self.identity_guard.baseline().clone())
    }

    // Rebuild upstream history on every retry. Failed attempts are not peers.
    pub(super) fn verify_rebase(
        &mut self,
        tree: &Path,
        original: &str,
        base: &str,
        candidate: &str,
        outcome: &GateOutcome,
    ) -> io::Result<Result<(), (&'static str, String)>> {
        self.configure_interaction(self.interaction.mode());
        self.interaction
            .record_landed(tree, "upstream", original, base);
        self.verify_delta(
            tree,
            None,
            "rebase",
            base,
            candidate,
            None,
            Some(outcome),
            None,
            self.ctx,
        )
    }

    /// Run all enabled post-gate integrity checks on `candidate` (checked out in `tree`).
    /// Returns `Ok(Ok(()))` if allowed, or `Ok(Err((kind, detail)))` if rejected.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn verify_candidate(
        &mut self,
        tree: &Path,
        workspace: &Path,
        task_id: &str,
        tip: &str,
        candidate: &str,
        protect_origin: Option<&str>,
        gate_outcome: Option<&GateOutcome>,
        warm_manager: Option<&RwLock<WarmCheckpointManager>>,
        ctx: &RunContext,
    ) -> io::Result<Result<(), (&'static str, String)>> {
        self.verify_delta(
            tree,
            Some(workspace),
            task_id,
            tip,
            candidate,
            protect_origin,
            gate_outcome,
            warm_manager,
            ctx,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn verify_delta(
        &mut self,
        tree: &Path,
        workspace: Option<&Path>,
        task_id: &str,
        tip: &str,
        candidate: &str,
        protect_origin: Option<&str>,
        gate_outcome: Option<&GateOutcome>,
        warm_manager: Option<&RwLock<WarmCheckpointManager>>,
        ctx: &RunContext,
    ) -> io::Result<Result<(), (&'static str, String)>> {
        self.verified.remove(task_id);
        let (cp_store, cp_key) = Self::warm_checkpoint_snapshot(warm_manager);
        // `land-origin` is written by the worker: it counts only as a full
        // commit id whose object could be imported. The initial base is the
        // coordinator's own record.
        let land_origin = workspace.and_then(|ws| land_origin(tree, ws));
        let initial_base = workspace.map(initial_base).filter(|s| !s.is_empty());

        // 1. `--protect` / `--protect-mode` check (Lines / Semantic / Strict / Identity).
        if self.protect_mode == ProtectMode::Identity {
            if let Err(rej) = self.verify_identity(tree, task_id, tip, candidate, gate_outcome)? {
                return Ok(Err(rej));
            }
        } else if let Some(pathspec) = self.protect {
            let effective_origin = match self.protect_mode {
                // Semantic monotone checks allow legitimate expected-value updates
                // while rejecting skip/delete/early-return/dropped-assertion sabotage
                // regardless of whether the sabotage was introduced before or after merging.
                ProtectMode::Semantic | ProtectMode::Identity => None,
                ProtectMode::Lines | ProtectMode::Strict => {
                    land_origin.as_deref().or(protect_origin)
                }
            };
            let check = ProtectCheck {
                mode: self.protect_mode,
                repo: tree,
                tip,
                candidate,
                base: initial_base.as_deref(),
                land_origin: effective_origin,
                protect: Some(pathspec),
                test_cmd: Some(self.gate.script),
                test_timeout: self.gate.timeout,
                checkpoint_store: cp_store.as_ref(),
                checkpoint_key: cp_key.as_deref(),
            };
            let verdict = verify_protection(&check, ctx)?;
            if !verdict.allowed {
                let reason = verdict.reasons.join("; ");
                self.event_log
                    .guard_verdict(task_id, "protect", false, &reason);
                return Ok(Err((
                    "protected",
                    format!(
                        "Protected path check ({}) rejected your change:\n{}\n",
                        self.protect_mode,
                        verdict.reasons.join("\n")
                    ),
                )));
            }
            if self.protect_mode == ProtectMode::Semantic && !self.coverage_ledger.is_empty() {
                let hits = collect_line_coverage_with_timeout(
                    tree,
                    self.gate.script,
                    self.gate.timeout,
                    ctx,
                )
                .unwrap_or_default();
                self.last_coverage = Some((candidate.to_owned(), hits.clone()));
                if !hits.is_empty() {
                    let cov = self.coverage_ledger.check_non_erosion(&hits, tree);
                    if !cov.allowed {
                        let reason = cov.reasons.join("; ");
                        self.event_log
                            .guard_verdict(task_id, "coverage", false, &reason);
                        return Ok(Err((
                            "protected",
                            format!(
                                "Coverage non-erosion check rejected your change:\n{}\n",
                                cov.reasons.join("\n")
                            ),
                        )));
                    }
                }
            }
        }

        // 1b. Semantic interaction guard (Case B/C/D multi-agent invariants).
        if self.interaction.mode().is_enabled() && candidate != tip {
            let hazards = self
                .interaction
                .check_candidate(tree, task_id, tip, candidate)?;
            if !hazards.is_empty() {
                let diag = format_interaction_diagnostic(&hazards);
                self.event_log.guard_verdict(
                    task_id,
                    "interaction",
                    self.interaction.mode() != InteractionGuardMode::Enforce,
                    &diag,
                );
                if self.interaction.mode() == InteractionGuardMode::Enforce {
                    return Ok(Err(("interaction", diag)));
                }
                eprintln!("swarm: warning: {diag}");
            }
        }

        // 2. Diff-targeted mutation enforcement (`--mutation-gate=enforce`).
        // Always runs after test + protection checks, including on gate cache hits.
        if self.mutation.mode == MutationMode::Enforce && candidate != tip && !ctx.stopped() {
            let report = self.run_mutation(tree, task_id, tip, candidate)?;
            if let Some(assist) = self.gate.assist {
                record_mutation_sensitivity(assist, &report);
            }
            self.mutants_killed += report.killed;
            self.mutants_survived += report.survived;
            let passed = report.passes(self.mutation.min_kill_pct);
            self.event_log.mutation_verdict(
                task_id,
                "enforce",
                passed,
                report.killed,
                report.survived,
                report.timed_out,
                report.uncompiled,
                report.kill_rate_pct,
            );
            if !passed {
                let diag = report.format_diagnostic(self.mutation.min_kill_pct);
                self.event_log
                    .guard_verdict(task_id, "mutation", false, &diag);
                return Ok(Err(("mutation", diag)));
            }
        }

        self.verified
            .insert(task_id.to_owned(), candidate.to_owned());
        Ok(Ok(()))
    }

    /// All landing modes consume a successful per-rider verification exactly
    /// once. Never cancel a healthy hedge on an unverified submission.
    /// Callers expose only the complete tested group to readers and publishers.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn commit_accepted_change(
        &mut self,
        integration: &super::workspace::Integration,
        tip: &mut String,
        task_id: &str,
        task_path: &Path,
        new_tip: &str,
        race: Option<(&crate::hedge::HedgeRace, crate::hedge::Racer)>,
        manifest: Option<&TestManifest>,
        resolution: &str,
        files: Option<&[String]>,
        agent_s: f64,
        test_s: f64,
    ) -> io::Result<bool> {
        if self.verified.remove(task_id).as_deref() != Some(new_tip) {
            return Err(io::Error::other(format!(
                "missing verification for {task_id} at {new_tip}"
            )));
        }
        if race.is_some_and(|(race, racer)| !race.try_claim_win(racer)) {
            return Ok(false);
        }
        let old_tip = std::mem::replace(tip, new_tip.to_owned());
        self.record_landed_with_telemetry(
            &integration.path,
            task_id,
            task_path,
            &old_tip,
            new_tip,
            manifest,
            resolution,
            files,
            agent_s,
            test_s,
        );
        integration.sync_commit_to_objects(new_tip)?;
        Ok(true)
    }

    #[allow(clippy::too_many_arguments)]
    fn record_landed_with_telemetry(
        &mut self,
        tree: &Path,
        task_id: &str,
        task_path: &Path,
        old_tip: &str,
        new_tip: &str,
        manifest: Option<&TestManifest>,
        resolution: &str,
        files_override: Option<&[String]>,
        agent_s: f64,
        test_s: f64,
    ) {
        if self.has_test_waiver(task_id) {
            // Remove only explicitly waived tests. A narrowed manifest is
            // not evidence that unrelated, unselected tests disappeared.
            if let Some(m) = manifest {
                if let Some(allowed) = self.task_allow_test_changes.get(task_id) {
                    self.identity_guard.apply_waiver(m, allowed);
                }
            }
        }
        self.ratchet_manifest(manifest);
        if old_tip != new_tip {
            let cochange = self
                .ssi_guard
                .mode()
                .is_enabled()
                .then_some(self.cochange.as_ref())
                .flatten();
            if let Ok(cone) = extract_semantic_cone(tree, old_tip, new_tip, cochange) {
                if cone.monotonicity.is_monotone() {
                    self.monotone_landings += 1;
                }
                if self.ssi_guard.mode().is_enabled() {
                    let new_ver = self.ssi_guard.record_landed(task_id, cone);
                    self.ssi_tip_versions.insert(new_tip.to_owned(), new_ver);
                }
            }
            self.interaction
                .record_landed(tree, task_id, old_tip, new_tip);
        }
        if self.protect_mode == ProtectMode::Semantic && self.protect.is_some() {
            let _ = self
                .coverage_ledger
                .record_task_diff(task_id, tree, old_tip, new_tip);
            if let Some(hits) = collect_line_coverage_with_timeout(
                tree,
                self.gate.script,
                self.gate.timeout,
                self.ctx,
            ) {
                if !hits.is_empty() {
                    self.coverage_ledger.retain_executed(task_id, &hits);
                }
            }
        }
        let fallback_files;
        let files: &[String] = match files_override {
            Some(f) => f,
            None => {
                fallback_files = changed_files_set(tree, old_tip, new_tip)
                    .map(|s| s.into_iter().collect::<Vec<_>>())
                    .unwrap_or_default();
                &fallback_files
            }
        };
        self.event_log.block_landed(
            task_id,
            new_tip,
            resolution,
            &extract_task_summary(&fs::read_to_string(task_path).unwrap_or_default()),
            files,
            agent_s,
            test_s,
        );
    }
}

fn changed_files_set(repo: &Path, from_rev: &str, to_rev: &str) -> io::Result<BTreeSet<String>> {
    let out = checked(
        git_command(repo).args([
            "-c",
            "core.quotePath=false",
            "diff",
            "--name-only",
            "-z",
            "--no-renames",
            from_rev,
            to_rev,
        ]),
        "list changed files",
    )?;
    Ok(String::from_utf8_lossy(&out.stdout)
        .split('\0')
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect())
}
