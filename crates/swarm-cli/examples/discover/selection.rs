//! Triage can veto or order candidates. It cannot introduce a new issue,
//! broaden file scope or change the conditions for a fix.
use super::schema::*;
use std::collections::BTreeSet;
use std::io::{Error, Result};
use swarm_queue::json::{field, JsonVal as J};

pub(super) fn ranked<'a>(
    items: &'a J,
    audit: &J,
    rank: &J,
    base: &str,
) -> Result<Vec<(String, &'a J)>> {
    require(
        field(audit, "status") == "audit" && field(audit, "base") == base,
        "screen did not audit the pinned commit",
    )?;
    let confirmed = list(audit, "failed")?;
    let passed = list(audit, "passed")?;
    let screened: BTreeSet<_> = confirmed.iter().chain(&passed).copied().collect();
    let names = items
        .as_obj()
        .ok_or_else(|| Error::other("expected findings object"))?;
    require(
        screened.len() == confirmed.len() + passed.len()
            && screened == names.keys().map(String::as_str).collect(),
        "incomplete or duplicate screen outcomes",
    )?;
    Ok(approved(items, rank)?
        .into_iter()
        .filter(|(id, _)| confirmed.contains(&id.as_str()))
        .collect())
}

pub(super) fn approved<'a>(items: &'a J, rank: &J) -> Result<Vec<(String, &'a J)>> {
    let mut seen = BTreeSet::new();
    let mut accepted = vec![];
    for decision in array(rank)? {
        keys(decision, &["id", "accept", "reason"])?;
        let id = field(decision, "id");
        require(
            seen.insert(id) && !field(decision, "reason").trim().is_empty(),
            "duplicate ID or missing triage reason",
        )?;
        let f = items
            .get(id)
            .ok_or_else(|| Error::other(format!("unknown triage ID {id}")))?;
        let yes = decision
            .get("accept")
            .and_then(J::as_bool)
            .ok_or_else(|| Error::other("triage accept must be boolean"))?;
        if yes {
            accepted.push((id.to_owned(), f));
        }
    }
    require(
        items.as_obj().is_some_and(|m| m.len() == seen.len()),
        "incomplete triage",
    )?;
    Ok(accepted)
}
