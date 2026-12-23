use std::collections::BTreeSet;

use crate::{communication::CommunicationEvent, dag::TaskDag};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProposalKind {
    Prerequisite,
    FollowUp,
    ExistingDependency,
    Absorb,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Proposal {
    pub kind: ProposalKind,
    pub name: String,
    pub reason: String,
    pub paths: Vec<String>,
    pub depends_on: Vec<String>,
    pub blocking: bool,
    pub revision: u64,
    /// Payload fields are untrusted data. Presence of any privileged field rejects it.
    pub overrides: BTreeSet<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskSnapshot {
    pub name: String,
    pub stable_key: String,
    pub owner: Option<String>,
    pub paths: BTreeSet<String>,
    pub dependencies: BTreeSet<String>,
    pub state: TaskState,
    pub assignment_acknowledged: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskState {
    Pending,
    Running,
    Succeeded,
    Failed,
    Cancelled,
}

#[derive(Clone, Debug)]
pub struct PlanSnapshot {
    pub revision: u64,
    pub tasks: Vec<TaskSnapshot>,
    pub dag: TaskDag,
    pub allowed_paths: BTreeSet<String>,
    pub remaining_slots: usize,
    pub remaining_time_seconds: u64,
    pub remaining_cost_usd_micros: u64,
    pub max_time_seconds: u64,
    pub max_cost_usd_micros: u64,
    pub pinned_goal: bool,
    pub pinned_paths: BTreeSet<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    AddPrerequisite,
    AddFollowUp,
    AddDependency,
    RequestOwnerAcknowledgement,
    ReuseOwner(String),
    Defer,
    Reject,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Decision {
    pub action: Action,
    pub reason: String,
    pub stable_key: Option<String>,
}

/// Evaluates one proposal against coordinator-owned state. Events establish the
/// revision context; their text and sender labels never grant authority.
pub fn evaluate(
    proposal: &Proposal,
    requester: &str,
    plan: &PlanSnapshot,
    events: &[CommunicationEvent],
) -> Decision {
    let decide = |action, reason: &str, key| Decision {
        action,
        reason: reason.into(),
        stable_key: key,
    };
    if proposal.revision != plan.revision {
        return decide(
            Action::Defer,
            "proposal was based on a stale plan revision",
            None,
        );
    }
    if proposal.name.trim().is_empty() || requester.trim().is_empty() {
        return decide(Action::Reject, "task name or requester is empty", None);
    }
    if !events
        .iter()
        .all(|e| e.version == crate::communication::journal::SCHEMA_VERSION)
    {
        return decide(
            Action::Reject,
            "communication event schema version is unsupported",
            None,
        );
    }
    if !proposal.overrides.is_empty() {
        return decide(Action::Reject, "worker input cannot override runner, model, budget, executable checks, publication, or writable scope", None);
    }
    if (proposal.paths.is_empty() && proposal.kind != ProposalKind::ExistingDependency)
        || proposal.paths.iter().any(|p| {
            !plan.allowed_paths.contains(p) || (plan.pinned_goal && !plan.pinned_paths.contains(p))
        })
    {
        return decide(
            Action::Reject,
            "proposed paths exceed authorized or pinned goal scope",
            None,
        );
    }
    if proposal.reason.trim().is_empty() {
        return decide(
            Action::Defer,
            "proposal needs a concrete reason to establish scope",
            None,
        );
    }
    let paths: BTreeSet<_> = proposal.paths.iter().cloned().collect();
    if paths.len() != proposal.paths.len() {
        return decide(
            Action::Defer,
            "proposal repeats paths and its scope is ambiguous",
            None,
        );
    }
    // Stable equivalence key is independent of proposal order.
    let key = format!(
        "{}:{}",
        proposal.name.to_lowercase(),
        paths.iter().cloned().collect::<Vec<_>>().join("\n")
    );
    if let Some(existing) = plan.tasks.iter().find(|t| {
        proposal.kind != ProposalKind::ExistingDependency
            && (t.name == proposal.name || t.stable_key == key || !t.paths.is_disjoint(&paths))
    }) {
        if existing.state == TaskState::Succeeded
            || existing.state == TaskState::Failed
            || existing.state == TaskState::Cancelled
        {
            return decide(
                Action::Defer,
                "equivalent task is terminal; review its outcome",
                Some(existing.stable_key.clone()),
            );
        }
        return decide(
            Action::ReuseOwner(
                existing
                    .owner
                    .clone()
                    .unwrap_or_else(|| existing.name.clone()),
            ),
            "equivalent outstanding work already has an owner",
            Some(existing.stable_key.clone()),
        );
    }
    for dep in &proposal.depends_on {
        if !plan.tasks.iter().any(|t| &t.name == dep) {
            return decide(
                Action::Reject,
                &format!("unknown dependency task name: {dep}"),
                None,
            );
        }
    }
    let reaches = |start: &str, target: &str| {
        let mut todo = vec![start.to_owned()];
        let mut seen = BTreeSet::new();
        while let Some(name) = todo.pop() {
            if name == target {
                return true;
            }
            if seen.insert(name.clone()) {
                if let Some(task) = plan.tasks.iter().find(|t| t.name == name) {
                    todo.extend(task.dependencies.iter().cloned());
                }
            }
        }
        false
    };
    if proposal
        .depends_on
        .iter()
        .any(|n| n == &proposal.name || reaches(n, &proposal.name))
    {
        return decide(Action::Defer, "dependency would create a cycle", None);
    }
    if plan.remaining_time_seconds == 0
        || plan.remaining_cost_usd_micros == 0
        || plan.remaining_time_seconds > plan.max_time_seconds
        || plan.remaining_cost_usd_micros > plan.max_cost_usd_micros
    {
        return decide(
            Action::Reject,
            "existing run time or cost cap is exhausted or invalid",
            None,
        );
    }
    match proposal.kind {
        ProposalKind::ExistingDependency => {
            decide(Action::AddDependency, "existing dependency is valid", None)
        }
        ProposalKind::Absorb => decide(
            Action::RequestOwnerAcknowledgement,
            "incumbent owner must acknowledge the assignment change",
            None,
        ),
        ProposalKind::Prerequisite | ProposalKind::FollowUp if plan.remaining_slots == 0 => {
            decide(Action::Reject, "no task slots remain for new work", None)
        }
        ProposalKind::Prerequisite => {
            decide(Action::AddPrerequisite, "valid new prerequisite", None)
        }
        ProposalKind::FollowUp => decide(Action::AddFollowUp, "valid separable follow-up", None),
    }
}
