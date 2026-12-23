//! Optional arbitration for unresolved plan events. The caller owns the
//! configured runner and isolated checkout; this module only supplies bounded
//! data and treats its response as an untrusted proposal.
use std::collections::BTreeSet;
use std::io;
use std::path::Path;
use std::time::Duration;

use crate::communication::CommunicationEvent;
use crate::json::{parse_json, JsonVal};

use super::{evaluate, Action, PlanSnapshot, Proposal, ProposalKind};

pub const MAX_REVIEWS_PER_RUN: u8 = 3;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReviewEvent {
    Ordinary,
    UnresolvedScope,
    RepeatedFailure,
    ContractDispute,
}

impl ReviewEvent {
    pub(crate) fn for_proposal(
        dispute: bool,
        failures: Option<&crate::repair_digest::LoopDetector>,
    ) -> Self {
        if dispute {
            Self::ContractDispute
        } else if failures.is_some_and(|history| history.has_repeated_failure()) {
            Self::RepeatedFailure
        } else {
            Self::UnresolvedScope
        }
    }
}

#[test]
fn p2_features_review_uses_matching_failures_and_prioritizes_disputes() {
    let mut history = crate::repair_digest::LoopDetector::new(3);
    history.record_failure("land", 1, "A");
    history.record_failure("land", 1, "B");
    assert_eq!(
        ReviewEvent::for_proposal(false, Some(&history)),
        ReviewEvent::UnresolvedScope
    );
    history.record_failure("land", 1, "A");
    assert_eq!(
        ReviewEvent::for_proposal(false, Some(&history)),
        ReviewEvent::RepeatedFailure
    );
    assert_eq!(
        ReviewEvent::for_proposal(true, Some(&history)),
        ReviewEvent::ContractDispute
    );
    history.reset();
    assert_eq!(
        ReviewEvent::for_proposal(false, Some(&history)),
        ReviewEvent::UnresolvedScope
    );
}

#[derive(Clone, Debug)]
pub struct ReviewInput<'a> {
    pub event: ReviewEvent,
    pub goal: &'a str,
    pub evidence: &'a [String],
    pub decisions: &'a [String],
    pub allowed_options: &'a [String],
    pub request_key: &'a str,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReviewOutcome {
    NotNeeded,
    Defer(String),
    Accepted(Proposal, String),
}

#[derive(Clone, Debug)]
pub struct ReviewLimits {
    pub remaining_time: Duration,
    pub remaining_cost_micros: u64,
    pub max_output_bytes: usize,
}

/// Strictly parse a suggestion object with exactly the proposal fields.
pub fn parse_suggestion(text: &str) -> Result<Proposal, String> {
    let value = parse_json(text).map_err(|_| "review response is malformed JSON".to_string())?;
    let object = value.as_obj().ok_or("review response must be an object")?;
    const FIELDS: &[&str] = &[
        "kind",
        "name",
        "reason",
        "paths",
        "depends_on",
        "blocking",
        "revision",
    ];
    if object.len() != FIELDS.len() || object.keys().any(|k| !FIELDS.contains(&k.as_str())) {
        return Err("review response has missing or unsupported fields".into());
    }
    let kind = match value.get("kind").and_then(JsonVal::as_str) {
        Some("prerequisite") => ProposalKind::Prerequisite,
        Some("follow_up") => ProposalKind::FollowUp,
        Some("existing_dependency") => ProposalKind::ExistingDependency,
        Some("absorb") => ProposalKind::Absorb,
        _ => return Err("review response has an invalid kind".into()),
    };
    let str_field = |key| {
        value
            .get(key)
            .and_then(JsonVal::as_str)
            .map(str::to_owned)
            .ok_or_else(|| format!("review response field {key} must be a string"))
    };
    let strings = |key| -> Result<Vec<String>, String> {
        value
            .get(key)
            .and_then(JsonVal::as_arr)
            .ok_or_else(|| format!("review response field {key} must be an array"))?
            .iter()
            .map(|v| {
                v.as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| format!("review response field {key} must contain strings"))
            })
            .collect()
    };
    let blocking = value
        .get("blocking")
        .and_then(JsonVal::as_bool)
        .ok_or("review response field blocking must be boolean")?;
    let revision = value
        .get("revision")
        .and_then(JsonVal::as_u64)
        .ok_or("review response field revision must be an integer")?;
    Ok(Proposal {
        kind,
        name: str_field("name")?,
        reason: str_field("reason")?,
        paths: strings("paths")?,
        depends_on: strings("depends_on")?,
        blocking,
        revision,
        overrides: BTreeSet::new(),
    })
}

