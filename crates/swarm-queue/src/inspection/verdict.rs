//! Read saved run evidence for inspection, status and pull request reports.
use crate::json::{field, parse_json, JsonVal};
use crate::run_record::{
    load_final_acceptance, load_manifest_extra, load_resume_tasks, load_run_disposition,
    load_run_manifest, tasks_with_acceptance, RunDisposition,
};
use std::collections::HashMap;
use std::fs;
use std::path::Path;

/// One line of the report's verification section.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Evidence {
    pub claim: String,
    pub result: String,
    /// The run record the result was read from, or empty.
    pub source: String,
}

pub(crate) struct Verification {
    pub(crate) candidate: String,
    pub(crate) verdict: &'static str,
    /// Outcome checks that passed on the final commit.
    pub(crate) outcome_checks: usize,
    pub(crate) evidence: Vec<Evidence>,
    pub(crate) unresolved: Vec<String>,
}

pub(crate) fn read_summary(run_dir: &Path) -> JsonVal {
    fs::read_to_string(run_dir.join("summary.json"))
        .ok()
        .and_then(|raw| parse_json(&raw).ok())
        .unwrap_or(JsonVal::Null)
}

use crate::run_record::summary_matches;

pub(crate) fn read_events(run_dir: &Path) -> Events {
    parse_events(&String::from_utf8_lossy(
        &fs::read(run_dir.join("events.jsonl")).unwrap_or_default(),
    ))
}

/// Evaluate the saved run records. A clear destination or a successful
/// test gate alone says nothing about the requested behaviour.
pub fn goal_verdict(run_dir: &Path) -> &'static str {
    verdict_for(run_dir, crate::goal_session::handoff(run_dir).as_ref())
}

pub(crate) fn verdict_for(run_dir: &Path, handoff: Option<&JsonVal>) -> &'static str {
    verdict_and_checks_for(run_dir, handoff).0
}

/// The verdict and the number of outcome checks that passed on the final
/// commit. A handoff's checks stand in for the outcome checks of its run.
pub(crate) fn verdict_and_checks_for(
    run_dir: &Path,
    handoff: Option<&JsonVal>,
) -> (&'static str, usize) {
    let detail = verdict_detail(run_dir, handoff);
    (detail.verdict, detail.outcome_checks)
}

/// A run's goal verdict with what `swarm inspect` and `swarm next` say
/// about it.
pub(crate) struct VerdictDetail {
    pub(crate) verdict: &'static str,
    pub(crate) outcome_checks: usize,
    /// What stands between the run and `verified`: the report's unresolved
    /// list. Empty for a verified run and for a goal session, whose handoff
    /// carries its own next action.
    pub(crate) reasons: Vec<String>,
}

pub(crate) fn verdict_detail(run_dir: &Path, handoff: Option<&JsonVal>) -> VerdictDetail {
    let run = match load_run_disposition(run_dir) {
        Ok(run) => run,
        Err(_) if handoff.is_some() => RunDisposition::default(),
        Err(_) => {
            return VerdictDetail {
                verdict: "unverified",
                outcome_checks: 0,
                reasons: vec!["results.tsv could not be read".to_owned()],
            }
        }
    };
    verdict_from_summary(run_dir, handoff, &run, &read_summary(run_dir))
}

