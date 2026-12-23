//! Adaptive worker requests are collected after the runner exits, while its
//! private checkout is still leased. The scheduler owns all plan decisions.

use std::collections::{BTreeSet, VecDeque};
use std::io::{self, Read};
use std::path::{Component, Path};
use std::process::Stdio;
use std::thread::{Scope, ScopedJoinHandle};
use std::time::Duration;

use crate::communication::AttemptId;
use crate::dag::{parse_task_frontmatter, unknown_frontmatter_keys, DagScheduler};
use crate::process::{checked, git_command};
use crate::replan::{
    parse_suggestion, AcceptedProposal, Action, ApplyOutcome, Decision, PlanSnapshot, Proposal,
    ProposalKind, ReviewEvent, ReviewInput, ReviewLimits, ReviewOutcome, TaskSnapshot, TaskState,
};
use crate::worker_git::{read_tree_file, write_tree_file};

use super::report::record;
use super::scheduler::{
    check_plan_request, commit_proposal, refuse_proposal, LoopState, MutRunRef, SharedRunRef,
};
use super::state::{Event, Submission, Worked};

const MAX_REQUEST_BYTES: u64 = 16 * 1024;
const REQUEST: &str = ".swarm/plan-request";

pub(super) struct WorkerProposal {
    pub attempt: AttemptId,
    pub required: bool,
    pub proposal: Result<Proposal, String>,
    reviewed: Option<Resolution>,
}

pub(super) fn install_tools(tree: &Path, revision: u64) -> io::Result<()> {
    write_tree_file(
        tree,
        ".swarm/plan-revision",
        format!("{revision}\n").as_bytes(),
        false,
    )?;
    // Reserve one request per attempt. A runner stages it and exits normally
    // so its draft can be packaged before the queue decides.
    for (name, format) in [("propose", "json"), ("spawn", "md"), ("blocked-on", "dep")] {
        let write = if format == "dep" {
            "printf '%s\\n' \"$1\""
        } else {
            "head -c 16385 < \"$1\""
        };
        let script = format!(
            "#!/bin/sh\n\
             if [ \"$#\" -ne 1 ] || [ -z \"$1\" ]; then\n\
               echo 'usage: sh .swarm/{name} <{}>' >&2; exit 2\n\
             fi\n\
             for pending in .swarm/plan-request.*; do\n\
               if [ -e \"$pending\" ] || [ -L \"$pending\" ]; then\n\
                 echo 'One plan request is allowed per attempt' >&2; exit 1\n\
               fi\n\
             done\n\
             (set -C; {write} > {REQUEST}.{format}) || exit 2\n\
             echo 'Plan request staged. Exit normally so the queue can decide and preserve your draft.'\n",
            if format == "dep" { "task-name-or-id" } else { "file" }
        );
        write_tree_file(tree, format!(".swarm/{name}"), script.as_bytes(), true)?;
    }
    Ok(())
}

