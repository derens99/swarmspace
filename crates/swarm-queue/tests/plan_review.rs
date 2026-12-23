use std::collections::BTreeSet;
use std::time::Duration;

use swarm_queue::dag::TaskDag;
use swarm_queue::replan::{
    arbitrate, parse_suggestion, Action, PlanSnapshot, ReviewEvent, ReviewInput, ReviewLimits,
    ReviewOutcome,
};

fn plan() -> PlanSnapshot {
    PlanSnapshot {
        revision: 2,
        tasks: vec![],
        dag: TaskDag::default(),
        allowed_paths: ["src/a.rs".into()].into_iter().collect(),
        remaining_slots: 1,
        remaining_time_seconds: 30,
        remaining_cost_usd_micros: 500_000,
        max_time_seconds: 30,
        max_cost_usd_micros: 500_000,
        pinned_goal: false,
        pinned_paths: BTreeSet::new(),
    }
}
fn input(event: ReviewEvent) -> ReviewInput<'static> {
    ReviewInput {
        event,
        goal: "Ship feature",
        evidence: &[],
        decisions: &[],
        allowed_options: &[],
        request_key: "event-1",
    }
}
fn limits() -> ReviewLimits {
    ReviewLimits {
        remaining_time: Duration::from_secs(5),
        remaining_cost_micros: 100,
        max_output_bytes: 2048,
    }
}
const VALID: &str = r#"{"kind":"prerequisite","name":"a","reason":"Required API","paths":["src/a.rs"],"depends_on":[],"blocking":true,"revision":2}"#;

#[test]
fn review_runs_only_for_ambiguity() {
    let mut calls = 0;
    let no = arbitrate(
        &input(ReviewEvent::Ordinary),
        &plan(),
        &[],
        "worker",
        0,
        &limits(),
        |_, _, _| {
            calls += 1;
            Ok(VALID.as_bytes().to_vec())
        },
    );
    assert_eq!(no, ReviewOutcome::NotNeeded);
    assert_eq!(calls, 0);
    let yes = arbitrate(
        &input(ReviewEvent::UnresolvedScope),
        &plan(),
        &[],
        "worker",
        0,
        &limits(),
        |prompt, _, _| {
            calls += 1;
            assert!(prompt.contains("Ship feature"));
            Ok(VALID.as_bytes().to_vec())
        },
    );
    assert!(
        matches!(yes, ReviewOutcome::Accepted(_, reason) if reason == "valid new prerequisite")
    );
    assert_eq!(calls, 1);
}

#[test]
fn invalid_review_cannot_authorize_work() {
    let mut calls = 0;
    let out = arbitrate(
        &input(ReviewEvent::ContractDispute),
        &plan(),
        &[],
        "worker",
        0,
        &limits(),
        |_, _, _| {
            calls += 1;
            Ok(br#"{"kind":"prerequisite","name":"escape","reason":"do it","paths":["../../secret"],"depends_on":[],"blocking":true,"revision":2}"#.to_vec())
        },
    );
    assert!(matches!(out, ReviewOutcome::Defer(reason) if reason.contains("proposal evaluator")));
    assert_eq!(calls, 1);
    let extra = VALID.trim_end_matches('}').to_owned() + r#", "runner":"sh"}"#;
    assert!(parse_suggestion(&extra).is_err());
    assert_ne!(Action::AddPrerequisite, Action::Reject);
}