pub(crate) fn verdict_from_summary(
    run_dir: &Path,
    handoff: Option<&JsonVal>,
    run: &RunDisposition,
    summary: &JsonVal,
) -> VerdictDetail {
    if let Some(h) = handoff {
        return VerdictDetail {
            verdict: crate::goal_session::verdict(run_dir, h),
            outcome_checks: handoff_outcome_checks(h),
            reasons: Vec::new(),
        };
    }
    // Only failed test rows need the coordinator's rejection detail. Avoid
    // parsing the entire event stream on every status poll.
    let events = if run.rows.values().any(|row| row.outcome == "tests_failed") {
        read_events(run_dir)
    } else {
        Events::default()
    };
    let verification = verification(run_dir, run, summary, &events);
    let mut reasons = if verification.verdict == "verified" {
        Vec::new()
    } else {
        verification.unresolved
    };
    // With no final check, every task needs its own acceptance check.
    if verification.verdict == "unverified"
        && reasons.iter().any(|reason| {
            reason.ends_with("has no acceptance check")
                || reason.ends_with("was not checked on the final commit")
        })
        && verification
            .evidence
            .iter()
            .any(|item| item.claim == "Final check" && item.result == "not configured")
    {
        reasons.push("no final check was configured for the combined result".to_owned());
    }
    VerdictDetail {
        verdict: verification.verdict,
        outcome_checks: verification.outcome_checks,
        reasons,
    }
}

/// Handoff checks that passed and are not `preserve` checks.
fn handoff_outcome_checks(handoff: &JsonVal) -> usize {
    handoff
        .get("checks")
        .and_then(JsonVal::as_arr)
        .unwrap_or_default()
        .iter()
        .filter(|check| {
            field(check, "status") == "passed"
                && check.get("preserve").and_then(JsonVal::as_bool) != Some(true)
        })
        .count()
}

/// The lines that say how many outcome checks back a verified verdict.
/// Empty for any other verdict.
pub(crate) fn outcome_check_sentences(verdict: &str, passed: usize) -> Vec<String> {
    if verdict != "verified" {
        return Vec::new();
    }
    let mut sentences = vec![format!(
        "Verified by {passed} outcome check(s) on the final commit."
    )];
    if passed < 2 {
        sentences.push(
            "Fewer than two outcome checks back this verdict. It proves those checks, not the rest of the goal."
                .to_owned(),
        );
    }
    sentences
}

/// Include spawned slots in the completeness and coverage requirements.
/// Their task text cannot supply trusted acceptance commands.
fn completed_task_count(run_dir: &Path, run: &RunDisposition, summary: &JsonVal) -> Option<usize> {
    let publication = run.publication.as_ref()?;
    let manifest = load_run_manifest(run_dir).ok()?;
    if !matches!(publication.status.as_str(), "published" | "staged" | "noop")
        || publication.ref_name.is_empty()
        || manifest.test.trim().is_empty()
        || (publication.status == "published"
            && publication.ref_name.trim_start_matches("refs/heads/")
                != manifest.branch.trim_start_matches("refs/heads/"))
        || !summary_matches(summary, &manifest, run)
        || summary
            .get("fast_tip")
            .is_some_and(|s| s.as_str() != Some(&publication.tip))
        || ["interrupted", "budget_exceeded"]
            .iter()
            .any(|key| summary.get(key).is_some_and(|s| s.as_bool() != Some(false)))
        || summary
            .get("rejected")
            .is_some_and(|s| s.as_f64() != Some(0.0))
    {
        return None;
    }
    let tasks = load_resume_tasks(run_dir, &manifest).ok()?;
    (!tasks.is_empty() && !tasks.has_pending()).then_some(tasks.completed.len())
}