pub(super) fn read_request(
    tree: &Path,
    revision: u64,
    attempt: &AttemptId,
) -> Option<WorkerProposal> {
    let mut result = None;
    for format in ["json", "md", "dep"] {
        let raw = match read_tree_file(tree, format!("{REQUEST}.{format}"), MAX_REQUEST_BYTES) {
            Ok(raw) => String::from_utf8(raw).map_err(|_| "request must be UTF-8".to_owned()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => Err(format!("cannot read {REQUEST}.{format}: {error}")),
        };
        if result.is_some() {
            result = Some((
                true,
                Err("only one plan request is allowed per attempt".into()),
            ));
            break;
        }
        let proposal = raw.and_then(|raw| match format {
            "json" => parse_suggestion(&raw).map_err(|e| e.replace("review response", "proposal")),
            "md" => legacy_spawn(&raw, revision),
            _ => Ok(Proposal {
                kind: ProposalKind::ExistingDependency,
                name: raw.trim().into(),
                reason: "Requester reported a blocking dependency".into(),
                paths: Vec::new(),
                depends_on: Vec::new(),
                blocking: true,
                revision,
                overrides: BTreeSet::new(),
            }),
        });
        let required = proposal.as_ref().map_or(format != "md", |p| p.blocking);
        result = Some((required, proposal));
    }
    result.map(|(required, proposal)| WorkerProposal {
        attempt: attempt.clone(),
        reviewed: None,
        required,
        proposal,
    })
}

fn legacy_spawn(raw: &str, revision: u64) -> Result<Proposal, String> {
    let (meta, reason) = parse_task_frontmatter(raw);
    let unknown = unknown_frontmatter_keys(raw);
    if meta.runner.is_some()
        || meta.model.is_some()
        || meta.effort.is_some()
        || meta.budget_usd.is_some()
        || meta.accept.is_some()
        || meta.accept_first
        || !meta.allow_test_changes.is_empty()
        || unknown.iter().any(|key| key != "paths")
    {
        return Err("adaptive spawn cannot override execution settings or protections".into());
    }
    let name = meta
        .name
        .ok_or("adaptive spawn needs a name in task frontmatter")?;
    let paths_header = raw
        .lines()
        .skip(1)
        .take_while(|line| line.trim() != "---")
        .find_map(|line| line.trim().strip_prefix("paths:"));
    let paths = paths_header.map_or_else(Vec::new, |value| {
        parse_task_frontmatter(&format!("---\ndepends_on:{value}\n---\n"))
            .0
            .depends_on
    });
    Ok(Proposal {
        kind: ProposalKind::FollowUp,
        name,
        reason: reason.trim().into(),
        paths,
        depends_on: meta.depends_on,
        blocking: false,
        revision,
        overrides: BTreeSet::new(),
    })
}

pub(super) fn valid_path(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= 1024
        && !path.contains(char::is_control)
        && path.split('/').all(|part| {
            !matches!(
                part.to_ascii_lowercase().as_str(),
                "" | "." | ".." | ".git" | ".swarm"
            )
        })
        && Path::new(path)
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
}

pub(super) fn review(
    shared: SharedRunRef<'_>,
    executable: &str,
    attempt: &AttemptId,
    tip: &str,
    prompt: &str,
    limit: Duration,
    max_output: usize,
) -> io::Result<Vec<u8>> {
    let started = std::time::Instant::now();
    let work = shared.paths.directory.join("plan-review").join(&attempt.0);
    std::fs::create_dir_all(&work)?;
    let tree = work.join("tree");
    crate::worker_git::create_detached_checkout(&shared.integration.objects_repo, &tree, tip)?;
    let input = work.join("input");
    swarm_workspace::write_atomic(&input, prompt.as_bytes())?;
    let executable = Path::new(executable);
    let executable = if executable.is_relative() && executable.components().count() > 1 {
        shared.paths.repo.join(executable)
    } else {
        executable.to_path_buf()
    };
    let request = crate::sandbox::SandboxRequest {
        role: crate::sandbox::SandboxRole::Worker,
        config: shared.options.effective_sandbox_config(),
        cwd: tree.clone(),
        source_repo: shared.paths.repo.clone(),
        coordinator_dir: shared.paths.directory.clone(),
        objects_dir: Some(shared.paths.objects_dir.clone()),
        integration_dir: Some(shared.integration.path.clone()),
        worker_workspace: None,
        notes_file: None,
        extra_writable: Vec::new(),
    };
    let mut command = crate::sandbox::build_sandboxed_command(
        &request,
        executable
            .to_str()
            .ok_or_else(|| io::Error::other("--plan-reviewer path must be UTF-8"))?,
        &[],
    )?;
    command
        .current_dir(&tree)
        .stdin(std::fs::File::open(&input)?)
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let limit = limit.saturating_sub(started.elapsed());
    if limit.is_zero() || shared.ctx.stopped() {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "plan review stopped or timed out during setup",
        ));
    }
    let mut child = crate::process::spawn_in_group(&mut command)?;
    let output = child.stdout.take().expect("piped reviewer stdout");
    std::thread::scope(|scope| {
        let reader = scope.spawn(move || {
            let mut bytes = Vec::new();
            output.take(max_output as u64 + 1).read_to_end(&mut bytes)?;
            Ok::<_, io::Error>(bytes)
        });
        let status = crate::process::wait_limited(&mut child, Some(limit), shared.ctx)?;
        let bytes = reader
            .join()
            .map_err(|_| io::Error::other("reading plan reviewer output failed"))??;
        if bytes.len() > max_output || status.is_some_and(|status| status.success()) {
            Ok(bytes)
        } else {
            Err(io::Error::other("plan reviewer failed or timed out"))
        }
    })
}

