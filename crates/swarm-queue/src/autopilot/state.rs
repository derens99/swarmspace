//! The OS lease and recovery marker are per checkout, even if SWARM_HOME changes.
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use crate::inspection::{field, inspect, obj, string};
use crate::json::JsonVal as J;
use crate::review::state::{ancestor, is_commit, marker};
pub(super) use crate::review::state::{directory, read};
use crate::util::now_unix;

// Write and sync before rename. An interrupted update leaves the prior stage.
pub(super) fn save(path: &Path, data: &J) -> io::Result<()> {
    let temp = path.with_extension(format!("{}.tmp", std::process::id()));
    let mut f = fs::File::create_new(&temp)?;
    writeln!(f, "{}", data.to_json_string())?;
    f.sync_all()?;
    fs::rename(&temp, path)?;
    #[cfg(unix)]
    fs::File::open(path.parent().unwrap())?.sync_all()?;
    Ok(())
}

pub(super) fn finish(dir: &Path, record: &J) -> io::Result<()> {
    save(&marker(dir, field(record, "revision"))?, record)?;
    fs::remove_file(dir.join("active.json"))
}

/// No next dispatch on the invocation that reconciles a prior attempt.
pub(super) fn reconcile(
    dir: &Path,
    repo: &Path,
    ack: Option<&str>,
    write: bool,
) -> io::Result<bool> {
    let active = dir.join("active.json");
    let Some(mut entry) = read(&active)? else {
        if ack.is_some() {
            return Err(io::Error::other("no autopilot attempt awaiting review"));
        }
        return Ok(false);
    };
    let id = field(&entry, "attempt").to_owned();
    if id.is_empty()
        || !id.bytes().all(|b| b.is_ascii_digit() || b == b'-')
        || field(&entry, "repository") != repo.to_string_lossy()
    {
        return Err(io::Error::other(
            "invalid active autopilot record, inspect .git/swarm-autopilot",
        ));
    }
    let run = PathBuf::from(field(&entry, "run"));
    let tip = field(&entry, "verified_tip").to_owned();
    let reached = is_commit(&tip) && ancestor(repo, &tip, "refs/heads/main");
    let checked = inspect(repo, std::slice::from_ref(&run));
    if let Ok(report) = &checked {
        println!("{}", report.text());
    }
    if reached
        && checked.as_ref().is_ok_and(|i| {
            i.runs.len() == 1
                && i.runs[0].verified_tip == tip
                && i.runs[0].destination.state == "merged"
                && !i.runs[0].destination.needs_review
                && i.runs[0].concerns.is_empty()
                && i.runs[0].pending.is_empty()
        })
    {
        let merged = &checked.as_ref().unwrap().runs[0].destination.merged_tip;
        if write {
            update(&mut entry, "state", "merged");
            update(&mut entry, "merged_tip", merged);
            save(&run.parent().unwrap().join("attempt.json"), &entry)?;
            finish(dir, &entry)?;
        }
        println!("Confirmed prior merge {merged}. Stopped without dispatch.");
        return Ok(true);
    }
    if ack == Some(id.as_str()) {
        fs::rename(&active, dir.join(format!("reviewed-{id}.json")))?;
        println!("Acknowledged attempt {id}. Preserved the work. No task started.");
        return Ok(true);
    }
    let reason = field(&entry, "reason");
    Err(io::Error::other(format!(
        "attempt {id} needs review ({}). {reason} Verified tip on main: {reached}. Inspect {} and Git before --acknowledge {id}. No retry.",
        field(&entry,"state"),run.display()
    )))
}

pub(super) fn update(entry: &mut J, key: &str, value: &str) {
    let J::Obj(data) = entry else { unreachable!() };
    data.insert(key.into(), string(value));
}

pub(super) fn quarantined_count(dir: &Path) -> usize {
    read(&dir.join("quarantine.json"))
        .ok()
        .flatten()
        .and_then(|d| d.get("items").and_then(J::as_arr).map(|a| a.len()))
        .unwrap_or(0)
}

pub(super) fn record_quarantine(
    dir: &Path,
    choice_id: &str,
    task_id: &str,
    revision: &str,
    reason: &str,
) -> io::Result<()> {
    let path = dir.join("quarantine.json");
    let mut items = match read(&path)? {
        Some(doc) => doc
            .get("items")
            .and_then(J::as_arr)
            .map(|a| a.to_vec())
            .unwrap_or_default(),
        None => Vec::new(),
    };
    if !items.iter().any(|item| field(item, "revision") == revision) {
        items.push(obj([
            ("id", string(choice_id)),
            ("task_id", string(task_id)),
            ("revision", string(revision)),
            ("reason", string(reason)),
            ("quarantined_at", J::Num(now_unix() as f64)),
        ]));
    }
    save(&path, &obj([("items", J::Arr(items))]))?;
    let active = dir.join("active.json");
    if active.exists() {
        let _ = fs::remove_file(active);
    }
    Ok(())
}
