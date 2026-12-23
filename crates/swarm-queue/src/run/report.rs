//! Reporting, summary generation, and unified run finalization & publishing.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{self, Write};
use std::path::Path;

use crate::gate_cache::GateCache;
use crate::lifecycle::{load_run_disposition, RunDisposition};
use crate::mutation::{MutationMode, MutationReport};
use crate::process::{git, git_command};
use crate::publish::{
    publish_with_rebase_verification, CasPublisher, PublishOutcome, PublishPolicy,
    PublishRetryConfig, RebaseVerdict, RebasedCandidate,
};
use swarm_workspace::write_atomic;

use super::config::{stop_note, BUDGET_MARKER};
use super::gate::{sync_with_trunk, test, AcceptSel, Gate, GateBroker, GateTier};
use super::integrity::{record_mutation_sensitivity, IntegrityState};
use super::state::{Outcome, RunState, WorkerTiming};
use super::workspace::{publish_tip, reset, Integration};

/// A JSON string literal.
pub(super) fn json_string(value: &str) -> String {
    format!("\"{}\"", crate::json::json_escape(value))
}

/// Goal sessions reserve stdout for the final structured handoff.
pub(super) struct Report {
    pub file: File,
    pub progress_on_stderr: bool,
}

pub(super) fn record(report: &mut Report, line: &str) -> io::Result<()> {
    writeln!(report.file, "{line}")?;
    report.file.flush()?;
    if report.progress_on_stderr {
        eprintln!("{line}");
    } else {
        println!("{line}");
    }
    Ok(())
}

pub(super) fn record_row(
    report: &mut Report,
    workspace: &Path,
    timing: &WorkerTiming,
    queued: f64,
    outcome: &Outcome,
) -> io::Result<()> {
    let over_budget = outcome.label == "interrupted"
        && workspace
            .parent()
            .is_some_and(|run| run.join(BUDGET_MARKER).exists());
    let label = if over_budget {
        "budget_exceeded"
    } else {
        outcome.label
    };
    let agent = workspace.file_name().unwrap_or_default().to_string_lossy();
    record(
        report,
        &format!(
            "{}\t{}\t{:.3}\t{:.3}\t{:.3}\t{:.3}\t{:.3}\t{}\t{}\t{:.3}",
            agent,
            label,
            timing.checkout.as_secs_f64(),
            timing.agent.as_secs_f64(),
            queued,
            outcome.merge.as_secs_f64(),
            outcome.test.as_secs_f64(),
            outcome.commit,
            outcome.resolution,
            outcome.repair.as_secs_f64(),
        ),
    )?;
    // The reason a worker failed follows its row, so `swarm inspect`, the
    // status tools and the PR report can show it without the worker's logs.
    if !outcome.detail.is_empty() {
        record(
            report,
            &format!(
                "# task_final\t{agent}\t{label}\t{}\t{}",
                outcome.commit, outcome.detail
            ),
        )?;
    }
    Ok(())
}

/// Write `summary.json`: the run's JSON object plus the gate cache counters.
pub(super) fn write_summary(
    directory: &Path,
    summary: &str,
    cache: Option<&GateCache>,
) -> io::Result<()> {
    let stats = cache.map(GateCache::stats).unwrap_or_default();
    let summary = summary.trim_end();
    let fields = summary.strip_suffix('}').unwrap_or(summary);
    let parsed = crate::json::parse_json(summary).map_err(io::Error::other)?;
    let project = || -> io::Result<_> {
        let manifest = crate::lifecycle::load_run_manifest(directory)?;
        let run = crate::lifecycle::load_run_disposition(directory)?;
        let tasks = crate::lifecycle::load_resume_tasks(directory, &manifest)?;
        Ok(crate::inspection::collaboration::Records {
            dir: directory,
            manifest: &manifest,
            tasks: &tasks,
            run: &run,
            summary: &parsed,
            reported_cost: crate::cost::RunCosts::read(directory, &run)
                .ok()
                .and_then(|costs| costs.total),
        }
        .project())
    };
    let collaboration = project()
        .unwrap_or_else(|error| crate::inspection::collaboration::diagnostic(&error.to_string()))
        .to_json_string();
    write_atomic(
        &directory.join("summary.json"),
        format!(
            "{fields}, \"gate_cache_hits\": {}, \"gate_cache_saved_s\": {:.3}, \"collaboration\": {collaboration}}}\n",
            stats.hits, stats.saved_s
        )
        .as_bytes(),
    )
}

struct Publication {
    status: &'static str,
    ref_name: String,
    tip: String,
    reason: String,
}

/// What becomes of a results row that says `accepted`, once the run knows
/// what was verified and published. `None` leaves it accepted: the commit is
/// on the published ref. Otherwise the new outcome and its explanation:
/// a commit that conflicted while being replayed onto the target is
/// quarantined, one the full verification never reached is unverified, and
/// one that was verified but is not on the published ref is only verified.
fn final_accepted_status(
    quarantine_ref: Option<&str>,
    verified: bool,
    on_published_ref: bool,
    kept_ref: &str,
) -> Option<(&'static str, String)> {
    if let Some(reference) = quarantine_ref {
        Some((
            "quarantined",
            format!("conflict replaying onto the target ({reference})"),
        ))
    } else if !verified {
        Some((
            "unverified",
            "full verification did not reach this commit".to_owned(),
        ))
    } else if on_published_ref {
        None
    } else {
        Some((
            "verified",
            if kept_ref.is_empty() {
                "verified in the run object store".to_owned()
            } else {
                format!("verified but not published; kept at {kept_ref}")
            },
        ))
    }
}

/// The reason on a publication that left the target where it was: every
/// commit of the run was already on the branch once replayed onto it.
fn unmoved_publish_reason(old_sha: &str, new_sha: &str) -> &'static str {
    if !old_sha.is_empty() && old_sha == new_sha {
        "no new commits: the branch already had this work"
    } else {
        ""
    }
}

/// The ref that holds where the target was before this run moved it, when
/// there is one: `swarm rollback` takes it. `saved` is what the ref points
/// at, empty when it does not exist.
fn rollback_ref_to_report(
    status: &str,
    target_existed: bool,
    saved: &str,
    published_tip: &str,
) -> bool {
    status == "published" && target_existed && !saved.is_empty() && saved != published_tip
}

/// Task acceptance checks are run again on a rebased candidate, which only
/// exists when the run follows a trunk or publishes onto an existing branch
/// under a publish policy.
fn needs_acceptance_replay(trunk_sync: bool, target_existed: bool, has_policy: bool) -> bool {
    trunk_sync || (target_existed && has_policy)
}