/// Keep the verdict and the PR's claims on the same candidate. When the
/// target moved, auto-merge ran a fresh gate on the combined commit.
pub(crate) fn verification(
    run_dir: &Path,
    run: &RunDisposition,
    summary: &JsonVal,
    events: &Events,
) -> Verification {
    let mut evidence = Vec::new();
    let mut unresolved = Vec::new();
    let mut claim = |claim: String, result: &str, source: &str| {
        evidence.push(Evidence {
            claim,
            result: result.to_owned(),
            source: source.to_owned(),
        });
    };
    let branch_check = load_manifest_extra(run_dir, "branch_final_check").unwrap_or_default();
    let merge_result = load_manifest_extra(run_dir, "auto_merge_result").unwrap_or_default();
    let merged = merge_result == "merged";
    let published = run.publication.as_ref().map_or("", |p| p.tip.as_str());
    let merge_record = run_dir.join("auto-merge.json");
    let merge = if merged {
        fs::read_to_string(&merge_record)
            .ok()
            .and_then(|raw| parse_json(&raw).ok())
            .unwrap_or(JsonVal::Null)
    } else {
        JsonVal::Null
    };
    let candidate = if merged {
        field(&merge, "merged_tip").to_owned()
    } else {
        published.to_owned()
    };
    let valid_commit =
        |sha: &str| matches!(sha.len(), 40 | 64) && sha.bytes().all(|b| b.is_ascii_hexdigit());
    let moved = candidate != published;
    let gate_passed = valid_commit(published)
        && run.verified_tip == published
        && (!moved
            || (valid_commit(&candidate)
                && merge.get("fast_forwarded").and_then(JsonVal::as_bool) == Some(false)
                && run_dir.join("merge-test.log").is_file()));

    // The command itself can name private paths, so the report does not print it.
    let gate = "Test gate".to_owned();
    // The dashboard's Merge reruns the test command on the commit it is about
    // to merge. A failure there is newer than the gate's own pass.
    let merge_test_failed = merge_result == "merge_test_failed";
    if merge_test_failed {
        claim(
            gate,
            "**failed** on the commit about to be merged",
            "merge-test.log",
        );
        unresolved.push("the tests failed on the commit about to be merged".to_owned());
    } else if gate_passed {
        claim(
            gate,
            "passed",
            if moved {
                "merge-test.log"
            } else {
                "results.tsv"
            },
        );
    } else {
        claim(gate, "not recorded for this commit", "results.tsv");
        unresolved.push("the test gate is not recorded as passing on the final commit".to_owned());
    }

    if let Some(handoff) = crate::goal_session::handoff(run_dir) {
        let verdict = crate::goal_session::verdict(run_dir, &handoff);
        if run_dir.file_name().and_then(|n| n.to_str()) == Some("repair") && !run.rows.is_empty() {
            let total = run.rows.len();
            let landed_repair = run
                .rows
                .values()
                .filter(|r| {
                    matches!(
                        r.outcome.as_str(),
                        "accepted" | "no_changes" | "already_applied"
                    )
                })
                .count();
            claim(
                "Mapped repair workers".to_owned(),
                &format!("{landed_repair}/{total} landed"),
                "results.tsv",
            );
        }
        if field(&handoff, "candidate") == candidate {
            for check in handoff
                .get("checks")
                .and_then(JsonVal::as_arr)
                .unwrap_or_default()
            {
                let label = if check.get("preserve").and_then(JsonVal::as_bool) == Some(true) {
                    "Preserve"
                } else {
                    "Required"
                };
                claim(
                    format!("{label} · {}", inline(field(check, "name"))),
                    field(check, "status"),
                    "goal-checks.json",
                );
            }
        }
        if verdict != "verified" {
            unresolved.push(format!(
                "Goal {verdict}. Next action {} {}",
                field(&handoff, "next_action"),
                field(&handoff, "reason")
            ));
        }
        return Verification {
            candidate,
            verdict,
            outcome_checks: handoff_outcome_checks(&handoff),
            evidence,
            unresolved,
        };
    }
    let record = load_final_acceptance(run_dir).filter(|r| r.commit == candidate);
    let acceptance_failed = merge_result == "acceptance_failed"
        || record
            .as_ref()
            .is_some_and(|r| r.results.values().any(|found| found.result == "failed"))
        || run.rows.values().any(|row| {
            row.outcome == "tests_failed"
                && events
                    .rejections
                    .get(&row.agent)
                    .is_some_and(|detail| detail.starts_with("Acceptance check failed (see "))
        });
    let tasks = tasks_with_acceptance(run_dir).unwrap_or_default();
    let mut covered = 0;
    for (index, (task, has_check)) in tasks.into_iter().enumerate() {
        let agent = format!("agent-{}", index + 1);
        let name = Path::new(&task)
            .file_name()
            .map_or_else(|| task.clone(), |name| name.to_string_lossy().into_owned());
        let label = format!("{agent} ({}) acceptance check", inline(&name));
        // A rescue or a resumed run records the task under another row.
        if !run.task_completed(&agent) {
            claim(label, "task did not land", "results.tsv");
            unresolved.push(format!("{agent} ({name}) did not land"));
            continue;
        }
        if !has_check {
            claim(label, "none configured for this task", "");
            unresolved.push(format!("{agent} ({name}) has no acceptance check"));
            continue;
        }
        let landed_here = [&agent, &format!("{agent}-rescue")].into_iter().any(|id| {
            run.rows
                .get(id)
                .is_some_and(|row| row.outcome == "accepted" && row.commit == candidate)
        });
        match record.as_ref().and_then(|r| r.results.get(&(index + 1))) {
            Some(found) if found.result == "passed" => {
                covered += 1;
                claim(label, "passed on the final commit", &found.log);
            }
            Some(found) if found.result == "failed" => {
                claim(label, "**failed** on the final commit", &found.log);
                unresolved.push(format!(
                    "{agent} ({name}) fails its acceptance check on the final commit"
                ));
            }
            Some(_) => {
                claim(label, "not run", "");
                unresolved.push(format!(
                    "{agent} ({name}) was not checked on the final commit"
                ));
            }
            // The last task to land was checked on the final commit by its own gate.
            None if landed_here => {
                covered += 1;
                claim(label, "passed on the final commit", "results.tsv");
            }
            None => {
                claim(
                    label,
                    "passed when the task landed; not run on the final commit",
                    "results.tsv",
                );
                unresolved.push(format!(
                    "{agent} ({name}) was not checked on the final commit"
                ));
            }
        }
    }

    // A branch pass may only mean a subset of acceptance checks ran.
    // The dedicated log is written on success only for an explicit final check.
    let merge_passed = merged && run_dir.join("final-check.log").is_file();
    let branch_candidate = load_manifest_extra(run_dir, "branch_final_candidate");
    let check_applies = !moved
        && branch_candidate
            .as_ref()
            .is_none_or(|sha| sha == &candidate);
    let check_error = load_manifest_extra(run_dir, "branch_check_error").as_deref() == Some("true");
    let branch_passed = check_applies
        && !check_error
        && branch_check == "passed"
        && run_dir.join("branch-final-check.log").is_file();
    let final_check = "Final check".to_owned();
    if merge_result == "final_check_failed" {
        claim(final_check, "**failed**", "final-check.log");
        unresolved.push("the final check failed".to_owned());
    } else if merge_passed {
        claim(final_check, "passed", "final-check.log");
    } else if acceptance_failed {
        claim(final_check, "not run: an acceptance check failed", "");
    } else if check_error || (branch_candidate.is_some() && !check_applies) {
        claim(
            final_check,
            "no reliable result on this commit",
            "branch-final-check.log",
        );
        unresolved.push("the final check could not establish the requested outcome".into());
    } else if branch_check == "failed" {
        claim(final_check, "**failed**", "branch-final-check.log");
        unresolved.push("the final check failed".to_owned());
    } else if branch_passed {
        claim(final_check, "passed", "branch-final-check.log");
    } else if matches!(branch_check.as_str(), "deferred" | "checking") {
        claim(final_check, "not finished", "");
        unresolved.push("the final check has not finished".to_owned());
    } else {
        claim(final_check, "not configured", "");
    }
    let verdict = if acceptance_failed
        || (branch_check == "failed" && check_applies && !check_error)
        || merge_result == "final_check_failed"
        || merge_test_failed
    {
        "failed"
    } else if gate_passed
        && (merged || !merge_record.exists())
        && matches!(branch_check.as_str(), "" | "passed")
        && matches!(merge_result.as_str(), "" | "merged" | "already_present")
        && completed_task_count(run_dir, run, summary)
            .is_some_and(|count| merge_passed || branch_passed || covered == count)
    {
        "verified"
    } else {
        "unverified"
    };
    if verdict != "verified" && unresolved.is_empty() {
        unresolved
            .push("the records do not confirm a complete run with passing goal checks".to_owned());
    }
    Verification {
        candidate,
        verdict,
        outcome_checks: covered + usize::from(merge_passed || branch_passed),
        evidence,
        unresolved,
    }
}