pub(super) fn handle_worker_proposal(
    shared: SharedRunRef<'_>,
    mut_run: &mut MutRunRef<'_>,
    ls: &mut LoopState,
    scheduler: &mut DagScheduler,
    submission: &mut Submission,
    request: WorkerProposal,
) -> io::Result<bool> {
    use crate::communication::EventPayload;
    let task = submission.task;
    let mut recipients = BTreeSet::from([task]);
    let operation_id = format!("worker-{}", request.attempt.0);
    let mut action = if request.reviewed.is_some() {
        "defer"
    } else {
        "reject"
    };
    let mut parked = false;
    let result = request.proposal.and_then(|mut proposal| {
        check_plan_request(shared, ls, submission)?;
        if let Ok(owner) = resolve_plan_task(&proposal.name, &ls.task_names) {
            recipients.insert(owner);
        }
        let decision = if let Some(reviewed) = request.reviewed {
            let (replacement, reason) = reviewed?;
            proposal = replacement;
            let mut decision = evaluate_worker_proposal(ls, scheduler, task, &mut proposal)?;
            decision.reason = format!("{reason}; {}", decision.reason);
            decision
        } else {
            evaluate_worker_proposal(ls, scheduler, task, &mut proposal)?
        };
        if !matches!(
            decision.action,
            Action::AddPrerequisite | Action::AddFollowUp | Action::AddDependency
        ) {
            return Err(decision.reason);
        }
        let accepted = AcceptedProposal {
            operation_id,
            proposal,
            decision,
        };
        let (did_park, outcome) =
            commit_proposal(shared, mut_run, ls, scheduler, submission, &accepted)?;
        action = match accepted.decision.action {
            Action::AddPrerequisite => "add_prerequisite",
            Action::AddFollowUp => "add_follow_up",
            _ => "add_dependency",
        };
        parked = did_park;
        let revision = match outcome {
            ApplyOutcome::Committed { revision } | ApplyOutcome::AlreadyCommitted { revision } => {
                revision
            }
            ApplyOutcome::Refused(reason) => return Err(reason),
        };
        if let Some(change) = ls
            .plan
            .changes
            .iter()
            .find(|change| change.revision == revision)
        {
            if let Some(added) = &change.added {
                recipients.insert(added.slot);
            }
            if let Some(park) = &change.parked {
                recipients.insert(park.after);
            }
        }
        for name in &accepted.proposal.depends_on {
            if let Ok(index) = resolve_plan_task(name, &ls.task_names) {
                recipients.insert(index);
            }
        }
        Ok(accepted.decision.reason)
    });
    let reason = match result {
        Ok(reason) => reason,
        Err(reason) => {
            refuse_proposal(shared, submission, request.required, &reason);
            reason
        }
    };
    let reason: String = reason
        .replace(char::is_control, " ")
        .chars()
        .take(2000)
        .collect();
    let revision = ls.plan.revision;
    record(
        mut_run.report,
        &format!(
            "# plan_decision\tagent-{}\t{action}\t{revision}\t{reason}",
            task + 1
        ),
    )?;
    if let Some(mail) = shared.mail {
        mail.lock().unwrap().plan_decision(
            task,
            &request.attempt,
            &recipients,
            EventPayload::PlanDecision {
                action: action.into(),
                revision,
                reason,
                required: request.required,
            },
        )?;
    }
    Ok(parked)
}