/// The integration commits move onto an advanced trunk only when everything
/// is fully verified (no fast-only tail), something landed, and the run is
/// not stopping.
fn trunk_sync_due(fast_tip: &str, verified_tip: &str, trunk_base: &str, stopped: bool) -> bool {
    fast_tip == verified_tip && verified_tip != trunk_base && !stopped
}

/// The publish policy that decides this run's publication. A new branch is
/// simply created, whatever the policy, except under `stage-ref`, which
/// never writes the branch itself.
fn publish_policy_in_force(
    policy: Option<PublishPolicy>,
    target_existed: bool,
) -> Option<PublishPolicy> {
    policy.filter(|policy| target_existed || *policy == PublishPolicy::StageRef)
}

/// The publication record when the target moved and the verified work no
/// longer passes on top of it. `kept` is the ref the verified commit was
/// pinned at in the source repository, or empty when it could not be.
fn conflict_publication(kept: String, watermark: &str, observed_tip: &str) -> Publication {
    Publication {
        status: "conflict",
        tip: if kept.is_empty() {
            String::new()
        } else {
            watermark.to_owned()
        },
        reason: if kept.is_empty() {
            format!("rebased verification failed against {observed_tip}")
        } else {
            format!(
                "rebased verification failed against {observed_tip}; verified work kept at {kept}"
            )
        },
        ref_name: kept,
    }
}

/// The publication record when there was nothing new to publish. `tip` is
/// what the branch points at, or empty when it does not exist.
fn noop_publication(branch_ref: &str, tip: String) -> Publication {
    Publication {
        status: "noop",
        ref_name: if tip.is_empty() {
            String::new()
        } else {
            branch_ref.to_owned()
        },
        tip,
        reason: "no new verified commits".to_owned(),
    }
}

fn conflict_rate(conflicts: usize, submitted: usize) -> f64 {
    conflicts as f64 / submitted.max(1) as f64
}

fn landed_per_hour(landed: usize, wall_s: f64) -> f64 {
    landed as f64 * 3600.0 / wall_s.max(0.001)
}

fn finalize_tasks(
    state: &mut RunState<'_>,
    publication: &Publication,
    trunk_rewrites: &HashMap<String, String>,
    publish_rewrites: &HashMap<String, String>,
    publish_quarantine: &HashMap<String, String>,
) -> io::Result<RunDisposition> {
    let directory = &state.paths.directory;
    let mut run = load_run_disposition(directory)?;
    let range = format!("{}..{}", state.paths.base, state.verified_watermark);
    let history = git(&state.integration.objects_repo, &["rev-list", &range])?;
    let verified_commits: HashSet<&str> =
        history.lines().chain([state.paths.base.as_str()]).collect();
    // A conflict keeps the verified tip on a recovery ref, not on the target.
    let on_published_ref = publication.status != "conflict"
        && !publication.tip.is_empty()
        && (publication.tip == state.verified_watermark
            || git_command(&state.paths.repo)
                .args([
                    "merge-base",
                    "--is-ancestor",
                    &state.verified_watermark,
                    &publication.tip,
                ])
                .output()?
                .status
                .success());
    for (index, _) in state
        .task_names
        .iter()
        .enumerate()
        .filter(|(_, name)| !name.is_empty())
    {
        let agent = format!("agent-{}", index + 1);
        if !run.rows.contains_key(&agent) && !run.rows.contains_key(&format!("{agent}-rescue")) {
            record(
                &mut state.report,
                &format!("# task_final\t{agent}\tpending"),
            )?;
        }
    }
    let mut landed = 0;
    for agent in &run.row_order {
        let row = run.rows.get_mut(agent).expect("row exists");
        let former_outcome = row.outcome.clone();
        let former_commit = row.commit.clone();
        if row.outcome == "accepted" {
            if let Some(new_sha) = trunk_rewrites.get(&row.commit) {
                row.commit.clone_from(new_sha);
            }
            if let Some(new_sha) = publish_rewrites.get(&row.commit) {
                row.commit.clone_from(new_sha);
            }
            match final_accepted_status(
                publish_quarantine.get(&row.commit).map(String::as_str),
                verified_commits.contains(row.commit.as_str()),
                on_published_ref,
                &publication.ref_name,
            ) {
                None => landed += 1,
                Some((outcome, detail)) => {
                    row.outcome = outcome.to_owned();
                    row.detail = detail;
                }
            }
            if matches!(row.outcome.as_str(), "quarantined" | "unverified") {
                state.metrics.rejected += 1;
                state
                    .event_log
                    .block_rejected(agent, &row.outcome, &row.detail);
            }
        }
        if row.outcome != former_outcome {
            record(
                &mut state.report,
                &format!(
                    "# task_final\t{agent}\t{}\t{}\t{}",
                    row.outcome,
                    row.commit,
                    row.detail.replace(['\n', '\r', '\t'], " ")
                ),
            )?;
        } else if row.commit != former_commit {
            record(
                &mut state.report,
                &format!("# replayed\t{agent}\t{}", row.commit),
            )?;
        }
    }
    state.metrics.landed = landed;
    Ok(run)
}

/// Link trusted task checks to the original commits carrying their work.
fn replay_acceptance(state: &RunState<'_>) -> io::Result<Vec<(usize, Option<String>)>> {
    let indices: Vec<_> = state
        .assist
        .accept
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .keys()
        .copied()
        .collect();
    if indices.is_empty() {
        return Ok(Vec::new());
    }
    let run = load_run_disposition(&state.paths.directory)?;
    let range = format!("{}..{}", state.paths.trunk_base, state.verified_watermark);
    let history = git(
        &state.integration.objects_repo,
        &[
            "log",
            "--first-parent",
            "--reverse",
            "--format=%H%x1f%(trailers:key=Swarm-Task,valueonly)%x1e",
            &range,
        ],
    )?;
    let mut introduced_by = HashMap::new();
    for entry in history.split('\x1e') {
        if let Some((sha, tasks)) = entry.trim().split_once('\x1f') {
            for task in tasks.lines().map(str::trim) {
                introduced_by.entry(task).or_insert(sha);
            }
        }
    }
    Ok(indices
        .into_iter()
        .filter_map(|index| {
            let agent = format!("agent-{}", index + 1);
            if !run.task_completed(&agent) {
                return None;
            }
            let rescue = format!("{agent}-rescue");
            let rows = [run.rows.get(&agent), run.rows.get(&rescue)];
            let contributor = rows.into_iter().flatten().find(|row| {
                matches!(row.outcome.as_str(), "accepted" | "verified") && !row.commit.is_empty()
            });
            let trailer = introduced_by
                .get(agent.as_str())
                .or_else(|| introduced_by.get(rescue.as_str()))
                .map(|&sha| sha.to_owned());
            let origin = match contributor {
                Some(row) => Some(row.commit.clone()),
                None => trailer,
            };
            Some((index, origin))
        })
        .collect())
}

