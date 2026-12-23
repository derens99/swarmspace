use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::assist::Collaboration;
use crate::communication::{CommunicationEvent, CommunicationJournal, EventPayload};

use super::{
    escape_field, load_manifest_extra, load_resume_disposition, load_run_flags,
    save_manifest_extra, unescape_field, RunManifest,
};

pub(crate) struct ResumeMail {
    pub journal: Option<CommunicationJournal>,
    pub lineage: String,
    pub generation: u64,
}

impl ResumeMail {
    pub fn load(run_dir: &Path, task_count: usize) -> io::Result<Option<Self>> {
        let root = run_dir.join("communication");
        let saved_mode = load_run_flags(run_dir).and_then(|flags| flags.assist);
        match fs::symlink_metadata(&root) {
            Ok(meta) if meta.is_dir() => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Ok(_) => return Err(mail_error(&root, "expected a real directory")),
            Err(error) => return Err(mail_error(&root, &error.to_string())),
        }
        let path = root.join("journal");
        let journal = match fs::symlink_metadata(&path) {
            Ok(_) => Some(CommunicationJournal::read(path.clone())?),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(mail_error(&path, &error.to_string())),
        };
        let marker = root.join("generation");
        let generation = match fs::symlink_metadata(&marker) {
            Ok(_) => {
                let bytes = swarm_workspace::nofollow::read_no_follow(&marker, 32)
                    .map_err(|error| mail_error(&marker, &error.to_string()))?;
                Some(
                    std::str::from_utf8(&bytes)
                        .ok()
                        .and_then(|value| value.trim_end_matches('\n').parse::<u64>().ok())
                        .filter(|&value| value < u64::MAX)
                        .ok_or_else(|| mail_error(&marker, "invalid attempt generation"))?,
                )
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(mail_error(&marker, &error.to_string())),
        };
        if generation.is_some() && journal.is_none() {
            return Err(mail_error(&path, "missing journal for this messaging run"));
        }
        if journal.is_none()
            && !saved_mode.is_some_and(|assist| assist.collaboration != Collaboration::Off)
        {
            return Ok(None);
        }
        let events = journal.as_ref().map_or(&[][..], |journal| journal.events());
        let lineage_path = root.join("lineage");
        let saved_lineage = match swarm_workspace::nofollow::read_no_follow(&lineage_path, 4096) {
            Ok(bytes) => Some(
                String::from_utf8(bytes)
                    .map_err(|error| mail_error(&lineage_path, &error.to_string()))?,
            ),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(mail_error(&lineage_path, &error.to_string())),
        };
        let lineage = saved_lineage
            .or_else(|| events.first().map(|event| event.run_lineage.clone()))
            .unwrap_or_else(|| {
                run_dir
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned()
            });
        let mut generation = generation.unwrap_or_default();
        let ids: BTreeSet<_> = (1..=task_count).map(|n| format!("agent-{n}")).collect();
        for (index, event) in events.iter().enumerate() {
            let next = event
                .attempt
                .0
                .strip_prefix(&format!("{}-attempt-", event.task.0))
                .and_then(|value| {
                    value
                        .strip_prefix("g-")
                        .unwrap_or(value)
                        .parse::<u64>()
                        .ok()
                })
                .filter(|&value| value > 0 && value < u64::MAX);
            if event.run_lineage != lineage
                || !ids.contains(&event.task.0)
                || event
                    .recipient
                    .as_ref()
                    .is_some_and(|id| !ids.contains(&id.0))
                || next.is_none()
                || !valid_mail_payload(event, &events[..index])
            {
                let record = journal
                    .as_ref()
                    .expect("event has a journal")
                    .event_path(event.id);
                return Err(mail_error(
                    &record,
                    "invalid mail lineage, identity or payload",
                ));
            }
            generation = generation.max(next.unwrap_or_default());
        }
        Ok(Some(Self {
            journal,
            lineage,
            generation,
        }))
    }
}

fn valid_mail_payload(event: &CommunicationEvent, earlier: &[CommunicationEvent]) -> bool {
    let valid_body =
        |body: &str| body.chars().count() <= crate::communication::mailbox::MAX_BODY_CHARS;
    match &event.payload {
        EventPayload::Question { body, .. } => valid_body(body),
        EventPayload::Reply { body, thread } => {
            valid_body(body)
                && earlier.iter().any(|question| {
                    let EventPayload::Question {
                        thread: original, ..
                    } = &question.payload
                    else {
                        return false;
                    };
                    let same_thread = match original {
                        Some(original) => original == thread,
                        None => thread.parse().ok() == Some(question.id),
                    };
                    same_thread
                        && ((question.task == event.task && question.recipient == event.recipient)
                            || (question.recipient.as_ref() == Some(&event.task)
                                && event.recipient.as_ref() == Some(&question.task)))
                })
        }
        EventPayload::Acknowledgement { event_id } => {
            event.recipient.is_none()
                && event_id
                    .checked_sub(1)
                    .and_then(|index| usize::try_from(index).ok())
                    .and_then(|index| earlier.get(index))
                    .is_some_and(|message| {
                        crate::communication::mailbox::addressed_to(earlier, message, &event.task)
                    })
        }
        _ => true,
    }
}

fn mail_error(path: &Path, message: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("{}: {message}", path.display()),
    )
}