fn resolve_plan_task(name: &str, names: &[String]) -> Result<usize, String> {
    let matches: Vec<_> = names
        .iter()
        .enumerate()
        .filter(|(index, known)| {
            !known.is_empty() && (known.as_str() == name || name == format!("agent-{}", index + 1))
        })
        .map(|(index, _)| index)
        .collect();
    match matches.as_slice() {
        [index] => Ok(*index),
        [] => Err(format!("unknown plan task '{name}'")),
        _ => Err(format!("ambiguous plan task '{name}'")),
    }
}

fn plan_snapshot(ls: &LoopState, scheduler: &DagScheduler, proposal: &Proposal) -> PlanSnapshot {
    let graph = scheduler.graph();
    let tasks = ls
        .task_names
        .iter()
        .enumerate()
        .filter(|(_, name)| !name.is_empty())
        .map(|(index, name)| {
            let paths = ls
                .plan
                .changes
                .iter()
                .filter_map(|change| change.added.as_ref())
                .find(|added| added.slot == index)
                .map_or_else(
                    || ls.original_paths.get(index).cloned().unwrap_or_default(),
                    |added| added.paths.iter().cloned().collect(),
                );
            TaskSnapshot {
                name: name.clone(),
                stable_key: name.clone(),
                owner: Some(name.clone()),
                paths,
                dependencies: graph
                    .dependencies_of(index)
                    .iter()
                    .map(|&dep| ls.task_names[dep].clone())
                    .collect(),
                state: if scheduler.is_landed(index) {
                    TaskState::Succeeded
                } else if scheduler.is_failed(index) {
                    TaskState::Failed
                } else if scheduler.is_running(index) {
                    TaskState::Running
                } else {
                    TaskState::Pending
                },
                assignment_acknowledged: false,
            }
        })
        .collect();
    // Ordinary runs have no pinned path list. Only validated concrete paths
    // enter this snapshot. New assignments keep that exact scope at landing.
    PlanSnapshot {
        revision: ls.plan.revision,
        tasks,
        dag: graph.clone(),
        allowed_paths: proposal
            .paths
            .iter()
            .filter(|path| valid_path(path))
            .cloned()
            .collect(),
        remaining_slots: (0..ls.total_tasks)
            .filter(|&index| scheduler.is_dormant(index))
            .count(),
        remaining_time_seconds: 1,
        remaining_cost_usd_micros: 1,
        max_time_seconds: 1,
        max_cost_usd_micros: 1,
        pinned_goal: false,
        pinned_paths: BTreeSet::new(),
    }
}