// Enforce requires positive evidence for this exact range, even after a CAS retry.
fn audit_passed(report: &MutationReport, base: &str, tip: &str, threshold: u8) -> bool {
    report.base == base && report.head == tip && report.errors == 0 && report.passes(threshold)
}

fn publication_audit(
    mode: MutationMode,
    audit: impl FnOnce() -> io::Result<bool>,
) -> io::Result<()> {
    if !mode.is_enabled() {
        return Ok(());
    }
    match audit() {
        Ok(true) => Ok(()),
        Ok(false) if mode == MutationMode::Enforce => {
            Err(io::Error::other("mutation audit failed"))
        }
        Ok(false) => Ok(()),
        Err(error) if mode == MutationMode::Enforce => Err(error),
        Err(error) => {
            eprintln!("swarm: mutation audit failed: {error}");
            Ok(())
        }
    }
}

fn rebased_candidate_verdict(
    candidate: &RebasedCandidate<'_>,
    integrity: &mut IntegrityState<'_>,
    original: &str,
    acceptance: &[(usize, Option<String>)],
    gate: Gate<'_>,
    log: &Path,
    ctx: &crate::process::RunContext,
) -> io::Result<RebaseVerdict> {
    let mut tasks = Vec::new();
    for (task, contributor) in acceptance {
        if let Some(source) = contributor {
            let source = candidate.previous_rewrites.get(source).unwrap_or(source);
            if !candidate.rewrites.contains_key(source) {
                let included = git_command(candidate.tree)
                    .args(["merge-base", "--is-ancestor", source, candidate.base])
                    .output()?;
                match included.status.code() {
                    Some(0) => (),
                    Some(1) => continue,
                    _ => {
                        return Err(io::Error::other(format!(
                            "could not check ancestry of task contribution {source}: {}",
                            String::from_utf8_lossy(&included.stderr).trim()
                        )));
                    }
                }
            }
        }
        tasks.push(*task);
    }
    let gate = Gate {
        tip: Some(candidate.base),
        tier: GateTier::Full,
        affected: false,
        accept_tasks: AcceptSel::Many(&tasks),
        ..gate
    };
    let outcome = test(candidate.tree, candidate.tip, gate, log, ctx)?;
    Ok(if outcome.passed {
        reset(candidate.tree, candidate.tip, ctx)?;
        match integrity.verify_rebase(
            candidate.tree,
            original,
            candidate.base,
            candidate.tip,
            &outcome,
        )? {
            Ok(()) => RebaseVerdict::Passed,
            Err((kind, detail)) => {
                eprintln!(
                    "swarm: rebased candidate {} failed {kind}: {detail}",
                    candidate.tip
                );
                RebaseVerdict::Failed
            }
        }
    } else if outcome.exit_code.is_none() && !outcome.cache_hit {
        // No exit status: the command timed out or was killed by a signal.
        RebaseVerdict::Inconclusive
    } else {
        RebaseVerdict::Failed
    })
}

