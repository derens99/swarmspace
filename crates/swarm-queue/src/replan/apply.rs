use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::{Action, Decision, Proposal, ProposalKind};
use crate::dag::DagScheduler;
use swarm_workspace::write_atomic;

const MAX_PLAN_PATCH: u64 = 64 * 1024 * 1024;

/// A trusted coordinator supplies proposals it has already evaluated against
/// the run's authorized scope. IDs are unique within a run lineage.
pub struct AcceptedProposal {
    pub operation_id: String,
    pub proposal: Proposal,
    pub decision: Decision,
}

pub struct PlanRequester<'a> {
    pub task: usize,
    pub name: &'a str,
    pub revision: u64,
    pub restarted: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ApplyOutcome {
    Committed { revision: u64 },
    AlreadyCommitted { revision: u64 },
    Refused(String),
}

/// Runs on the queue thread at the worker's submission boundary. The runner
/// has exited and its work is packaged. A blocking request replaces that
/// submission with a parked task or an explicit refusal.
pub trait PlanCoordinator: Send + Sync {
    fn proposal(&self, requester: PlanRequester<'_>) -> Option<AcceptedProposal>;
    fn resolved(&self, operation_id: &str, outcome: ApplyOutcome);
}

impl std::fmt::Debug for dyn PlanCoordinator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PlanCoordinator")
    }
}

#[derive(Clone, Debug)]
pub(crate) struct NewTask {
    pub slot: usize,
    pub name: String,
    pub deps: Vec<usize>,
    pub paths: Vec<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct ParkedTask {
    pub task: usize,
    pub after: usize,
    pub elapsed: Duration,
    pub parked_at_ms: Option<u64>,
}

#[derive(Clone, Debug)]
pub(crate) struct PlanChange {
    pub revision: u64,
    id: String,
    fingerprint: String,
    pub reason: String,
    pub added: Option<NewTask>,
    pub parked: Option<ParkedTask>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct PlanHistory {
    pub revision: u64,
    pub changes: Vec<PlanChange>,
}

impl PlanHistory {
    pub fn committed(
        &self,
        task: usize,
        request: &AcceptedProposal,
    ) -> Result<Option<u64>, String> {
        self.changes
            .iter()
            .find(|change| change.id == request.operation_id)
            .map(|change| {
                if change.fingerprint == fingerprint(task, request) {
                    Ok(change.revision)
                } else {
                    Err("operation ID was already committed for a different request".into())
                }
            })
            .transpose()
    }