fn evaluate_worker_proposal(
    ls: &LoopState,
    scheduler: &DagScheduler,
    task: usize,
    proposal: &mut Proposal,
) -> Result<Decision, String> {
    if proposal.revision != ls.plan.revision {
        return Err(format!(
            "stale proposal revision {}, current revision is {}",
            proposal.revision, ls.plan.revision
        ));
    }
    if proposal.name.trim().is_empty()
        || proposal.name.len() > 200
        || proposal.name.contains(char::is_control)
        || matches!(proposal.name.as_str(), "self" | "parent")
        || proposal.reason.chars().count() > 2000
        || proposal.paths.len() > 64
        || proposal.depends_on.len() > 64
    {
        return Err(
            "proposal exceeds name, 2,000-character reason, path or dependency limits".into(),
        );
    }
    if let Some(path) = proposal.paths.iter().find(|path| !valid_path(path)) {
        return Err(format!(
            "proposal is outside the repository file scope: {path:?}"
        ));
    }
    if proposal.blocking && ls.requeues[task] > 0 {
        return Err("requester has already used its one restart".into());
    }
    match proposal.kind {
        ProposalKind::ExistingDependency if proposal.blocking && proposal.depends_on.is_empty() => {
            let dep = resolve_plan_task(&proposal.name, &ls.task_names)?;
            let mut projected = scheduler.clone();
            projected.requeue(task, Some(dep))?;
            if scheduler.is_landed(dep) {
                return Err(format!("dependency '{}' has already landed", proposal.name));
            }
            proposal.name.clone_from(&ls.task_names[dep]);
        }
        ProposalKind::Prerequisite if proposal.blocking => {}
        ProposalKind::FollowUp if !proposal.blocking => {}
        ProposalKind::Absorb => {}
        _ => {
            return Err("proposal kind, blocking status or dependency list are incompatible".into())
        }
    }
    for dep in &mut proposal.depends_on {
        if dep == &proposal.name {
            return Err(format!("dependency '{dep}' would create a cycle"));
        }
        let index = match dep.as_str() {
            "self" => task,
            "parent" if !ls.task_names.iter().any(|name| name == "parent") => task,
            _ => resolve_plan_task(dep, &ls.task_names)?,
        };
        if scheduler.is_failed(index) {
            return Err(format!("dependency '{dep}' already failed"));
        }
        if proposal.blocking && scheduler.depends_transitively(index, task) {
            return Err(format!("dependency '{dep}' would create a cycle"));
        }
        dep.clone_from(&ls.task_names[index]);
    }
    let snapshot = plan_snapshot(ls, scheduler, proposal);
    if matches!(
        proposal.kind,
        ProposalKind::Prerequisite | ProposalKind::FollowUp
    ) && !proposal.paths.is_empty()
    {
        let mut owners = snapshot.tasks.iter().filter(|owner| {
            owner.name == proposal.name
                || proposal.paths.iter().any(|path| owner.paths.contains(path))
        });
        if let Some(owner) = owners.next() {
            if owners.next().is_some()
                || !proposal.paths.iter().all(|path| owner.paths.contains(path))
            {
                return Ok(Decision {
                    action: Action::RequestOwnerAcknowledgement,
                    reason: "existing ownership overlaps the requested scope; owner acknowledgement is required".into(),
                    stable_key: None,
                });
            }
        }
    }
    if proposal.kind == ProposalKind::FollowUp && snapshot.remaining_slots == 0 {
        return Err("no task slots remain for new work".into());
    }
    let decision = crate::replan::evaluate(proposal, &ls.task_names[task], &snapshot, &[]);
    if let Action::ReuseOwner(owner) = &decision.action {
        if !proposal.blocking {
            return Err(format!(
                "extra scope declined because existing task '{owner}' owns the work"
            ));
        }
        proposal.kind = ProposalKind::ExistingDependency;
        proposal.name.clone_from(owner);
        proposal.depends_on.clear();
        return evaluate_worker_proposal(ls, scheduler, task, proposal);
    }
    Ok(decision)
}

type Resolution = Result<(Proposal, String), String>;
type ReviewThread<'scope> = ScopedJoinHandle<'scope, (Duration, Resolution)>;

/// Only the front submission can spend a review attempt. Later proposals
/// must see its committed revision before evaluation. Each entry retains a
/// live worker slot, bounding the FIFO and keeping the DAG from failing a
/// requester or ending the run before its decision.
#[derive(Default)]
pub(super) struct Reviews<'scope> {
    waiting: VecDeque<Submission>,
    running: Option<ReviewThread<'scope>>,
}