/// Publish only the verified commit graph from the isolated object store into
/// the source repo, record summary & visualization outputs, remove the
/// integration worktree, and propagate any deferred loop error.
pub(super) fn finalize_and_publish(
    mut state: RunState<'_>,
    loop_result: io::Result<()>,
    contract_review: &[String],
) -> io::Result<bool> {
    state.budget.check(state.ctx);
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
    gate.sidecars = &state.sidecars;
    gate.sidecars_root = state.sidecars_root.as_deref();
    let mut integrity = IntegrityState::new(
        state.options.protect,
        state.options.protect_mode,
        state
            .options
            .swarm_config
            .as_ref()
            .is_none_or(|c| c.protect.assertion_balance),
        state.ctx,
        gate,
        state.event_log.clone(),
    );
    integrity.seed_baseline_manifest(state.baseline_manifest.take());
    let mutation = state.options.effective_mutation_config();
    integrity.configure_v03(
        &state.paths.base,
        state.options.effective_ssi_mode(),
        mutation.clone(),
        None,
    );
    integrity.configure_interaction(state.options.effective_interaction_guard());
    // Pin both tips before any finalization step that might fail or rewrite them.
    let fast_tip = state.tip.clone();
    let verified_tip = state.verified_watermark.clone();
    save_integration_tips(
        &state.integration,
        &state.paths.tip_file,
        &verified_tip,
        &fast_tip,
    )?;
    let mut acceptance = if needs_acceptance_replay(
        state.trunk_sync.is_some(),
        state.target_existed,
        state.options.publish_policy.is_some(),
    ) {
        replay_acceptance(&state)?
    } else {
        Vec::new()
    };

    let mut trunk_rewrites = Default::default();
    let trunk_synced = match &state.trunk_sync {
        // Keep the pending tail on its existing verified base for recovery.
        Some(cfg)
            if trunk_sync_due(
                &fast_tip,
                &verified_tip,
                &state.paths.trunk_base,
                state.ctx.stopped(),
            ) =>
        {
            let synced = sync_with_trunk(
                &state.paths.repo,
                &state.integration,
                &state.paths.trunk_base,
                &mut state.verified_watermark,
                cfg,
                |candidate, log| {
                    Ok(rebased_candidate_verdict(
                        &candidate,
                        &mut integrity,
                        &state.paths.base,
                        &acceptance,
                        gate,
                        log,
                        state.ctx,
                    )? == RebaseVerdict::Passed)
                },
                &state.paths.directory,
                &mut state.report,
                &mut trunk_rewrites,
                state.ctx,
            )?;
            for (_, origin) in &mut acceptance {
                if let Some(sha) = origin {
                    if let Some(rebased) = trunk_rewrites.get(sha) {
                        sha.clone_from(rebased);
                    }
                }
            }
            state.tip.clone_from(&state.verified_watermark);
            if state.tip != fast_tip {
                save_integration_tips(
                    &state.integration,
                    &state.paths.tip_file,
                    &state.verified_watermark,
                    &state.tip,
                )?;
            }
            synced
        }
        _ => true,
    };

    // The initial candidate can publish immediately. Each changed CAS candidate
    // must independently pass this same run-wide audit inside the verifier.
    let mut audit = |integrity: &IntegrityState<'_>, tree: &Path, tip: &str| {
        let base = state.paths.base.as_str();
        if tip == base {
            return Ok(());
        }
        publication_audit(mutation.mode, || {
            reset(tree, tip, state.ctx)?;
            let proof = integrity.run_mutation(tree, "run", base, tip)?;
            let passed =
                !state.ctx.stopped() && audit_passed(&proof, base, tip, mutation.min_kill_pct);
            state.event_log.mutation_verdict(
                "run",
                mutation.mode.as_str(),
                passed,
                proof.killed,
                proof.survived,
                proof.timed_out,
                proof.uncompiled,
                proof.kill_rate_pct,
            );
            record_mutation_sensitivity(&state.assist, &proof);
            state.metrics.mutants_killed = state.metrics.mutants_killed.max(proof.killed);
            state.metrics.mutants_survived = state.metrics.mutants_survived.max(proof.survived);
            crate::mutation::save_proof_certificate(&state.paths.directory, &proof)?;
            Ok(passed)
        })
    };
    let audit_error = audit(
        &integrity,
        &state.integration.path,
        &state.verified_watermark,
    )
    .err();
    let mut publish_rewrites = Default::default();
    let mut publish_quarantine = Default::default();
    let publication = if audit_error.is_some()
        || !contract_review.is_empty()
        || !state.plan_review.is_empty()
    {
        for detail in contract_review {
            record(&mut state.report, &format!("# contract_review\t{detail}"))?;
        }
        for detail in &state.plan_review {
            record(&mut state.report, &format!("# plan_review\t{detail}"))?;
        }
        let reason = if let Some(error) = audit_error {
            let detail = format!(
                "mutation audit rejected {}: {error}",
                state.verified_watermark
            );
            record(&mut state.report, &format!("# mutation_rejected\t{detail}"))?;
            eprintln!("swarm: {detail}");
            detail
        } else if state.plan_review.is_empty() {
            format!(
                "{} unresolved interface agreement(s) require review",
                contract_review.len()
            )
        } else {
            format!("{} unresolved plan requirement(s) and {} unresolved interface agreement(s) require review",
                state.plan_review.len(), contract_review.len())
        };
        state.event_log.publish_event(
            state
                .options
                .publish_policy
                .map_or("default", |policy| policy.as_str()),
            &state.paths.branch,
            "review_required",
            &state.verified_watermark,
            &reason,
        );
        Publication {
            status: "review_required",
            ref_name: String::new(),
            tip: String::new(),
            reason,
        }
    } else if let Some(policy) =
        publish_policy_in_force(state.options.publish_policy, state.target_existed)
    {
        let verified_tip = state.verified_watermark.clone();
        let publisher = CasPublisher::new(
            &state.paths.repo,
            Some(state.integration.objects_repo.clone()),
            crate::publish::run_ref_id(&state.paths.directory),
            policy,
        );
        if state.target_existed {
            if verified_tip != state.last_published_sha {
                let retry_cfg = PublishRetryConfig {
                    union_mode: state.union_mode,
                    ..PublishRetryConfig::default()
                };
                let mut reverify_seq = 0usize;
                let published = publish_with_rebase_verification(
                    &publisher,
                    state.options.branch,
                    &state.integration.objects_repo,
                    &state.integration.path,
                    &state.last_published_sha,
                    &verified_tip,
                    &state.tip,
                    &retry_cfg,
                    // Verdict-only cache hits skip integrity and proof generation.
                    // The regular gate cache still supplies test manifests.
                    None,
                    state.ctx,
                    |candidate| {
                        reverify_seq += 1;
                        let log_path = state
                            .paths
                            .directory
                            .join(format!("publish-reverify-{reverify_seq}.log"));
                        let verdict = rebased_candidate_verdict(
                            &candidate,
                            &mut integrity,
                            &state.paths.base,
                            &acceptance,
                            gate,
                            &log_path,
                            state.ctx,
                        )?;
                        if verdict == RebaseVerdict::Passed {
                            if let Err(error) = audit(&integrity, candidate.tree, candidate.tip) {
                                eprintln!(
                                    "swarm: mutation audit rejected {}: {error}",
                                    candidate.tip
                                );
                                return Ok(RebaseVerdict::Failed);
                            }
                        }
                        Ok(verdict)
                    },
                );
                let pub_report = match published {
                    Ok(report) => report,
                    Err(error) => {
                        // Publication broke down part-way. Leave the verified
                        // commit findable in the source repository before the
                        // error ends the run.
                        match publisher.pin_unpublished(&verified_tip) {
                            Ok(kept) => eprintln!(
                                "swarm: publication failed; the verified work {verified_tip} is kept at {kept} in {}",
                                state.paths.repo.display()
                            ),
                            Err(pin_error) => eprintln!(
                                "swarm: publication failed and the verified work {verified_tip} could not be pinned in the source repository ({pin_error}); it remains in {}",
                                state.integration.objects_repo.display()
                            ),
                        }
                        return Err(error);
                    }
                };
                state
                    .verified_watermark
                    .clone_from(&pub_report.watermark_sha);
                if state.tip != pub_report.fast_tip_sha {
                    state.tip.clone_from(&pub_report.fast_tip_sha);
                    publish_tip(&state.paths.tip_file, &state.tip)?;
                }
                publish_rewrites = pub_report.rewritten_commits;
                publish_quarantine = pub_report.effective_quarantines;
                match pub_report.outcome {
                    PublishOutcome::Published { old_sha, new_sha } => {
                        let reason = unmoved_publish_reason(&old_sha, &new_sha);
                        state.event_log.publish_event(
                            policy.as_str(),
                            state.options.branch,
                            "published",
                            &new_sha,
                            &format!(
                                "attempts={} rebases={}",
                                pub_report.attempts, pub_report.rebases
                            ),
                        );
                        Publication {
                            status: "published",
                            ref_name: state.paths.branch.clone(),
                            tip: new_sha,
                            reason: reason.to_owned(),
                        }
                    }
                    PublishOutcome::Staged {
                        ref_name,
                        tip_sha,
                        reason,
                    } => {
                        state.event_log.publish_event(
                            policy.as_str(),
                            &ref_name,
                            "staged",
                            &tip_sha,
                            &reason,
                        );
                        Publication {
                            status: "staged",
                            ref_name,
                            tip: tip_sha,
                            reason,
                        }
                    }
                    PublishOutcome::CasConflict { observed_tip } => {
                        state.event_log.publish_event(
                            policy.as_str(),
                            state.options.branch,
                            "conflict",
                            &observed_tip,
                            "rebased verification failed",
                        );
                        let kept = pub_report.unpublished_ref.unwrap_or_default();
                        let repo = crate::util::sh_quote(&state.paths.repo.to_string_lossy());
                        if kept.is_empty() {
                            eprintln!(
                                "swarm: {} moved to {observed_tip} and the verified work no longer passes on top of it. Nothing was published; the verified commit {} remains in {}.",
                                state.options.branch,
                                pub_report.watermark_sha,
                                state.integration.objects_repo.display()
                            );
                        } else {
                            eprintln!(
                                "swarm: {branch} moved to {observed_tip} and the verified work no longer passes on top of it. Nothing was published.\nswarm: the verified work ({tip}) is kept at {kept}. To recover it, fix it up against {branch} yourself, for example:\n  git -C {repo} switch -c recover-{slug} {kept}\n  git -C {repo} rebase {branch}\nthen merge it and delete the ref with `git -C {repo} update-ref -d {kept}`.",
                                branch = state.options.branch,
                                tip = pub_report.watermark_sha,
                                slug = kept.rsplit('/').next().unwrap_or("run"),
                            );
                        }
                        conflict_publication(kept, &pub_report.watermark_sha, &observed_tip)
                    }
                }
            } else {
                state.event_log.publish_event(
                    policy.as_str(),
                    state.options.branch,
                    "noop",
                    &verified_tip,
                    "no new verified commits",
                );
                let tip = git(
                    &state.paths.repo,
                    &["rev-parse", "--verify", &state.paths.branch],
                )
                .unwrap_or_default();
                noop_publication(&state.paths.branch, tip)
            }
        } else {
            let outcome = publisher.stage_commit(
                state.options.branch,
                &verified_tip,
                "publish policy is stage-ref",
            )?;
            let PublishOutcome::Staged {
                ref_name,
                tip_sha,
                reason,
            } = outcome
            else {
                unreachable!("stage_commit always returns a staged outcome")
            };
            state
                .event_log
                .publish_event(policy.as_str(), &ref_name, "staged", &tip_sha, &reason);
            Publication {
                status: "staged",
                ref_name,
                tip: tip_sha,
                reason,
            }
        }
    } else {
        if let Some(goal) = &state.ctx.goal {
            goal.before_publication()?;
        }
        state.integration.publish_branch(
            &state.paths.branch,
            &state.paths.base,
            &state.verified_watermark,
            state.ctx.goal.as_ref().is_some_and(|g| g.continuation),
        )?;
        if let Some(policy) = state.options.publish_policy {
            state.event_log.publish_event(
                policy.as_str(),
                state.options.branch,
                "published",
                &state.verified_watermark,
                "created new branch",
            );
        }
        Publication {
            status: "published",
            ref_name: state.paths.branch.clone(),
            tip: state.verified_watermark.clone(),
            reason: if state.ctx.goal.as_ref().is_some_and(|g| g.continuation) {
                "advanced goal branch".to_owned()
            } else {
                "created new branch".to_owned()
            },
        }
    };
    let publish_ok = !matches!(publication.status, "conflict" | "review_required");
    if state.ctx.stopped() {
        record(&mut state.report, stop_note(state.budget))?;
    }
    let tasks = finalize_tasks(
        &mut state,
        &publication,
        &trunk_rewrites,
        &publish_rewrites,
        &publish_quarantine,
    )?;
    let wall = state.start.elapsed().as_secs_f64();
    let m = &state.metrics;
    state.event_log.run_finished(
        state.options.branch,
        &publication.tip,
        m.landed,
        m.submitted,
        wall,
    );
    let conflict_rate = conflict_rate(m.conflicts, m.submitted);
    // Publishing onto a branch that existed saved where it was. Name that
    // ref: it is what `swarm rollback` takes, and nothing else prints it.
    let pre_publish_ref = CasPublisher::new(
        &state.paths.repo,
        None,
        crate::publish::run_ref_id(&state.paths.directory),
        PublishPolicy::FfClean,
    )
    .pre_publish_ref();
    let saved_tip = git(
        &state.paths.repo,
        &["rev-parse", "--verify", "--quiet", &pre_publish_ref],
    )
    .unwrap_or_default();
    let rollback_field = if rollback_ref_to_report(
        publication.status,
        state.target_existed,
        &saved_tip,
        &publication.tip,
    ) {
        format!("\trollback_ref={pre_publish_ref}")
    } else {
        String::new()
    };
    record(
        &mut state.report,
        &format!(
            "# {}\t{}\t{}\tlanded={}\tsubmitted={}\tconflicts={}\tconflict_rate={conflict_rate:.4}\trejected={}\tunioned={}\trepaired={}\tself_landed={}\tland_calls={}\tgates={}\twall_s={wall:.3}\tverified_tip={}\tfast_tip={}\treason={}\tagent_s_total={:.3}\tqueue_s_max={:.3}\tlanded_per_hour={:.1}{rollback_field}",
            publication.status,
            publication.ref_name,
            publication.tip,
            m.landed,
            m.submitted,
            m.conflicts,
            m.rejected,
            m.unioned,
            m.repaired,
            m.self_landed,
            m.land_calls,
            state.ctx.gates(),
            state.verified_watermark,
            state.tip,
            publication.reason.replace(['\n', '\r', '\t'], " "),
            m.agent_total,
            m.queue_max,
            landed_per_hour(m.landed, wall),
        ),
    )?;
    if !rollback_field.is_empty() {
        eprintln!(
            "swarm: {} was at {saved_tip} before this run; that commit is saved at {pre_publish_ref}. To undo the publish: swarm rollback {} {pre_publish_ref}",
            state.options.branch,
            crate::util::sh_quote(&state.paths.repo.to_string_lossy()),
        );
    }
    let assist_fields = finalize_assist(&state, &tasks);
    let summary = format!(
        "{{\"branch\": {}, \"tip\": {}, \"landed\": {}, \"submitted\": {}, \"conflicts\": {}, \"rejected\": {}, \"unioned\": {}, \"repaired\": {}, \"wall_s\": {wall:.3}, \"self_landed\": {}, \"land_calls\": {}, \"gates\": {}, \"agent_s_total\": {:.3}, \"queue_s_max\": {:.3}, \"interrupted\": {}, \"hedges\": {}, \"budget_exceeded\": {}, \"fast_tip\": {}, \"verified_tip\": {}, \"ssi_hazards\": {}, \"monotone_landings\": {}, \"structural_merges\": {}, \"mutants_killed\": {}, \"mutants_survived\": {}, \"publication\": {{\"status\": {}, \"ref_name\": {}, \"tip\": {}, \"reason\": {}}}, {assist_fields}}}\n",
        json_string(state.options.branch),
        json_string(&publication.tip),
        m.landed,
        m.submitted,
        m.conflicts,
        m.rejected,
        m.unioned,
        m.repaired,
        m.self_landed,
        m.land_calls,
        state.ctx.gates(),
        m.agent_total,
        m.queue_max,
        state.ctx.stopped(),
        m.hedges,
        state.budget.exceeded(),
        json_string(&state.tip),
        json_string(&state.verified_watermark),
        m.ssi_hazards,
        m.monotone_landings,
        m.structural_merges,
        m.mutants_killed,
        m.mutants_survived,
        json_string(publication.status),
        json_string(&publication.ref_name),
        json_string(&publication.tip),
        json_string(&publication.reason),
    );
    if !state.paths.directory.join("cost.json").exists() {
        if let Ok(costs) = crate::cost::RunCosts::read_with_models(
            &state.paths.directory,
            &tasks,
            &state.budget.pricing,
            &state.budget.task_models_snapshot(),
        ) {
            if let Some(total) = costs.total {
                let agent_fields: Vec<String> = costs
                    .agents
                    .iter()
                    .map(|(k, v)| format!("{}: {}", json_string(k), crate::cost::json_cost(*v)))
                    .collect();
                let payload = format!(
                    "{{\"total_usd\": {}, \"source\": \"swarm-tracker\", \"agents\": {{{}}}}}\n",
                    crate::cost::json_cost(Some(total)),
                    agent_fields.join(", ")
                );
                let _ = write_atomic(&state.paths.directory.join("cost.json"), payload.as_bytes());
            }
        }
    }
    write_summary(&state.paths.directory, &summary, state.gate_cache.as_ref())?;
    crate::progress::save(&state.paths.directory);
    let _ = crate::blocks::write_viz_html(
        &state.paths.directory,
        &state.paths.directory.join("blocks.html"),
    );
    if state.report.progress_on_stderr {
        eprintln!("Run details in {}", state.paths.directory.display());
    } else {
        println!("Run details in {}", state.paths.directory.display());
    }
    state.integration.remove()?;
    loop_result?;
    Ok(state.metrics.rejected == 0
        && trunk_synced
        && publish_ok
        && state.tip == state.verified_watermark
        && !state.ctx.stopped())
}