#[derive(Clone, Debug)]
pub(crate) struct SpawnedTask {
    pub name: String,
    pub dependencies: Vec<usize>,
    pub legacy_dependencies: Vec<String>,
}

/// Every active task from the original run, in its original slot order.
pub struct ResumeTasks {
    pub(crate) paths: Vec<String>,
    pub(crate) completed: Vec<bool>,
    pub(crate) names: Vec<String>,
    pub(crate) spawned: Vec<SpawnedTask>,
    pub(crate) requeued: BTreeSet<(usize, usize)>,
    pub(crate) snapshots: BTreeSet<usize>,
    pub(crate) dependencies: Option<Vec<(usize, usize)>>,
    pub(crate) plan: crate::replan::apply::PlanHistory,
    pub(crate) retry_notes: BTreeMap<usize, String>,
}

impl ResumeTasks {
    pub fn has_pending(&self) -> bool {
        self.completed.contains(&false)
    }

    /// No task slots at all. A real run always has at least one, so this is a
    /// damaged manifest and never a finished run.
    pub fn is_empty(&self) -> bool {
        self.paths.is_empty()
    }
}

/// The error for a manifest that lists no tasks.
pub fn no_tasks_error(run_dir: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!(
            "{} lists no tasks; it is damaged or was cut short, so the run's state is unknown",
            run_dir.join("run-manifest.tsv").display()
        ),
    )
}

/// Active task files that still need to run, including worker follow-ups.
pub fn pending_tasks_for_resume(run_dir: &Path, manifest: &RunManifest) -> io::Result<Vec<String>> {
    let tasks = load_resume_tasks(run_dir, manifest)?;
    if tasks.is_empty() {
        return Err(no_tasks_error(run_dir));
    }
    Ok(tasks
        .paths
        .into_iter()
        .zip(tasks.completed)
        .filter_map(|(path, completed)| (!completed).then_some(path))
        .collect())
}

pub(crate) fn save_spawned_task(
    directory: &Path,
    index: usize,
    task: &SpawnedTask,
    revision: Option<u64>,
) -> io::Result<()> {
    let dependencies = task
        .dependencies
        .iter()
        .map(usize::to_string)
        .collect::<Vec<_>>()
        .join(",");
    save_plan_extra(
        directory,
        "spawned_task",
        &format!("{index}\t{}\t{dependencies}", escape_field(&task.name)),
        revision,
    )
}

pub(crate) fn save_requeued_dependency(
    directory: &Path,
    task: usize,
    dep: usize,
    revision: Option<u64>,
) -> io::Result<()> {
    save_plan_extra(
        directory,
        "requeued_dependency",
        &format!("{task}\t{dep}"),
        revision,
    )
}

fn save_plan_extra(
    directory: &Path,
    key: &str,
    value: &str,
    revision: Option<u64>,
) -> io::Result<()> {
    if let Some(revision) = revision {
        use crate::replan::apply::{extend_manifest, revision_record};
        let _lock = super::manifest_lock(directory)?;
        extend_manifest(
            directory,
            &format!("extra\t{key}\t{value}\n{}", revision_record(revision)),
        )
    } else {
        save_manifest_extra(directory, key, value)
    }
}