impl<'scope> Reviews<'scope> {
    /// Poll between events and on idle ticks. Only plan requests queue
    /// behind a reviewer. Other worker and gate events pass straight through.
    pub(super) fn next_event<'env>(
        &mut self,
        scope: &'scope Scope<'scope, 'env>,
        shared: SharedRunRef<'env>,
        tip: &str,
        ls: &LoopState,
        scheduler: Option<&DagScheduler>,
        mut next: impl FnMut() -> Option<Event>,
    ) -> Option<Event> {
        loop {
            if let Some(done) = scheduler.and_then(|dag| self.poll(scope, shared, tip, ls, dag)) {
                return Some(Event::Done(done));
            }
            let event = next()?;
            if let Event::Done(mut submission) = event {
                if shared.options.assist.collaboration == crate::assist::Collaboration::Adaptive {
                    if let Err(reason) = check_assignment_scope(shared, ls, &submission) {
                        submission.result = Ok(Worked::Rejected(reason));
                    }
                }
                if scheduler.is_some() && submission.plan_request.is_some() {
                    self.waiting.push_back(submission);
                    continue;
                }
                return Some(Event::Done(submission));
            }
            return Some(event);
        }
    }

    fn poll<'env>(
        &mut self,
        scope: &'scope Scope<'scope, 'env>,
        shared: SharedRunRef<'env>,
        tip: &str,
        ls: &LoopState,
        scheduler: &DagScheduler,
    ) -> Option<Submission> {
        let submission = self.waiting.front_mut()?;
        let request = submission.plan_request.as_ref()?;
        if self.running.is_none() {
            // Preflight only. Decisions and mutations use live state in
            // handle_worker_proposal, including after cancellation.
            let review = request.proposal.clone().ok().and_then(|mut proposal| {
                check_plan_request(shared, ls, submission).ok()?;
                let decision =
                    evaluate_worker_proposal(ls, scheduler, submission.task, &mut proposal).ok()?;
                matches!(
                    decision.action,
                    Action::Defer | Action::RequestOwnerAcknowledgement
                )
                .then_some((proposal, decision.reason))
            });
            if let Some((proposal, reason)) = review {
                match start_review(
                    scope,
                    shared,
                    tip,
                    ls,
                    scheduler,
                    submission,
                    &request.attempt,
                    proposal,
                    &reason,
                ) {
                    Ok(thread) => self.running = Some(thread),
                    Err(error) => submission.plan_request.as_mut()?.reviewed = Some(Err(error)),
                }
            }
        }
        self.take_ready()
    }

    // On a fatal queue error the coordinator has already requested stop.
    // Release all leases before the worker scope joins, and reap the reviewer.
    pub(super) fn abort(&mut self) {
        self.waiting.clear();
        if let Some(thread) = self.running.take() {
            let _ = thread.join();
        }
    }

    fn take_ready(&mut self) -> Option<Submission> {
        if self
            .running
            .as_ref()
            .is_some_and(|thread| !thread.is_finished())
        {
            return None;
        }
        let mut submission = self.waiting.pop_front()?;
        if let Some(thread) = self.running.take() {
            let (elapsed, result) = thread
                .join()
                .unwrap_or_else(|_| (Duration::ZERO, Err("plan reviewer thread failed".into())));
            submission.timing.agent += elapsed;
            submission
                .plan_request
                .as_mut()
                .expect("queued proposal")
                .reviewed = Some(result);
        }
        Some(submission)
    }
}

#[allow(clippy::too_many_arguments)]
fn start_review<'scope, 'env>(
    scope: &'scope Scope<'scope, 'env>,
    shared: SharedRunRef<'env>,
    tip: &str,
    ls: &LoopState,
    scheduler: &DagScheduler,
    submission: &Submission,
    attempt: &AttemptId,
    proposal: Proposal,
    reason: &str,
) -> Result<ReviewThread<'scope>, String> {
    let executable =
        shared.options.assist.plan_reviewer.ok_or_else(|| {
            format!("{reason}; deferred because no --plan-reviewer was configured")
        })?;
    // The reviewer executable has no pricing contract. An enforced monetary
    // cap cannot authorize an invocation whose cost is unknown.
    if shared.options.max_cost_usd.is_some() || shared.budget.task_limit(submission.task).is_some()
    {
        return Err(format!(
            "{reason}; reviewer cost cannot be bounded by the active budget"
        ));
    }
    let remaining_time = shared
        .options
        .timeout
        .map_or(Duration::from_secs(30), |limit| {
            limit
                .saturating_sub(submission.timing.agent)
                .min(Duration::from_secs(30))
        });
    if remaining_time.is_zero() || shared.ctx.stopped() {
        return Err(format!("{reason}; review time budget is exhausted"));
    }
    let counter = shared.paths.directory.join("plan-review-attempts");
    if !crate::replan::record_attempt(&counter, &attempt.0)
        .map_err(|error| format!("{reason}; could not record reviewer attempt: {error}"))?
    {
        return Err(format!("{reason}; review attempt already recorded or three review attempts already used in this run"));
    }
    // Enrich an already authorized review only. Neither signal can trigger
    // another invocation or grant authority over a contract.
    let dispute = shared.mail.is_some_and(|mail| {
        mail.lock()
            .unwrap()
            .has_contract_dispute(submission.task)
            .unwrap_or(false)
    });
    let event = ReviewEvent::for_proposal(dispute, ls.land_loops.get(&submission.task));
    let snapshot = plan_snapshot(ls, scheduler, &proposal);
    let requester = ls.task_names[submission.task].clone();
    let attempt = attempt.clone();
    let tip = tip.to_owned();
    let reason = reason.to_owned();
    spawn_review(scope, move || {
        let evidence = [crate::util::untrusted_block(&[
            format!("Requester: {requester}"),
            format!("Current revision: {}", snapshot.revision),
            format!("Proposal: {proposal:?}"),
        ])];
        let decisions = [reason.to_owned()];
        let allowed_options = ["Return a proposal with disjoint scope, or reuse an existing task if it covers the requirement. Use exactly kind, name, reason, paths, depends_on, blocking and revision.".to_owned()];
        let outcome = crate::replan::arbitrate(
            &ReviewInput {
                event,
                goal:
                    "Resolve the outstanding adaptive plan request within the existing run protections.",
                evidence: &evidence,
                decisions: &decisions,
                allowed_options: &allowed_options,
                request_key: &attempt.0,
            },
            &snapshot,
            &[],
            &requester,
            0,
            &ReviewLimits {
                remaining_time,
                remaining_cost_micros: u64::MAX,
                max_output_bytes: 16 * 1024,
            },
            |prompt, limit, max_output| {
                review(shared, executable, &attempt, &tip, prompt, limit, max_output)
            },
        );
        resolve_review(outcome, &proposal, reason)
    })
}