pub(crate) struct GuardVerdict {
    pub(crate) agent: String,
    pub(crate) guard: String,
    pub(crate) passed: bool,
    pub(crate) detail: String,
}

#[derive(Default)]
pub(crate) struct Events {
    pub(crate) guards: Vec<GuardVerdict>,
    pub(crate) summaries: HashMap<String, String>,
    pub(crate) landed_files: HashMap<String, Vec<String>>,
    pub(crate) rejections: HashMap<String, String>,
}

/// Lines that are not valid JSON (such as a partial final write) are skipped.
fn parse_events(raw: &str) -> Events {
    let mut events = Events::default();
    for event in raw.lines().filter_map(|line| parse_json(line).ok()) {
        let agent = field(&event, "agent").to_owned();
        match field(&event, "event") {
            "run_start" => {
                let tasks = event.get("tasks").and_then(JsonVal::as_arr);
                for task in tasks.unwrap_or_default() {
                    events.summaries.insert(
                        field(task, "agent").to_owned(),
                        field(task, "summary").to_owned(),
                    );
                }
            }
            "guard_verdict" => events.guards.push(GuardVerdict {
                agent,
                guard: field(&event, "guard").to_owned(),
                passed: event.get("passed").and_then(JsonVal::as_bool) == Some(true),
                detail: field(&event, "detail").to_owned(),
            }),
            "block_landed" => {
                let files = event.get("files").and_then(JsonVal::as_arr);
                let files = files
                    .unwrap_or_default()
                    .iter()
                    .filter_map(JsonVal::as_str)
                    .map(str::to_owned)
                    .collect();
                events.landed_files.insert(agent.clone(), files);
                let summary = field(&event, "summary").to_owned();
                if !summary.is_empty() {
                    events.summaries.insert(agent, summary);
                }
            }
            "block_rejected" => {
                events
                    .rejections
                    .insert(agent, field(&event, "detail").to_owned());
            }
            _ => {}
        }
    }
    events
}

