//! Read-only collaboration metadata shared by local inspection and run status.
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::communication::mailbox::QUESTION_TTL;
use crate::communication::{AgreementRegistry, EventPayload, StableTaskId};
use crate::run_record::{ResumeMail, ResumeTasks, RunDisposition, RunManifest};

use crate::json::{field, obj, string, JsonVal as J};

const MAX_ITEMS: usize = 64;
const MAX_LINKS: usize = 16;
const MAX_TEXT: usize = 256;

fn safe(value: &str, limit: usize) -> J {
    let mut chars = value.chars().map(|ch| {
        if ch.is_control()
            || matches!(ch, '\u{061c}' | '\u{200e}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        {
            ' '
        } else {
            ch
        }
    });
    let mut text: String = chars.by_ref().take(limit).collect();
    if chars.next().is_some() {
        text.push('…');
    }
    string(text)
}

fn num(value: impl Into<u128>) -> J {
    J::Num(value.into() as f64)
}

fn task_id(index: usize) -> String {
    format!("agent-{}", index + 1)
}

fn take(items: impl IntoIterator<Item = J>) -> J {
    J::Arr(items.into_iter().take(MAX_ITEMS).collect())
}

fn time_ms(time: SystemTime) -> u128 {
    time.duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}

pub(crate) fn diagnostic(message: &str) -> J {
    obj([
        ("version", num(1u64)),
        ("state", string("unavailable")),
        ("diagnostic", safe(message, MAX_TEXT * 2)),
        ("goal_verdict", string("unverified")),
    ])
}

pub(crate) fn error(value: &J) -> Option<&str> {
    value.get("diagnostic").and_then(J::as_str)
}

pub(super) fn private_messages(dir: &Path, task_count: usize) -> io::Result<J> {
    let mail = ResumeMail::load(dir, task_count)?;
    let mut messages = mail
        .as_ref()
        .and_then(|mail| mail.journal.as_ref())
        .into_iter()
        .flat_map(|journal| journal.events().iter().rev())
        .filter_map(|event| {
            let (kind, body) = match &event.payload {
                EventPayload::Question { body, .. } => ("question", body),
                EventPayload::Reply { body, .. } => ("reply", body),
                _ => return None,
            };
            Some(obj([
                ("id", num(event.id)),
                ("kind", string(kind)),
                ("task_id", string(&event.task.0)),
                (
                    "recipient_id",
                    event.recipient.as_ref().map_or(J::Null, |id| string(&id.0)),
                ),
                (
                    "body",
                    safe(body, crate::communication::mailbox::MAX_BODY_CHARS),
                ),
            ]))
        })
        .take(MAX_ITEMS)
        .collect::<Vec<_>>();
    messages.reverse();
    Ok(J::Arr(messages))
}

pub(crate) struct Records<'a> {
    pub dir: &'a Path,
    pub manifest: &'a RunManifest,
    pub tasks: &'a ResumeTasks,
    pub run: &'a RunDisposition,
    pub summary: &'a J,
    pub reported_cost: Option<f64>,
}