fn spawn_review<'scope, 'env>(
    scope: &'scope Scope<'scope, 'env>,
    run: impl FnOnce() -> Resolution + Send + 'scope,
) -> Result<ReviewThread<'scope>, String> {
    std::thread::Builder::new()
        .name("plan-review".into())
        .spawn_scoped(scope, move || {
            let started = std::time::Instant::now();
            let result = run();
            (started.elapsed(), result)
        })
        .map_err(|error| format!("could not start plan reviewer: {error}"))
}

fn resolve_review(outcome: ReviewOutcome, proposal: &Proposal, reason: String) -> Resolution {
    match outcome {
        ReviewOutcome::Accepted(mut replacement, explanation)
            if replacement.blocking == proposal.blocking =>
        {
            // Only the worker's requested paths can be delegated to a reviewer.
            if replacement
                .paths
                .iter()
                .any(|path| !proposal.paths.contains(path))
            {
                return Err(format!(
                    "{reason}; reviewer tried to expand the requested paths"
                ));
            }
            replacement.overrides.clear();
            Ok((
                replacement,
                format!("reviewer suggested a resolution: {explanation}"),
            ))
        }
        ReviewOutcome::Accepted(..) => {
            Err(format!("{reason}; reviewer changed required-work status"))
        }
        ReviewOutcome::Defer(detail) => Err(format!("{reason}; {detail}")),
        ReviewOutcome::NotNeeded => Err(reason),
    }
}

pub(super) fn assignment_paths(ls: &LoopState, task: usize) -> Option<&[String]> {
    ls.plan
        .changes
        .iter()
        .filter_map(|change| change.added.as_ref())
        .find(|added| added.slot == task && !added.paths.is_empty())
        .map(|added| added.paths.as_slice())
}

pub(super) fn out_of_scope(output: &[u8], scope: &[String]) -> Option<String> {
    output
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty())
        .find(|path| !scope.iter().any(|allowed| allowed.as_bytes() == *path))
        .map(|path| String::from_utf8_lossy(path).into_owned())
}