    pub fn prepare(
        &self,
        request: &AcceptedProposal,
        task: usize,
        names: &[String],
        restarted: bool,
        elapsed: Duration,
        scheduler: &DagScheduler,
    ) -> Result<(PlanChange, DagScheduler), String> {
        let proposal = &request.proposal;
        if proposal.revision != self.revision {
            return Err(format!(
                "stale proposal revision {}, current revision is {}",
                proposal.revision, self.revision
            ));
        }
        if !valid_id(&request.operation_id) {
            return Err("invalid plan operation ID".into());
        }
        if !proposal.overrides.is_empty() {
            return Err("proposal attempts to override the run's execution limits".into());
        }
        if !scheduler.is_running(task) {
            return Err("requesting task is no longer running".into());
        }
        let mut projected = scheduler.clone();
        let (added, after) = match (&proposal.kind, &request.decision.action, proposal.blocking) {
            (ProposalKind::ExistingDependency, Action::AddDependency, true) => {
                let after = resolve_dependency(&proposal.name, names)?;
                if projected.is_landed(after) {
                    return Err(format!("dependency '{}' has already landed", proposal.name));
                }
                (None, Some(after))
            }
            (ProposalKind::Prerequisite, Action::AddPrerequisite, true)
            | (ProposalKind::FollowUp, Action::AddFollowUp, false) => {
                if proposal.name.trim().is_empty()
                    || proposal.name.chars().any(char::is_control)
                    || matches!(proposal.name.as_str(), "self" | "parent")
                    || names.contains(&proposal.name)
                    || proposal.reason.trim().is_empty()
                    || proposal.paths.is_empty()
                    || proposal
                        .paths
                        .iter()
                        .any(|path| path.chars().any(char::is_control))
                {
                    return Err(format!(
                        "invalid or duplicate proposed task '{}'",
                        proposal.name
                    ));
                }
                let slot = (0..names.len())
                    .find(|&i| projected.is_dormant(i))
                    .ok_or_else(|| "the run's follow-up task slots are exhausted".to_owned())?;
                let deps: BTreeSet<_> = proposal
                    .depends_on
                    .iter()
                    .map(|name| match name.as_str() {
                        "self" => Ok(task),
                        "parent" if !names.contains(name) => Ok(task),
                        name => resolve_dependency(name, names),
                    })
                    .collect::<Result<_, _>>()?;
                let deps: Vec<_> = deps.into_iter().collect();
                projected.activate(slot, &deps)?;
                (
                    Some(NewTask {
                        slot,
                        name: proposal.name.clone(),
                        deps,
                        paths: proposal.paths.clone(),
                    }),
                    proposal.blocking.then_some(slot),
                )
            }
            _ => return Err("decision does not authorize this plan change".into()),
        };
        let parked = if let Some(after) = after {
            if restarted {
                return Err("requesting task has already used its one restart".into());
            }
            projected.requeue(task, Some(after))?;
            Some(ParkedTask {
                task,
                after,
                elapsed,
                parked_at_ms: Some(now_ms()),
            })
        } else {
            None
        };
        let revision = self
            .revision
            .checked_add(1)
            .ok_or("plan revision exhausted")?;
        Ok((
            PlanChange {
                revision,
                id: request.operation_id.clone(),
                fingerprint: fingerprint(task, request),
                reason: request.decision.reason.replace(char::is_control, " "),
                added,
                parked,
            },
            projected,
        ))
    }

    pub fn load(directory: &Path, manifest: &str) -> io::Result<Self> {
        let mut history = Self::default();
        let mut ids = BTreeSet::new();
        let invalid = || {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "{} has an invalid committed plan revision or operation",
                    directory.display()
                ),
            )
        };
        for line in manifest
            .split_inclusive('\n')
            .filter_map(|l| l.strip_suffix('\n'))
        {
            if let Some(value) = line.strip_prefix("extra\tplan_revision\t") {
                let revision = value.parse().map_err(|_| invalid())?;
                if revision <= history.revision {
                    return Err(invalid());
                }
                history.revision = revision;
            }
            if let Some(value) = line.strip_prefix("extra\tplan_change\t") {
                let (revision, id) = value.split_once('\t').ok_or_else(invalid)?;
                let revision = revision.parse::<u64>().map_err(|_| invalid())?;
                if revision == 0
                    || revision != history.revision
                    || !valid_id(id)
                    || !ids.insert(id)
                    || history
                        .changes
                        .last()
                        .is_some_and(|last| last.revision >= revision)
                {
                    return Err(invalid());
                }
                let path = operation_path(directory, revision);
                let record = fs::read_to_string(&path).map_err(|e| {
                    io::Error::new(e.kind(), format!("reading {}: {e}", path.display()))
                })?;
                let change = PlanChange::decode(revision, id, &record).ok_or_else(invalid)?;
                if change.parked.is_some() {
                    crate::worker_git::open_regular_no_follow(&change.patch_path(directory))
                        .map_err(|e| {
                            io::Error::new(e.kind(), format!("reading plan patch for {id}: {e}"))
                        })?;
                }
                history.changes.push(change);
            }
        }
        Ok(history)
    }