pub(crate) fn spawned_tasks(
    run_dir: &Path,
    user_count: usize,
    results: &str,
    saved: &str,
) -> io::Result<(Vec<SpawnedTask>, crate::replan::apply::PlanHistory)> {
    let mut spawned = BTreeMap::new();
    for line in results.lines() {
        let Some(fields) = line.strip_prefix("# spawned\tagent-") else {
            continue;
        };
        let mut fields = fields.split('\t');
        let (Some(slot), Some(name), Some(_parent), Some(dependencies)) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        let (Ok(number), Some(name), Some(dependencies)) = (
            slot.parse::<usize>(),
            name.strip_prefix("name="),
            dependencies.strip_prefix("depends_on="),
        ) else {
            continue;
        };
        if let Some(index) = number.checked_sub(1) {
            spawned.insert(
                index,
                SpawnedTask {
                    name: name.to_owned(),
                    dependencies: Vec::new(),
                    legacy_dependencies: dependencies
                        .split(',')
                        .filter(|d| !d.is_empty())
                        .map(str::to_owned)
                        .collect(),
                },
            );
        }
    }
    for line in saved.lines() {
        let Some(fields) = line.strip_prefix("extra\tspawned_task\t") else {
            continue;
        };
        let invalid = || {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid spawned_task manifest record",
            )
        };
        let mut fields = fields.splitn(3, '\t');
        let index = fields
            .next()
            .and_then(|v| v.parse().ok())
            .ok_or_else(invalid)?;
        let name = unescape_field(fields.next().ok_or_else(invalid)?);
        let dependencies = fields.next().ok_or_else(invalid)?;
        let dependencies = dependencies
            .split(',')
            .filter(|d| !d.is_empty())
            .map(str::parse)
            .collect::<Result<_, _>>()
            .map_err(|_| invalid())?;
        spawned.insert(
            index,
            SpawnedTask {
                name,
                dependencies,
                legacy_dependencies: Vec::new(),
            },
        );
    }
    let plan = crate::replan::apply::PlanHistory::load(run_dir, saved)?;
    for added in plan
        .changes
        .iter()
        .filter_map(|change| change.added.as_ref())
    {
        if spawned
            .insert(
                added.slot,
                SpawnedTask {
                    name: added.name.clone(),
                    dependencies: added.deps.clone(),
                    legacy_dependencies: Vec::new(),
                },
            )
            .is_some()
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("duplicate committed plan task slot {}", added.slot + 1),
            ));
        }
    }

    for (offset, &index) in spawned.keys().enumerate() {
        if index != user_count + offset {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "non-contiguous spawned task slots",
            ));
        }
    }
    Ok((spawned.into_values().collect(), plan))
}

// Recognize scalar assertions without copying arbitrary log text.
fn assertion_values(line: &str) -> Option<String> {
    let (expected, got) = line
        .strip_prefix("AssertionError: expected ")?
        .split_once(", got ")?;
    let scalar = |s: &str| matches!(s, "True" | "False" | "None") || s.parse::<i16>().is_ok();
    (expected.len() <= 6 && got.len() <= 6 && scalar(expected) && scalar(got))
        .then(|| format!(" Expected {expected}, observed {got}."))
}

// Do not forward arbitrary commands, logs, secrets or worker instructions
// into another session. Only report the failure stage and known diagnostics.
fn retry_note(run_dir: &Path, agent: &str, row: &crate::run_results::ResultRow) -> Option<String> {
    let reason = match row.outcome.as_str() {
        "tests_failed" if row.detail.starts_with("Acceptance check failed") => {
            "task acceptance check failed"
        }
        "tests_failed" => "test gate failed",
        "conflict" => "merge conflicted with the verified branch",
        "worker_failed" => "worker did not finish successfully",
        _ => return None,
    };
    let mut note = format!("Retry: the previous {reason}.");
    if row.outcome == "tests_failed" {
        let path = Path::new(agent).join("test.log");
        if let Ok(log) = crate::worker_git::read_tree_file(run_dir, path, 256 * 1024) {
            for line in String::from_utf8_lossy(&log).lines().rev() {
                if let Some(values) = assertion_values(line.trim()) {
                    note.push_str(&values);
                    break;
                }
                let evidence = match line.trim() {
                    line if line == "AssertionError" || line.starts_with("AssertionError:") => {
                        "An assertion failed."
                    }
                    line if line.starts_with("ModuleNotFoundError:") => {
                        "A required module was missing."
                    }
                    line if line.starts_with("PermissionError:") => "A permission error occurred.",
                    _ => continue,
                };
                note.push(' ');
                note.push_str(evidence);
                break;
            }
        }
        note.push_str(" Reproduce the failure on the current tree. Inspect intermediate values before choosing a fix and rerun the check without weakening it.");
    }
    Some(note)
}

