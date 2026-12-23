use std::collections::BTreeSet;

use swarm_queue::dag::TaskDag;
use swarm_queue::replan::{
    evaluate, Action, PlanSnapshot, Proposal, ProposalKind, TaskSnapshot, TaskState,
};

fn plan(tasks: Vec<TaskSnapshot>) -> PlanSnapshot {
    PlanSnapshot {
        revision: 4,
        tasks,
        dag: TaskDag::default(),
        allowed_paths: ["src/payments/idempotency.rs".to_string()]
            .into_iter()
            .collect(),
        remaining_slots: 2,
        remaining_time_seconds: 60,
        remaining_cost_usd_micros: 1_000_000,
        max_time_seconds: 60,
        max_cost_usd_micros: 1_000_000,
        pinned_goal: false,
        pinned_paths: BTreeSet::new(),
    }
}

fn proposal(path: &str) -> Proposal {
    Proposal {
        kind: ProposalKind::Prerequisite,
        name: "payment-idempotency".into(),
        reason: "Prevent a retried charge from creating a second payment".into(),
        paths: vec![path.into()],
        depends_on: vec![],
        blocking: true,
        revision: 4,
        overrides: BTreeSet::new(),
    }
}

#[test]
fn duplicate_work_reuses_owner() {
    let existing = TaskSnapshot {
        name: "payment-idempotency".into(),
        stable_key: "canonical-payment-work".into(),
        owner: Some("payments-worker".into()),
        paths: ["src/payments/idempotency.rs".to_string()]
            .into_iter()
            .collect(),
        dependencies: BTreeSet::new(),
        state: TaskState::Running,
        assignment_acknowledged: false,
    };
    let decision = evaluate(
        &proposal("src/payments/idempotency.rs"),
        "caller",
        &plan(vec![existing]),
        &[],
    );
    assert_eq!(
        decision.action,
        Action::ReuseOwner("payments-worker".into())
    );
    assert_eq!(
        decision.stable_key.as_deref(),
        Some("canonical-payment-work")
    );
}

#[test]
fn invalid_proposal_cannot_expand_authority() {
    let mut p = proposal("src/payments/idempotency.rs");
    p.overrides.insert("runner".into());
    let decision = evaluate(&p, "caller", &plan(vec![]), &[]);
    assert_eq!(decision.action, Action::Reject);

    let decision = evaluate(
        &proposal("crates/swarm-queue/src/lib.rs"),
        "caller",
        &plan(vec![]),
        &[],
    );
    assert_eq!(decision.action, Action::Reject);
}