impl Records<'_> {
    pub(crate) fn project(&self) -> J {
        self.read()
            .unwrap_or_else(|err| diagnostic(&err.to_string()))
    }

    fn read(&self) -> io::Result<J> {
        let task_count = self.tasks.completed.len();
        let mail = ResumeMail::load(self.dir, task_count)?;
        if mail.is_none() && self.tasks.plan.revision == 0 {
            return Ok(J::Null);
        }
        let journal = mail.as_ref().and_then(|mail| mail.journal.as_ref());
        if mail.is_some() && journal.is_none() {
            return Err(io::Error::other(
                "communication/journal is missing for this collaboration run",
            ));
        }
        let events = journal.map_or(&[][..], |journal| journal.events());
        let lineage = mail.as_ref().map_or_else(
            || self.dir.file_name().unwrap_or_default().to_string_lossy(),
            |mail| std::borrow::Cow::Borrowed(mail.lineage.as_str()),
        );
        let contracts = journal
            .map(|journal| {
                AgreementRegistry::new(
                    journal,
                    lineage.as_ref(),
                    (0..task_count).map(|index| StableTaskId(task_id(index))),
                )
            })
            .transpose()
            .map_err(|error| {
                io::Error::other(format!("communication/journal agreement replay: {error}"))
            })?;
        let agreements: BTreeMap<_, _> = contracts
            .iter()
            .flat_map(|registry| registry.agreements())
            .map(|agreement| (agreement.name.as_str(), agreement))
            .collect();
        let interrupted = self.summary.get("interrupted").and_then(J::as_bool) == Some(true);
        let final_report = self.summary.as_obj().is_some() && self.run.publication.is_some();
        let running = !final_report && crate::activity::live(self.dir, 0);
        let queue_state = if interrupted {
            "interrupted"
        } else if final_report {
            "finished"
        } else if running {
            "running"
        } else {
            "inactive"
        };
        let observed_ms = if running {
            time_ms(SystemTime::now())
        } else {
            std::fs::metadata(self.dir.join("results.tsv"))
                .and_then(|meta| meta.modified())
                .ok()
                .map(time_ms)
                .unwrap_or_default()
                .max(events.last().map_or(0, |event| event.timestamp_ms))
        };
        let graph = self.graph()?;
        let mut restarts = 0u64;
        let mut parked_wait_ms = 0u128;
        let mut plan_changes = Vec::new();
        let first_change = self.tasks.plan.changes.len().saturating_sub(MAX_ITEMS);
        for (index, change) in self.tasks.plan.changes.iter().enumerate() {
            let mut park = J::Null;
            if let Some(parked) = &change.parked {
                let restarted = change.restart_time(self.dir)?;
                restarts += u64::from(restarted.is_some());
                let wait = parked.parked_at_ms.map(|start| {
                    restarted
                        .map_or(observed_ms, u128::from)
                        .saturating_sub(u128::from(start))
                });
                parked_wait_ms += wait.unwrap_or_default();
                park = obj([
                    ("task_id", string(task_id(parked.task))),
                    ("blocker_id", string(task_id(parked.after))),
                    ("restarted_at_ms", restarted.map_or(J::Null, num)),
                    ("waiting_ms", wait.map_or(J::Null, num)),
                ]);
            }
            if index >= first_change {
                plan_changes.push(obj([
                    ("revision", num(change.revision)),
                    ("reason", safe(&change.reason, MAX_TEXT)),
                    (
                        "added_task_id",
                        change
                            .added
                            .as_ref()
                            .map_or(J::Null, |task| string(task_id(task.slot))),
                    ),
                    ("parked", park),
                ]));
            }
        }
        let mut questions = BTreeMap::new();
        let mut threads = BTreeMap::new();
        let mut message_threads = BTreeMap::new();
        let mut deferred = BTreeMap::new();
        let mut public_events = Vec::new();
        let first_event = events.len().saturating_sub(MAX_ITEMS);
        for (index, event) in events.iter().enumerate() {
            let mut fields = BTreeMap::from([
                ("id".into(), num(event.id)),
                ("timestamp_ms".into(), num(event.timestamp_ms)),
                ("task_id".into(), string(&event.task.0)),
                ("attempt_id".into(), safe(&event.attempt.0, MAX_TEXT)),
                (
                    "recipient_id".into(),
                    event.recipient.as_ref().map_or(J::Null, |id| string(&id.0)),
                ),
            ]);
            let kind = match &event.payload {
                EventPayload::Question { thread, .. } => {
                    threads.insert(
                        thread.clone().unwrap_or_else(|| event.id.to_string()),
                        event.id,
                    );
                    questions.insert(event.id, (event, None));
                    message_threads.insert(event.id, (event.id, &event.task));
                    fields.insert("thread_id".into(), num(event.id));
                    "question"
                }
                EventPayload::Reply { thread, .. } => {
                    if let Some(&id) = threads.get(thread) {
                        if let Some((_, reply)) = questions.get_mut(&id) {
                            reply.get_or_insert(event.timestamp_ms);
                        }
                        fields.insert("thread_id".into(), num(id));
                        message_threads.insert(event.id, (id, &event.task));
                    }
                    "reply"
                }
                EventPayload::Acknowledgement { event_id } => {
                    fields.insert("message_id".into(), num(*event_id));
                    if let Some(&(id, sender)) = message_threads.get(event_id) {
                        fields.insert("thread_id".into(), num(id));
                        fields.insert("recipient_id".into(), string(&sender.0));
                    }
                    "acknowledgement"
                }
                EventPayload::Decision { accepted, reason } => {
                    fields.insert("accepted".into(), J::Bool(*accepted));
                    fields.insert("reason".into(), safe(reason, MAX_TEXT));
                    "decision"
                }
                EventPayload::PlanDecision {
                    action,
                    revision,
                    reason,
                    required,
                } => {
                    if !matches!(
                        action.as_str(),
                        "add_dependency"
                            | "add_prerequisite"
                            | "add_follow_up"
                            | "defer"
                            | "reject"
                    ) || *revision > self.tasks.plan.revision
                    {
                        return Err(io::Error::other(format!(
                            "communication/journal event {} has an invalid plan decision",
                            event.id
                        )));
                    }
                    fields.insert("action".into(), safe(action, MAX_TEXT));
                    fields.insert("revision".into(), num(*revision));
                    fields.insert("reason".into(), safe(reason, MAX_TEXT));
                    fields.insert("required".into(), J::Bool(*required));
                    // A decision is also delivered to affected peers.
                    if event.recipient.as_ref() == Some(&event.task) {
                        let key = (&event.task, *required);
                        if action == "defer" || (action == "reject" && *required) {
                            deferred.insert(key, fields.clone());
                        } else {
                            deferred.remove(&key);
                        }
                    }
                    "plan_decision"
                }
                EventPayload::Agreement {
                    name,
                    revision,
                    action,
                    data,
                    ..
                } => {
                    fields.insert("contract".into(), safe(name, MAX_TEXT));
                    fields.insert("revision".into(), num(*revision));
                    fields.insert("action".into(), safe(action, MAX_TEXT));
                    if let Some(agreement) = agreements.get(name.as_str()) {
                        if action == "accept" {
                            fields.insert("recipient_id".into(), string(&agreement.owner.0));
                        } else {
                            fields.insert(
                                "recipient_ids".into(),
                                J::Arr(
                                    (action == "reject")
                                        .then_some(&agreement.owner)
                                        .into_iter()
                                        .chain(&agreement.consumers)
                                        .filter(|task| **task != event.task)
                                        .take(MAX_LINKS)
                                        .map(|consumer| string(&consumer.0))
                                        .collect(),
                                ),
                            );
                        }
                    }
                    if action == "reject" {
                        if let Some((_, reason)) = data.split_once('\n') {
                            fields.insert("reason".into(), safe(reason, MAX_TEXT));
                        }
                    }
                    "contract"
                }
            };
            fields.insert("kind".into(), string(kind));
            if index >= first_event {
                public_events.push(J::Obj(fields));
            }
        }
        let deferred_count = deferred.len();
        let deferred = take(deferred.into_values().map(|mut fields| {
            fields.insert("kind".into(), string("plan_decision"));
            J::Obj(fields)
        }));
        let mut outstanding = Vec::new();
        let mut outstanding_count = 0u64;
        let mut question_wait_ms = 0u128;
        for (id, (event, reply)) in questions {
            let wait = reply
                .unwrap_or(observed_ms)
                .saturating_sub(event.timestamp_ms);
            question_wait_ms += wait.min(QUESTION_TTL.as_millis());
            if reply.is_none() && wait < QUESTION_TTL.as_millis() {
                outstanding_count += 1;
                if outstanding.len() < MAX_ITEMS {
                    outstanding.push(obj([
                        ("id", num(id)),
                        ("task_id", string(&event.task.0)),
                        (
                            "recipient_id",
                            event.recipient.as_ref().map_or(J::Null, |id| string(&id.0)),
                        ),
                        ("waiting_ms", num(wait)),
                    ]));
                }
            }
        }
        let review_calls = match swarm_workspace::nofollow::read_no_follow(
            &self.dir.join("plan-review-attempts"),
            4096,
        ) {
            Ok(bytes) => num(bytes
                .split(|&byte| byte == b'\n')
                .filter(|line| !line.is_empty())
                .count() as u64),
            Err(err) if err.kind() == io::ErrorKind::NotFound => num(0u64),
            Err(err) => {
                return Err(io::Error::new(
                    err.kind(),
                    format!("plan-review-attempts: {err}"),
                ))
            }
        };
        let publication = self.run.publication.as_ref().map_or(J::Null, |publish| {
            obj([
                ("status", safe(&publish.status, MAX_TEXT)),
                ("ref_name", safe(&publish.ref_name, MAX_TEXT)),
                ("tip", safe(&publish.tip, MAX_TEXT)),
                ("reason", safe(&publish.reason, MAX_TEXT)),
            ])
        });
        let goal = super::verdict::verdict_from_summary(
            self.dir,
            crate::goal_session::handoff(self.dir).as_ref(),
            self.run,
            self.summary,
        );
        let event_count = events.len();
        let original = self.manifest.tasks.len();
        Ok(obj([
            ("version", num(1u64)),
            ("state", string("available")),
            ("lineage", safe(&lineage, MAX_TEXT)),
            ("plan_revision", num(self.tasks.plan.revision)),
            ("original_tasks", num(original as u64)),
            (
                "discovered_tasks",
                num(task_count.saturating_sub(original) as u64),
            ),
            ("tasks", graph),
            ("outstanding_questions", J::Arr(outstanding)),
            ("outstanding_question_count", num(outstanding_count)),
            ("question_wait_ms", num(question_wait_ms)),
            ("deferred_work", deferred),
            ("deferred_count", num(deferred_count as u64)),
            ("requeues", num(self.tasks.requeued.len() as u64)),
            ("restarts", num(restarts)),
            ("parked_wait_ms", num(parked_wait_ms)),
            ("plan_changes", J::Arr(plan_changes)),
            ("review_calls", review_calls),
            ("review_cost_usd", J::Null),
            (
                "reported_cost_usd",
                self.reported_cost.map_or(J::Null, J::Num),
            ),
            ("cost_known", J::Bool(self.reported_cost.is_some())),
            (
                "contracts",
                contracts.as_ref().map_or_else(
                    || J::Arr(vec![]),
                    |registry| {
                        take(registry.agreements().map(|contract| {
                            let latest = contract.revisions.last();
                            obj([
                                ("name", safe(&contract.name, MAX_TEXT)),
                                ("owner_id", string(&contract.owner.0)),
                                ("agreed_version", num(contract.agreed_version)),
                                ("latest_version", latest.map_or(J::Null, |r| num(r.version))),
                                (
                                    "pending",
                                    J::Bool(latest.is_some_and(|revision| !revision.agreed)),
                                ),
                                (
                                    "rejections",
                                    latest.map_or(J::Null, |r| num(r.rejections.len() as u64)),
                                ),
                            ])
                        }))
                    },
                ),
            ),
            (
                "queue",
                obj([
                    ("state", string(queue_state)),
                    (
                        "completed",
                        num(self.tasks.completed.iter().filter(|&&done| done).count() as u64),
                    ),
                ]),
            ),
            ("publication", publication),
            ("goal_verdict", string(goal.verdict)),
            ("event_count", num(event_count as u64)),
            ("events", J::Arr(public_events)),
        ]))
    }

    fn graph(&self) -> io::Result<J> {
        let tasks = self.tasks;
        let mut dependencies = vec![BTreeSet::new(); tasks.completed.len()];
        let invalid =
            || io::Error::new(io::ErrorKind::InvalidData, "invalid task graph dependency");
        let initial = tasks
            .dependencies
            .as_deref()
            .unwrap_or_default()
            .iter()
            .copied();
        let discovered = tasks.spawned.iter().enumerate().flat_map(|(offset, task)| {
            let index = self.manifest.tasks.len() + offset;
            task.dependencies
                .iter()
                .copied()
                .chain(
                    task.legacy_dependencies
                        .iter()
                        .filter_map(|name| tasks.names.iter().position(|n| n == name)),
                )
                .map(move |dep| (index, dep))
        });
        for (task, dep) in initial
            .chain(discovered)
            .chain(tasks.requeued.iter().copied())
        {
            if task == dep || dep >= tasks.completed.len() {
                return Err(invalid());
            }
            dependencies.get_mut(task).ok_or_else(invalid)?.insert(dep);
        }
        Ok(take(dependencies.iter().enumerate().map(|(task, deps)| {
            let id = task_id(task);
            let done = tasks.completed[task];
            let blockers = deps
                .iter()
                .copied()
                .filter(|&dep| !done && !tasks.completed[dep]);
            let links = |indices: &mut dyn Iterator<Item = usize>| {
                J::Arr(
                    indices
                        .take(MAX_LINKS)
                        .map(|index| string(task_id(index)))
                        .collect(),
                )
            };
            obj([
                ("id", string(&id)),
                (
                    "name",
                    safe(tasks.names.get(task).map_or(&id, String::as_str), MAX_TEXT),
                ),
                (
                    "origin",
                    string(if task < self.manifest.tasks.len() {
                        "original"
                    } else {
                        "discovered"
                    }),
                ),
                ("completed", J::Bool(done)),
                (
                    "outcome",
                    self.run
                        .rows
                        .get(&id)
                        .map_or(J::Null, |row| safe(&row.outcome, MAX_TEXT)),
                ),
                ("dependencies", links(&mut deps.iter().copied())),
                ("blocker_count", num(blockers.clone().count() as u64)),
                ("blockers", links(&mut blockers.clone())),
            ])
        })))
    }
}