fn save_integration_tips(
    integration: &Integration,
    tip_file: &Path,
    verified_tip: &str,
    fast_tip: &str,
) -> io::Result<()> {
    integration.sync_commit_to_objects(fast_tip)?;
    if verified_tip != fast_tip {
        integration.sync_commit_to_objects(verified_tip)?;
    }
    git(
        &integration.objects_repo,
        &["update-ref", "refs/swarm/verified-watermark", verified_tip],
    )?;
    git(
        &integration.objects_repo,
        &["update-ref", "refs/swarm/fast-tip", fast_tip],
    )?;
    publish_tip(tip_file, fast_tip)
}

/// Tally what the assist mechanisms did, fold the run into the repository
/// memory when there is one, and return the fields for `summary.json`.
fn finalize_assist(state: &RunState<'_>, tasks: &RunDisposition) -> String {
    use std::sync::atomic::Ordering;

    use crate::assist::{
        now_unix, persist_notes, persist_run, read_accept_tally, read_check_tally,
        read_conflict_files, read_run_notes, runner_model, TaskRecord,
    };

    let directory = &state.paths.directory;
    let assist = &state.assist;
    let (mut check_runs, mut check_failures, mut check_rejections) = (0u32, 0u32, 0u32);
    let (mut accept_preflight_runs, mut accept_land_rejections) = (0u32, 0u32);
    let mut records: Vec<TaskRecord> = Vec::new();
    for (index, name) in state.task_names.iter().enumerate() {
        if name.is_empty() {
            continue;
        }
        let agent = format!("agent-{}", index + 1);
        let workspace = directory.join(&agent);
        let tally = read_check_tally(&workspace);
        check_runs += tally.runs;
        check_failures += tally.failures;
        check_rejections += tally.land_rejections;
        let accept_tally = read_accept_tally(&workspace);
        accept_preflight_runs += accept_tally.runs;
        accept_land_rejections += accept_tally.land_rejections;
        let rescue = tasks.rows.get(&format!("{agent}-rescue"));
        let Some(row) = rescue
            .filter(|row| {
                matches!(
                    row.outcome.as_str(),
                    "accepted" | "quarantined" | "unverified"
                )
            })
            .or_else(|| tasks.rows.get(&agent))
            .or(rescue)
        else {
            continue;
        };
        let files = if row.outcome == "accepted" && !row.commit.is_empty() {
            git(
                &state.integration.objects_repo,
                &[
                    "diff",
                    "--name-only",
                    "--no-renames",
                    &format!("{}~1", row.commit),
                    &row.commit,
                ],
            )
            .map(|out| {
                out.lines()
                    .filter(|l| !l.is_empty())
                    .take(40)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
        } else {
            Vec::new()
        };
        let land_attempts =
            crate::worker_git::read_text_no_follow(&workspace.join("land-attempts.log"))
                .map_or(0, |text| text.lines().count() as u32);
        records.push(TaskRecord {
            unix: now_unix(),
            run_id: state.run_id.clone(),
            task: name.clone(),
            outcome: row.outcome.clone(),
            agent_s: row.agent_s,
            land_attempts,
            check_failures: tally.failures,
            model: state
                .task_runners
                .get(index)
                .map(|runner| runner_model(runner))
                .unwrap_or_default(),
            files,
            conflict_files: read_conflict_files(&workspace),
        });
    }

    let notes = read_run_notes(directory).len();
    let mut spawn_parents: Vec<String> = Vec::new();
    let spawned_dir = directory.join("spawned");
    if spawned_dir.is_dir() {
        for index in 0..state.task_names.len() {
            let agent = format!("agent-{}", index + 1);
            let pfile = spawned_dir.join(format!("parent-{agent}.txt"));
            if let Ok(parent) = crate::worker_git::read_text_no_follow(&pfile) {
                let parent = parent.trim();
                if !parent.is_empty() {
                    spawn_parents.push(format!("{}: {}", json_string(&agent), json_string(parent)));
                }
            }
        }
    }
    let spawned_by_json = format!("{{{}}}", spawn_parents.join(", "));
    if let Some(memory_dir) = assist.memory_dir.as_deref() {
        let gates = assist
            .gate_samples
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        if let Err(error) = persist_run(memory_dir, &records, &gates) {
            eprintln!("swarm: could not update run memory: {error}");
        }
        if let Err(error) = persist_notes(directory, memory_dir) {
            eprintln!("swarm: could not save notes to run memory: {error}");
        }
        for (index, name) in state.task_names.iter().enumerate() {
            if name.is_empty() {
                continue;
            }
            let agent = format!("agent-{}", index + 1);
            let rescue = tasks.rows.get(&format!("{agent}-rescue"));
            let Some(row) = rescue
                .filter(|r| {
                    matches!(
                        r.outcome.as_str(),
                        "accepted" | "quarantined" | "unverified"
                    )
                })
                .or_else(|| tasks.rows.get(&agent))
                .or(rescue)
            else {
                continue;
            };
            if let Some(rec) = records.iter().find(|r| r.task == *name) {
                if let Some(mod_key) = crate::effort::module_key_for_files(&rec.files) {
                    let runner: &[String] = state
                        .task_runners
                        .get(index)
                        .map(Vec::as_slice)
                        .unwrap_or(&[]);
                    let tier = crate::effort::infer_effort_from_runner(runner)
                        .unwrap_or(crate::effort::EffortTier::Medium);
                    let first_pass_ok = row.outcome == "accepted" && row.repair_s <= 0.0;
                    let repaired = row.repair_s > 0.0;
                    let _ = crate::effort::record_brief_calibration(
                        memory_dir,
                        &mod_key,
                        tier,
                        0,
                        first_pass_ok,
                        repaired,
                    );
                }
            }
        }
    }
    let c = &assist.counters;
    format!(
        "\"check_runs\": {check_runs}, \"check_failures\": {check_failures}, \"check_land_rejections\": {check_rejections}, \"flake_reruns\": {}, \"flakes_caught\": {}, \"accept_first_runs\": {}, \"accept_first_failures\": {}, \"accept_runs\": {}, \"accept_failures\": {}, \"accept_preflight_runs\": {accept_preflight_runs}, \"accept_land_rejections\": {accept_land_rejections}, \"notes\": {notes}, \"spawned\": {}, \"spawned_by\": {spawned_by_json}, \"requeued\": {}",
        c.flake_reruns.load(Ordering::Relaxed),
        c.flakes_caught.load(Ordering::Relaxed),
        c.accept_first_runs.load(Ordering::Relaxed),
        c.accept_first_failures.load(Ordering::Relaxed),
        c.accept_runs.load(Ordering::Relaxed),
        c.accept_failures.load(Ordering::Relaxed),
        c.spawned.load(Ordering::Relaxed),
        c.requeued.load(Ordering::Relaxed),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn p1_publication_rejects_before_publish_but_report_is_advisory() {
        for mode in [MutationMode::Enforce, MutationMode::Report] {
            for result in [Ok(false), Err(io::Error::other("audit interrupted"))] {
                let mut published = false;
                let outcome = publication_audit(mode, || result).map(|()| published = true);
                assert_eq!(published, mode == MutationMode::Report);
                assert_eq!(outcome.is_err(), mode == MutationMode::Enforce);
            }
        }
        publication_audit(MutationMode::Off, || panic!("disabled audit ran")).unwrap();
    }

    #[test]
    fn p1_publication_cannot_reuse_pre_rebase_proof() {
        let mut report = MutationReport::from_outcomes("base".into(), "first".into(), 1, vec![]);
        report.killed = 1;
        assert!(audit_passed(&report, "base", "first", 100));
        assert!(!audit_passed(&report, "base", "rewritten", 100));
        assert!(!audit_passed(&report, "other", "first", 100));
        report.errors = 1;
        assert!(!audit_passed(&report, "base", "first", 100));
    }

    #[test]
    fn p1_publication_rebase_green_gate_still_checks_integrity() -> io::Result<()> {
        use crate::events::EventLog;
        use crate::process::RunContext;
        use crate::protect::ProtectMode;
        use crate::run::config::{RunOptions, SlotEnv};
        use crate::test_manifest::{ManifestFormat, TestManifest, TestOutcome, TestRecord};
        use crate::worker_git;
        use std::fs;

        let root = std::env::temp_dir().join(format!(
            "swarm-publication-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&root)?;
        let repo = root.join("repo");
        fs::create_dir(&repo)?;
        git(&repo, &["init", "--quiet", "-b", "main"])?;
        let commit = |body: &str| -> io::Result<String> {
            worker_git::write_tree_file(&repo, "tests.txt", body.as_bytes(), false)?;
            git(&repo, &["add", "tests.txt"])?;
            git(&repo, &["commit", "--quiet", "-m", "test"])?;
            git(&repo, &["rev-parse", "HEAD"])
        };
        let original = commit("original\n")?;
        let base = commit("original\nupstream\n")?;
        let tip = commit("original\nrewritten\n")?;
        let tree = root.join("gate");
        worker_git::create_detached_checkout(&repo, &tree, &tip)?;
        let candidate = RebasedCandidate {
            tree: &tree,
            base: &base,
            tip: &tip,
            rewrites: &HashMap::new(),
            previous_rewrites: &HashMap::new(),
        };
        let ctx = RunContext::isolated(true);
        let options = RunOptions {
            test: "true",
            ..RunOptions::default()
        };
        let cache = GateCache::open(root.join("cache"))?;
        let gate = Gate::from_run(
            &options,
            Some(&cache),
            SlotEnv {
                index: 1,
                port_base: 20000,
                port_stride: 10,
            },
            1,
            false,
            None,
            "",
            None,
            None,
            None,
            None,
        );
        let verify = |mode, protect, manifest, mutation| {
            let mut integrity =
                IntegrityState::new(protect, mode, true, &ctx, gate, EventLog::noop());
            integrity.seed_baseline_manifest(manifest);
            integrity.configure_v03(
                &original,
                crate::semantic::SsiMode::Off,
                crate::mutation::MutationConfig {
                    mode: mutation,
                    budget: 0,
                    ..Default::default()
                },
                None,
            );
            rebased_candidate_verdict(
                &candidate,
                &mut integrity,
                &original,
                &[],
                gate,
                &root.join("gate.log"),
                &ctx,
            )
        };
        assert_eq!(
            verify(ProtectMode::Lines, None, None, MutationMode::Off)?,
            RebaseVerdict::Passed
        );
        assert_eq!(
            verify(
                ProtectMode::Lines,
                Some("tests.txt"),
                None,
                MutationMode::Off
            )?,
            RebaseVerdict::Failed
        );
        let mut manifest = TestManifest::new(ManifestFormat::SwarmJsonl);
        manifest.insert("required".into(), TestRecord::new(TestOutcome::Passed));
        assert_eq!(
            verify(
                ProtectMode::Identity,
                None,
                Some(manifest),
                MutationMode::Off
            )?,
            RebaseVerdict::Failed
        );
        // With no mutation budget there is no evidence to satisfy Enforce.
        assert_eq!(
            verify(ProtectMode::Lines, None, None, MutationMode::Enforce)?,
            RebaseVerdict::Failed
        );
        assert_eq!(cache.stats().hits, 3);
        worker_git::remove_checkout(&tree)?;
        fs::remove_dir_all(root)
    }

    #[test]
    fn a_publish_that_moved_nothing_says_so_and_offers_no_rollback() {
        assert_eq!(unmoved_publish_reason("aaa", "bbb"), "");
        assert_eq!(unmoved_publish_reason("", ""), "");
        assert!(unmoved_publish_reason("aaa", "aaa").starts_with("no new commits"));

        // The saved ref is named only for a publish that moved a branch
        // which existed before the run.
        assert!(rollback_ref_to_report("published", true, "old", "new"));
        assert!(!rollback_ref_to_report("published", true, "old", "old"));
        assert!(!rollback_ref_to_report("published", true, "", "new"));
        assert!(!rollback_ref_to_report("published", false, "old", "new"));
        assert!(!rollback_ref_to_report("staged", true, "old", "new"));
    }

    #[test]
    fn an_accepted_row_ends_landed_verified_unverified_or_quarantined() {
        // (quarantine ref, verified, on the published ref, kept ref)
        let landed = final_accepted_status(None, true, true, "");
        assert_eq!(landed, None);
        assert_eq!(final_accepted_status(None, true, true, "refs/x"), None);

        let (outcome, detail) =
            final_accepted_status(Some("refs/swarm/quarantine/a-1"), true, true, "").unwrap();
        assert_eq!(outcome, "quarantined");
        assert!(detail.contains("refs/swarm/quarantine/a-1"), "{detail}");
        // Quarantine wins over everything else known about the commit.
        assert_eq!(
            final_accepted_status(Some("q"), false, false, "kept")
                .unwrap()
                .0,
            "quarantined"
        );

        for on_published_ref in [true, false] {
            let (outcome, detail) =
                final_accepted_status(None, false, on_published_ref, "kept").unwrap();
            assert_eq!(outcome, "unverified");
            assert!(detail.contains("full verification"), "{detail}");
        }

        let (outcome, detail) = final_accepted_status(None, true, false, "").unwrap();
        assert_eq!(
            (outcome, detail.as_str()),
            ("verified", "verified in the run object store")
        );
        let (outcome, detail) =
            final_accepted_status(None, true, false, "refs/swarm/unpublished/run-1").unwrap();
        assert_eq!(outcome, "verified");
        assert!(
            detail.ends_with("kept at refs/swarm/unpublished/run-1"),
            "{detail}"
        );
    }

    #[test]
    fn acceptance_is_replayed_only_where_a_rebased_candidate_can_exist() {
        // (trunk sync, target existed, publish policy)
        let cases = [
            ((false, false, false), false),
            ((true, false, false), true),
            ((false, true, true), true),
            // A new branch is created as verified: nothing is rebased.
            ((false, false, true), false),
            // No policy: an existing target is refused before the run starts.
            ((false, true, false), false),
            ((true, true, true), true),
        ];
        for ((trunk, existed, policy), expected) in cases {
            assert_eq!(
                needs_acceptance_replay(trunk, existed, policy),
                expected,
                "trunk={trunk} existed={existed} policy={policy}"
            );
        }
    }

    #[test]
    fn the_trunk_is_followed_only_with_fully_verified_landed_work() {
        // (fast tip, verified tip, trunk base, stopped)
        let cases = [
            (("c2", "c2", "c0", false), true),
            // A fast-only tail stays on its verified base for recovery.
            (("c3", "c2", "c0", false), false),
            // Nothing landed.
            (("c0", "c0", "c0", false), false),
            (("c2", "c2", "c0", true), false),
        ];
        for ((fast, verified, base, stopped), expected) in cases {
            assert_eq!(
                trunk_sync_due(fast, verified, base, stopped),
                expected,
                "fast={fast} verified={verified} base={base} stopped={stopped}"
            );
        }
    }

    #[test]
    fn a_publish_policy_applies_to_an_existing_branch_or_always_for_stage_ref() {
        use PublishPolicy::{DetachBlocked, FfClean, StageRef};
        assert_eq!(publish_policy_in_force(None, false), None);
        assert_eq!(publish_policy_in_force(None, true), None);
        for policy in [FfClean, StageRef, DetachBlocked] {
            assert_eq!(publish_policy_in_force(Some(policy), true), Some(policy));
        }
        // A new branch is created directly, except under `stage-ref`.
        assert_eq!(publish_policy_in_force(Some(FfClean), false), None);
        assert_eq!(publish_policy_in_force(Some(DetachBlocked), false), None);
        assert_eq!(
            publish_policy_in_force(Some(StageRef), false),
            Some(StageRef)
        );
    }

    #[test]
    fn publication_records_for_a_conflict_and_for_nothing_new() {
        let kept = conflict_publication("refs/swarm/unpublished/run-1".to_owned(), "v1", "m9");
        assert_eq!(kept.status, "conflict");
        assert_eq!(kept.ref_name, "refs/swarm/unpublished/run-1");
        assert_eq!(kept.tip, "v1");
        assert!(kept.reason.contains("against m9"), "{}", kept.reason);
        assert!(kept
            .reason
            .ends_with("kept at refs/swarm/unpublished/run-1"));

        // The verified commit could not be pinned: no ref and no tip to offer.
        let lost = conflict_publication(String::new(), "v1", "m9");
        assert_eq!(
            (lost.status, lost.ref_name.as_str(), lost.tip.as_str()),
            ("conflict", "", "")
        );
        assert_eq!(lost.reason, "rebased verification failed against m9");

        let noop = noop_publication("refs/heads/main", "t1".to_owned());
        assert_eq!(
            (noop.status, noop.ref_name.as_str(), noop.tip.as_str()),
            ("noop", "refs/heads/main", "t1")
        );
        assert_eq!(noop.reason, "no new verified commits");
        // The branch does not exist: there is no ref to name.
        let missing = noop_publication("refs/heads/main", String::new());
        assert_eq!((missing.ref_name.as_str(), missing.tip.as_str()), ("", ""));
    }

    #[test]
    fn rates_never_divide_by_zero() {
        assert_eq!(conflict_rate(0, 0), 0.0);
        assert_eq!(conflict_rate(1, 4), 0.25);
        assert_eq!(conflict_rate(3, 3), 1.0);
        assert_eq!(landed_per_hour(0, 0.0), 0.0);
        assert_eq!(landed_per_hour(2, 3600.0), 2.0);
        assert_eq!(landed_per_hour(1, 1800.0), 2.0);
        assert!(landed_per_hour(1, 0.0).is_finite());
    }
}