/// Event-driven entry point. `invoke` is supplied only by explicitly configured
/// callers and must run the project runner in a private checkout without tools
/// that grant gate, merge, or worker authority.
pub fn arbitrate<F>(
    input: &ReviewInput<'_>,
    plan: &PlanSnapshot,
    events: &[CommunicationEvent],
    requester: &str,
    used: u8,
    limits: &ReviewLimits,
    invoke: F,
) -> ReviewOutcome
where
    F: FnOnce(&str, Duration, usize) -> io::Result<Vec<u8>>,
{
    let context = match input.event {
        ReviewEvent::Ordinary => return ReviewOutcome::NotNeeded,
        ReviewEvent::UnresolvedScope => "Resolve the scope ambiguity.",
        ReviewEvent::RepeatedFailure => "The requester has repeated landing failures. Look for a missing prerequisite before proposing more work.",
        ReviewEvent::ContractDispute => "The requester participates in a disputed interface revision. Preserve the last agreed interface and leave acceptance to consumers.",
    };
    if used >= MAX_REVIEWS_PER_RUN {
        return ReviewOutcome::Defer("three review attempts already used in this run".into());
    }
    if limits.remaining_time.is_zero() || limits.remaining_cost_micros == 0 {
        return ReviewOutcome::Defer("review time or cost budget is exhausted".into());
    }
    if input.goal.len() > 4_000
        || input.evidence.iter().map(String::len).sum::<usize>() > 8_000
        || input.decisions.iter().map(String::len).sum::<usize>() > 4_000
        || input.allowed_options.len() > 16
    {
        return ReviewOutcome::Defer("review context exceeds bounded input limits".into());
    }
    let prompt = format!("Goal:\n{}\nReview context:\n{context}\nEvidence:\n{}\nExisting decisions:\n{}\nAllowed options:\n{}\nReturn one strict JSON proposal.", input.goal, input.evidence.join("\n"), input.decisions.join("\n"), input.allowed_options.join("\n"));
    let output = match invoke(&prompt, limits.remaining_time, limits.max_output_bytes) {
        Ok(v) => v,
        Err(_) => return ReviewOutcome::Defer("reviewer unavailable or timed out".into()),
    };
    if output.len() > limits.max_output_bytes {
        return ReviewOutcome::Defer("review response exceeded output limit".into());
    }
    let text = match std::str::from_utf8(&output) {
        Ok(v) => v,
        Err(_) => return ReviewOutcome::Defer("review response was not UTF-8".into()),
    };
    let proposal = match parse_suggestion(text) {
        Ok(v) => v,
        Err(e) => return ReviewOutcome::Defer(e),
    };
    let decision = evaluate(&proposal, requester, plan, events);
    if !matches!(
        decision.action,
        Action::AddPrerequisite
            | Action::AddFollowUp
            | Action::AddDependency
            | Action::RequestOwnerAcknowledgement
            | Action::ReuseOwner(_)
    ) {
        return ReviewOutcome::Defer(format!(
            "review suggestion rejected by proposal evaluator: {}",
            decision.reason
        ));
    }
    ReviewOutcome::Accepted(proposal, decision.reason)
}

/// Durable, atomic review-attempt counter. Call before starting an invocation.
pub fn record_attempt(path: &Path, request_key: &str) -> io::Result<bool> {
    let invalid_key =
        |key: &str| key.is_empty() || key.len() > 200 || key.contains(char::is_control);
    if invalid_key(request_key) {
        return Err(io::Error::other("invalid plan review request key"));
    }
    let saved = match crate::worker_git::read_no_follow(path, 4096) {
        Ok(bytes) => String::from_utf8(bytes).map_err(|_| {
            io::Error::other(format!("{}: review history must be UTF-8", path.display()))
        })?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(error),
    };
    let mut keys: BTreeSet<_> = saved.lines().collect();
    if keys.iter().any(|key| invalid_key(key)) || keys.len() != saved.lines().count() {
        return Err(io::Error::other(format!(
            "{}: invalid review attempt history",
            path.display()
        )));
    }
    if keys.len() >= MAX_REVIEWS_PER_RUN as usize || !keys.insert(request_key) {
        return Ok(false);
    }
    let data = keys.into_iter().collect::<Vec<_>>().join("\n") + "\n";
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent)?;
    }
    swarm_workspace::write_atomic(path, data.as_bytes())?;
    Ok(true)
}