pub fn load_resume_tasks(run_dir: &Path, manifest: &RunManifest) -> io::Result<ResumeTasks> {
    let disposition = load_resume_disposition(run_dir, manifest)?;
    let names: Vec<String> = read_optional(&run_dir.join("task-names"))?
        .lines()
        .map(str::to_owned)
        .collect();
    let results = read_optional(&run_dir.join("results.tsv"))?;
    let saved = read_optional(&run_dir.join("run-manifest.tsv"))?;
    let (spawned, plan) = spawned_tasks(run_dir, manifest.tasks.len(), &results, &saved)?;
    let mut paths: Vec<String> = manifest
        .tasks
        .iter()
        .map(|task| {
            let path = Path::new(task);
            if path.is_absolute() || path.exists() {
                task.clone()
            } else {
                let in_repo = manifest.repo.join(path);
                if in_repo.exists() {
                    in_repo.to_string_lossy().into_owned()
                } else {
                    task.clone()
                }
            }
        })
        .collect();
    for offset in 0..spawned.len() {
        paths.push(
            spawned_task_path(run_dir, offset)
                .to_string_lossy()
                .into_owned(),
        );
    }
    let completed: Vec<_> = (0..paths.len())
        .map(|index| disposition.task_completed(&format!("agent-{}", index + 1)))
        .collect();
    let mut retry_notes = BTreeMap::new();
    for (index, done) in completed.iter().enumerate() {
        if !done {
            let agent = format!("agent-{}", index + 1);
            if let Some(note) = disposition
                .rows
                .get(&agent)
                .and_then(|row| retry_note(run_dir, &agent, row))
            {
                retry_notes.insert(index, note);
            }
        }
    }
    let mut requeued: BTreeSet<(usize, usize)> = results
        .lines()
        .filter_map(|line| {
            let (agent, after) = line
                .strip_prefix("# requeued\tagent-")?
                .split_once("\tafter=")?;
            let task = agent.parse::<usize>().ok()?.checked_sub(1)?;
            let dep = names.iter().position(|name| name == after)?;
            Some((task, dep))
        })
        .collect();
    requeued.extend(saved.lines().filter_map(|line| {
        let (task, dep) = line
            .strip_prefix("extra\trequeued_dependency\t")?
            .split_once('\t')?;
        Some((task.parse::<usize>().ok()?, dep.parse::<usize>().ok()?))
    }));
    let invalid = || {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid task inputs in manifest",
        )
    };
    for parked in plan
        .changes
        .iter()
        .filter_map(|change| change.parked.as_ref())
    {
        if parked.task >= paths.len()
            || parked.after >= paths.len()
            || requeued.iter().any(|&(task, _)| task == parked.task)
        {
            return Err(invalid());
        }
        requeued.insert((parked.task, parked.after));
    }
    let snapshots = load_manifest_extra(run_dir, "task_snapshots")
        .unwrap_or_default()
        .split(',')
        .filter(|index| !index.is_empty())
        .map(str::parse)
        .collect::<Result<_, _>>()
        .map_err(|_| invalid())?;
    let dependencies = load_manifest_extra(run_dir, "task_dependencies")
        .map(|raw| {
            raw.split(',')
                .filter(|edge| !edge.is_empty())
                .map(|edge| {
                    let (task, dep) = edge.split_once(':').ok_or_else(invalid)?;
                    Ok((
                        task.parse().map_err(|_| invalid())?,
                        dep.parse().map_err(|_| invalid())?,
                    ))
                })
                .collect::<io::Result<_>>()
        })
        .transpose()?;
    Ok(ResumeTasks {
        paths,
        completed,
        names,
        spawned,
        requeued,
        snapshots,
        dependencies,
        plan,
        retry_notes,
    })
}

pub(crate) fn user_task_snapshot_path(run_dir: &Path, index: usize, input: &Path) -> PathBuf {
    run_dir
        .join("task-inputs")
        .join(format!("agent-{}", index + 1))
        .join(input.file_name().unwrap_or_else(|| "task.md".as_ref()))
}

pub(crate) fn spawned_task_path(run_dir: &Path, offset: usize) -> PathBuf {
    run_dir
        .join("spawned")
        .join(format!("task-{}.md", offset + 1))
}

pub(crate) fn read_optional(path: &Path) -> io::Result<String> {
    match swarm_workspace::nofollow::read_file_no_follow(path) {
        Ok(bytes) => String::from_utf8(bytes).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("invalid UTF-8 in {}", path.display()),
            )
        }),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        Err(error) => Err(error),
    }
}