    pub fn carry(&self, from: &Path, to: &Path) -> io::Result<()> {
        let mut records = String::new();
        for change in &self.changes {
            if change.parked.is_some() {
                let patch = change.read_patch(from)?;
                store_patch(to, change, &patch)?;
                if let Some(restarted) = change.restart_time(from)? {
                    change.save_restart(to, restarted)?;
                }
            }
            change.stage(to)?;
            records.push_str(&change.manifest_records());
        }
        if self.revision > self.changes.last().map_or(0, |change| change.revision) {
            records.push_str(&revision_record(self.revision));
        }
        if !records.is_empty() {
            extend_manifest(to, &records)?;
        }
        Ok(())
    }
}

fn resolve_dependency(name: &str, names: &[String]) -> Result<usize, String> {
    let mut matches = names
        .iter()
        .enumerate()
        .filter(|(_, known)| !known.is_empty() && *known == name);
    if let Some((task, _)) = matches.next() {
        if matches.next().is_some() {
            return Err(format!("ambiguous dependency '{name}'"));
        }
        return Ok(task);
    }
    name.strip_prefix("agent-")
        .and_then(|id| id.parse::<usize>().ok())
        .and_then(|id| id.checked_sub(1))
        .filter(|&task| names.get(task).is_some_and(|known| !known.is_empty()))
        .ok_or_else(|| format!("unknown dependency '{name}'"))
}

impl PlanChange {
    pub fn restart_time(&self, directory: &Path) -> io::Result<Option<u64>> {
        let path = operation_path(directory, self.revision).with_extension("restart");
        match crate::worker_git::read_no_follow(&path, 32) {
            Ok(bytes) => std::str::from_utf8(&bytes)
                .ok()
                .and_then(|text| text.trim_end().parse().ok())
                .map(Some)
                .ok_or_else(|| {
                    io::Error::other(format!("{}: invalid restart time", path.display()))
                }),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err),
        }
    }

    pub fn record_restart(&self, directory: &Path) -> io::Result<()> {
        if self.restart_time(directory)?.is_none() {
            self.save_restart(directory, now_ms())?;
        }
        Ok(())
    }

    fn save_restart(&self, directory: &Path, timestamp: u64) -> io::Result<()> {
        write_atomic(
            &operation_path(directory, self.revision).with_extension("restart"),
            timestamp.to_string().as_bytes(),
        )
    }

    fn patch_path(&self, directory: &Path) -> PathBuf {
        operation_path(directory, self.revision).with_extension("patch")
    }

    pub fn read_patch(&self, directory: &Path) -> io::Result<Vec<u8>> {
        let path = self.patch_path(directory);
        crate::worker_git::read_no_follow(&path, MAX_PLAN_PATCH)
            .map_err(|e| io::Error::new(e.kind(), format!("reading {}: {e}", path.display())))
    }

    pub fn stage(&self, directory: &Path) -> io::Result<()> {
        fs::create_dir_all(directory.join("plan-changes"))?;
        let mut record = format!(
            "1\t{}\t{}\t{}\t{}\n",
            self.revision, self.id, self.fingerprint, self.reason
        );
        if let Some(added) = &self.added {
            let deps = added
                .deps
                .iter()
                .map(usize::to_string)
                .collect::<Vec<_>>()
                .join(",");
            record.push_str(&format!("task\t{}\t{}\t{deps}\n", added.slot, added.name));
            for path in &added.paths {
                record.push_str(&format!("path\t{path}\n"));
            }
        }
        if let Some(parked) = &self.parked {
            record.push_str(&format!(
                "park\t{}\t{}\t{}\n",
                parked.task,
                parked.after,
                u64::try_from(parked.elapsed.as_nanos()).unwrap_or(u64::MAX)
            ));
            if let Some(timestamp) = parked.parked_at_ms {
                record.push_str(&format!("parked_at_ms\t{timestamp}\n"));
            }
        }
        write_atomic(&operation_path(directory, self.revision), record.as_bytes())
    }

    fn decode(revision: u64, id: &str, raw: &str) -> Option<Self> {
        let mut lines = raw.lines();
        let header = format!("1\t{revision}\t{id}\t");
        let (fingerprint, reason) = lines.next()?.strip_prefix(&header)?.split_once('\t')?;
        if fingerprint.len() != 64 || !fingerprint.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let mut added = None;
        let mut parked = None;
        for line in lines {
            match line.split('\t').collect::<Vec<_>>().as_slice() {
                ["task", slot, name, deps] if added.is_none() => {
                    let deps = deps
                        .split(',')
                        .filter(|d| !d.is_empty())
                        .map(str::parse)
                        .collect::<Result<_, _>>()
                        .ok()?;
                    let name = (*name).to_owned();
                    if name.is_empty() || name.chars().any(char::is_control) {
                        return None;
                    }
                    added = Some(NewTask {
                        slot: slot.parse().ok()?,
                        name,
                        deps,
                        paths: Vec::new(),
                    });
                }
                ["path", path] if !path.is_empty() && !path.contains(char::is_control) => {
                    added.as_mut()?.paths.push((*path).to_owned());
                }
                ["park", task, after, nanos] if parked.is_none() => {
                    parked = Some(ParkedTask {
                        task: task.parse().ok()?,
                        after: after.parse().ok()?,
                        elapsed: Duration::from_nanos(nanos.parse().ok()?),
                        parked_at_ms: None,
                    });
                }
                ["parked_at_ms", timestamp] => {
                    let park = parked.as_mut()?;
                    if park.parked_at_ms.replace(timestamp.parse().ok()?).is_some() {
                        return None;
                    }
                }
                _ => return None,
            }
        }
        (added.is_some() || parked.is_some()).then(|| Self {
            revision,
            id: id.to_owned(),
            fingerprint: fingerprint.to_owned(),
            reason: reason.to_owned(),
            added,
            parked,
        })
    }

    fn manifest_records(&self) -> String {
        format!(
            "{}extra\tplan_change\t{}\t{}\n",
            revision_record(self.revision),
            self.revision,
            self.id
        )
    }

    pub fn commit(&self, directory: &Path) -> io::Result<()> {
        extend_manifest(directory, &self.manifest_records())
    }
}

