//! Shared observations for the browser, snapshots and MCP hosts.
use std::{fs, io, path::Path, time::UNIX_EPOCH};

use crate::activity::{self, live};

use crate::autopilot;
use crate::inspection::{
    destination, field, load_semantic_metrics, mutation_proof_json, obj, string,
};
use crate::json::{parse_json, JsonVal as J};
use crate::mutation::load_proof_certificate;
use crate::run_record::{
    load_run_disposition, load_run_manifest, pending_tasks_for_resume, ResumeTasks, RunDisposition,
    RunManifest,
};

/// Project coordinator records for both live viewers and saved replay.
pub(crate) fn collaboration(
    dir: &Path,
    manifest: Option<&RunManifest>,
    tasks: Option<&ResumeTasks>,
    run: &RunDisposition,
    summary: &J,
    reported_cost: Option<f64>,
) -> J {
    manifest.zip(tasks).map_or(J::Null, |(manifest, tasks)| {
        crate::inspection::collaboration::Records {
            dir,
            manifest,
            tasks,
            run,
            summary,
            reported_cost,
        }
        .project()
    })
}

pub(crate) fn attempt(run: &Path) -> Option<J> {
    if run.file_name()? != "run" {
        return None;
    }
    let parent = run.parent()?;
    let a = parse_json(&fs::read_to_string(parent.join("attempt.json")).ok()?).ok()?;
    (Path::new(field(&a, "run")) == run && parent.file_name()? == field(&a, "attempt")).then_some(a)
}

fn check_counts(path: &Path) -> J {
    let mut passed = 0;
    let mut failed = 0;
    if let Ok(log) = fs::read_to_string(path) {
        for line in log.lines().filter(|line| line.starts_with("test result: ")) {
            let mut parts = line.split_whitespace();
            passed += parts
                .nth(3)
                .and_then(|n| n.parse::<u64>().ok())
                .unwrap_or(0);
            failed += parts
                .nth(1)
                .and_then(|n| n.parse::<u64>().ok())
                .unwrap_or(0);
        }
    }
    obj([
        ("passed", J::Num(passed as f64)),
        ("failed", J::Num(failed as f64)),
    ])
}

fn mtime(path: &Path) -> Option<u64> {
    fs::metadata(path)
        .ok()?
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|v| v.as_secs())
}