pub(crate) fn lines(value: &J) -> Vec<String> {
    if let Some(error) = error(value) {
        return vec![format!("Collaboration status unavailable · {error}")];
    }
    if matches!(value, J::Null) {
        return Vec::new();
    }
    let count = |key| value.get(key).and_then(J::as_u64).unwrap_or_default();
    let items = |key| value.get(key).and_then(J::as_arr).unwrap_or_default();
    let mut lines = vec![format!(
        "Collaboration · {} original, {} discovered · revision {} · {} outstanding question(s) · {} deferred · {} review call(s)",
        count("original_tasks"), count("discovered_tasks"), count("plan_revision"),
        count("outstanding_question_count"), count("deferred_count"), count("review_calls"),
    )];
    lines.push(format!(
        "  {} restart(s) · {:.1}s prerequisite wait · {:.1}s question wait · {}",
        count("restarts"),
        count("parked_wait_ms") as f64 / 1000.0,
        count("question_wait_ms") as f64 / 1000.0,
        crate::cost::display_cost(value.get("reported_cost_usd").and_then(J::as_f64)),
    ));
    for task in items("tasks") {
        let blockers = task.get("blockers").and_then(J::as_arr).unwrap_or_default();
        if !blockers.is_empty() {
            lines.push(format!(
                "  {} ({}) blocked by {}",
                field(task, "id"),
                field(task, "name"),
                blockers
                    .iter()
                    .filter_map(J::as_str)
                    .collect::<Vec<_>>()
                    .join(", "),
            ));
        }
    }
    for contract in items("contracts") {
        let version = contract
            .get("latest_version")
            .and_then(J::as_u64)
            .unwrap_or_default();
        let agreed = contract
            .get("agreed_version")
            .and_then(J::as_u64)
            .unwrap_or_default();
        lines.push(format!(
            "  Contract {} v{version} · agreed through v{agreed}",
            field(contract, "name")
        ));
    }
    let deferred = items("deferred_work");
    for event in deferred
        .iter()
        .chain(items("events").iter().filter(|event| {
            !deferred
                .iter()
                .any(|pending| pending.get("id") == event.get("id"))
        }))
    {
        if field(event, "kind") == "plan_decision"
            && event.get("recipient_id") == event.get("task_id")
        {
            lines.push(format!(
                "  {} {} · {}",
                field(event, "task_id"),
                field(event, "action"),
                field(event, "reason")
            ));
        }
    }
    lines
}