fn now_ms() -> u64 {
    u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis(),
    )
    .unwrap_or(u64::MAX)
}

pub(crate) fn store_patch(directory: &Path, change: &PlanChange, patch: &[u8]) -> io::Result<()> {
    if patch.len() as u64 > MAX_PLAN_PATCH {
        return Err(io::Error::other(format!(
            "plan patch exceeds {MAX_PLAN_PATCH} bytes"
        )));
    }
    fs::create_dir_all(directory.join("plan-changes"))?;
    let path = change.patch_path(directory);
    write_atomic(&path, patch)
        .map_err(|e| io::Error::new(e.kind(), format!("writing {}: {e}", path.display())))
}

fn operation_path(directory: &Path, revision: u64) -> PathBuf {
    directory
        .join("plan-changes")
        .join(format!("{revision}.tsv"))
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn fingerprint(task: usize, request: &AcceptedProposal) -> String {
    crate::sha256::sha256_hex(
        format!(
            "{task}\n{:?}\n{:?}",
            request.proposal, request.decision.action
        )
        .as_bytes(),
    )
}

pub(crate) fn revision_record(revision: u64) -> String {
    format!("extra\tplan_revision\t{revision}\n")
}

pub(crate) fn extend_manifest(directory: &Path, records: &str) -> io::Result<()> {
    let path = directory.join("run-manifest.tsv");
    let mut manifest = fs::read_to_string(&path)?;
    // Preserve complete legacy records and discard an interrupted append.
    manifest.truncate(manifest.rfind('\n').map_or(0, |end| end + 1));
    manifest.push_str(records);
    write_atomic(&path, manifest.as_bytes())
}