pub(crate) fn snapshot(dir: &Path, manifest: Option<&RunManifest>, run: &RunDisposition) -> J {
    let leased = live(dir, 0);
    let progress = crate::progress::snapshot(dir, leased);
    // The writer still holds the activity lease while rendering saved HTML.
    // Its terminal event closes the clock even before that lease is released.
    let running = leased && progress.get("live").and_then(J::as_bool) != Some(false);
    let pilot = attempt(dir);
    let a = pilot.as_ref().unwrap_or(&J::Null);
    let dest = manifest
        .filter(|_| run.publication.is_some() || dir.join("auto-merge.json").exists())
        .map(|m| destination(dir, m, run));
    let merged = dest.as_ref().is_some_and(|d| {
        matches!(d.state, "merged" | "already_present" | "reachable") && !d.needs_review
    });
    let stage = if running {
        if activity::finalizing(dir) || field(a, "state") == "verified" {
            "Final checks"
        } else if field(a, "state") == "checking baseline" {
            "Reproducing issue"
        } else if !dir.join("tip").exists() {
            "Testing starting code"
        } else if dir.join("agent-1/test.log").exists()
            && crate::control::read_worker_pid(&dir.join("agent-1")).is_none()
            && pilot.is_some()
        {
            "Testing change"
        } else {
            "Running"
        }
    } else if merged {
        "On local branch"
    } else if field(a, "state") == "review" || dest.as_ref().is_some_and(|d| d.needs_review) {
        "Review required"
    } else if field(a, "state") == "already satisfied" {
        "Already satisfied"
    } else if dir.join("summary.json").is_file() {
        "Finished"
    } else {
        "Inactive"
    };
    let started = a.get("started_at").and_then(J::as_u64);
    let time = if running {
        Some(crate::util::now_unix())
    } else {
        mtime(&dir.join("auto-merge.json")).or_else(|| mtime(&dir.parent()?.join("attempt.json")))
    };
    let elapsed = started
        .zip(time)
        .map_or(J::Null, |(from, to)| J::Num(to.saturating_sub(from) as f64));
    let profile = if !field(a, "worker").is_empty() {
        field(a, "worker").into()
    } else if let Some(m) = manifest {
        autopilot::runner_label(&m.runner)
    } else if let Some(argv) = a.get("runner").and_then(J::as_arr) {
        autopilot::runner_label(
            &argv
                .iter()
                .filter_map(J::as_str)
                .map(String::from)
                .collect::<Vec<_>>(),
        )
    } else {
        String::new()
    };
    let settings = manifest.map_or(J::Null, |m| {
        autopilot::settings(&m.repo).unwrap_or_else(|e| obj([("error", string(e))]))
    });
    let can_merge = !running
        && dest.as_ref().is_some_and(|d| {
            d.state == "branch_only"
                && !d.needs_review
                && run
                    .publication
                    .as_ref()
                    .is_some_and(|p| d.publication_ref_tip.as_deref() == Some(&p.tip))
        })
        && !dir.join("auto-merge.json").exists();
    // The same two reads `plan_resume` makes: a run that cannot be read cannot resume.
    let can_resume = !running
        && crate::lifecycle::check_resume_compatibility(dir).is_ok()
        && load_run_manifest(dir)
            .ok()
            .and_then(|m| pending_tasks_for_resume(dir, &m).ok())
            .is_some_and(|pending| !pending.is_empty());
    let mutation_proof = load_proof_certificate(dir);
    let semantic_metrics = load_semantic_metrics(dir, mutation_proof.as_ref());
    let status = manifest.and_then(|m| crate::inspection::public_run_status(&m.repo, dir));
    obj([
        ("running", J::Bool(running)),
        ("progress", progress),
        ("stage", string(stage)),
        ("worker", string(profile)),
        ("elapsed_s", elapsed),
        ("pilot", J::Bool(pilot.is_some())),
        (
            "task",
            string(a.get("choice").map_or("", |v| field(v, "title"))),
        ),
        ("destination", dest.as_ref().map_or(J::Null, |d| d.json())),
        ("status", status.unwrap_or(J::Null)),
        ("can_merge", J::Bool(can_merge)),
        ("can_resume", J::Bool(can_resume)),
        ("on_target", J::Bool(merged)),
        ("autopilot", settings),
        ("baseline", check_counts(&dir.join("base.log"))),
        (
            "candidate",
            if pilot.is_some() {
                check_counts(&dir.join("agent-1/test.log"))
            } else {
                J::Null
            },
        ),
        ("final", check_counts(&dir.join("final-check.log"))),
        (
            "mutation_proof",
            mutation_proof_json(mutation_proof.as_ref(), true),
        ),
        ("semantic_metrics", semantic_metrics.json()),
    ])
}

pub(crate) fn guard_merge(dir: &Path) -> io::Result<()> {
    if live(dir, 0) || dir.join("auto-merge.json").exists() {
        return Err(io::Error::other(
            "run is active or has a recorded merge. Refresh the run.",
        ));
    }
    if dir.join("results.tsv").exists() {
        let manifest = load_run_manifest(dir)?;
        let run = load_run_disposition(dir)?;
        let d = destination(dir, &manifest, &run);
        if d.state != "branch_only"
            || d.needs_review
            || run
                .publication
                .as_ref()
                .is_none_or(|p| d.publication_ref_tip.as_deref() != Some(&p.tip))
        {
            return Err(io::Error::other("no verified branch waiting to merge"));
        }
    }
    Ok(())
}