pub(super) fn check_assignment_scope(
    shared: SharedRunRef<'_>,
    ls: &LoopState,
    submission: &Submission,
) -> Result<(), String> {
    let Some(scope) = assignment_paths(ls, submission.task) else {
        return Ok(());
    };
    let Ok(Worked::Commit(commit)) = &submission.result else {
        return Ok(());
    };
    crate::worker_git::require_object_id(commit, "adaptive submission")
        .map_err(|e| e.to_string())?;
    let output = checked(
        git_command(&shared.integration.objects_repo).args([
            "diff",
            "--no-ext-diff",
            "--no-renames",
            "--name-only",
            "-z",
            &format!("{commit}~1"),
            commit,
            "--",
        ]),
        "inspect changed paths in adaptive submission",
    )
    .map_err(|e| e.to_string())?;
    if let Some(path) = out_of_scope(&output.stdout, scope) {
        return Err(format!(
            "adaptive task '{}' changed path outside its assignment: {path}",
            ls.task_names[submission.task]
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hedge::Racer;
    use std::sync::mpsc;
    use std::time::Instant;

    fn submission(task: usize) -> Submission {
        Submission {
            task,
            workspace: Default::default(),
            timing: Default::default(),
            result: Ok(Worked::Nothing),
            plan_request: Some(Box::new(WorkerProposal {
                attempt: AttemptId(format!("attempt-{task}")),
                required: true,
                proposal: Err("fixture".into()),
                reviewed: None,
            })),
            racer: Racer::Primary,
            ready: Instant::now(),
            slot_release: None,
        }
    }

    #[test]
    fn p1_replan_pending_review_polls_without_blocking_or_overtaking() {
        std::thread::scope(|scope| {
            let (release, wait) = mpsc::channel();
            let coordinator = std::thread::current().id();
            let thread = spawn_review(scope, move || {
                assert_ne!(std::thread::current().id(), coordinator);
                wait.recv_timeout(Duration::from_secs(5)).unwrap();
                Err("deferred".into())
            })
            .unwrap();
            let mut reviews = Reviews {
                waiting: VecDeque::from([submission(2), submission(1)]),
                running: Some(thread),
            };
            assert!(reviews.take_ready().is_none());
            release.send(()).unwrap();
            let started = Instant::now();
            let first = loop {
                if let Some(done) = reviews.take_ready() {
                    break done;
                }
                assert!(started.elapsed() < Duration::from_secs(5));
                std::thread::yield_now();
            };
            assert_eq!(first.task, 2);
            assert_eq!(
                first.plan_request.unwrap().reviewed.unwrap().unwrap_err(),
                "deferred"
            );
            let second = reviews.take_ready().unwrap();
            assert_eq!(second.task, 1);
            assert!(second.plan_request.unwrap().reviewed.is_none());
            assert!(reviews.take_ready().is_none());
        });
    }

    #[test]
    fn p1_replan_abort_releases_all_leases_before_joining() {
        std::thread::scope(|scope| {
            let (lease, released) = mpsc::channel();
            let (finished, result) = mpsc::channel();
            let mut first = submission(0);
            let mut second = submission(1);
            first.slot_release = Some(lease.clone());
            second.slot_release = Some(lease);
            let thread = spawn_review(scope, move || {
                finished
                    .send(released.recv_timeout(Duration::from_secs(5)))
                    .unwrap();
                Err("interrupted".into())
            })
            .unwrap();
            let mut reviews = Reviews {
                waiting: VecDeque::from([first, second]),
                running: Some(thread),
            };
            reviews.abort();
            assert_eq!(
                result.try_recv().unwrap(),
                Err(mpsc::RecvTimeoutError::Disconnected)
            );
            assert!(reviews.running.is_none());
            assert!(reviews.waiting.is_empty());
        });
    }

    #[test]
    fn p1_replan_reviewer_cannot_change_required_work_or_expand_paths() {
        let original = legacy_spawn("---\nname: extra\npaths: [a]\n---\nreason", 7).unwrap();
        let resolve = |replacement| {
            resolve_review(
                ReviewOutcome::Accepted(replacement, "valid".into()),
                &original,
                "overlap".into(),
            )
        };
        let mut replacement = original.clone();
        replacement.blocking = true;
        assert!(resolve(replacement).unwrap_err().contains("required-work"));
        let mut replacement = original.clone();
        replacement.paths.push("other".into());
        assert!(resolve(replacement).unwrap_err().contains("expand"));
        assert_eq!(resolve(original.clone()).unwrap().0, original);
    }
}