/// Make free text safe for one Markdown line or table cell: no cell breaks, no
/// raw HTML, and no accidental `@` mentions that would notify people.
pub(crate) fn inline(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('|', "\\|")
        .replace('@', "@\u{200b}")
}

pub(crate) fn shell_quote(text: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "/._-".contains(c);
    if !text.is_empty() && text.chars().all(plain) {
        text.to_owned()
    } else {
        format!("'{}'", text.replace('\'', "'\\''"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn p2_verdicts_count_only_passed_outcomes() {
        let handoff = parse_json(
            r#"{"checks":[
            {"status":"passed"},
            {"status":"passed","preserve":true},
            {"status":"failed","preserve":false}
        ]}"#,
        )
        .unwrap();
        let count = handoff_outcome_checks(&handoff);
        assert_eq!(count, 1);
        assert!(outcome_check_sentences("failed", count).is_empty());
        assert_eq!(outcome_check_sentences("verified", count).len(), 2);
        assert_eq!(outcome_check_sentences("verified", 2).len(), 1);
    }

    #[test]
    fn p2_verdicts_quote_run_paths_as_one_shell_argument() {
        assert_eq!(shell_quote("run/a-1"), "run/a-1");
        assert_eq!(shell_quote(""), "''");
        assert_eq!(shell_quote("a'b $HOME"), r#"'a'\''b $HOME'"#);
    }
}
