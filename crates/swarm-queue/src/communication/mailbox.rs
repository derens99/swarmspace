//! In-memory task routing backed by the durable communication journal.
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use super::{
    AttemptId, CommunicationEvent, CommunicationJournal, EventPayload, RequestKey, StableTaskId,
};

pub const MAX_BODY_CHARS: usize = 2_000;
pub const MAX_OPEN_QUESTIONS: usize = 3;
pub const MAX_THREAD_EXCHANGES: usize = 4;
pub const MAX_RESTARTS: usize = 1;
pub const MAX_BROADCAST_RECIPIENTS: usize = 16;
pub const MAX_PAGE_EVENTS: usize = 100;
pub const MAX_PAGE_BYTES: usize = 64 * 1024;
pub const QUESTION_TTL: Duration = Duration::from_secs(30 * 60);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Task {
    pub id: StableTaskId,
    pub name: String,
    pub finished: bool,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Binding {
    pub task: StableTaskId,
    pub attempt: AttemptId,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Page {
    pub events: Vec<CommunicationEvent>,
    pub next_after: Option<u64>,
}

pub struct Mailbox {
    journal: CommunicationJournal,
    lineage: String,
    tasks: BTreeMap<StableTaskId, Task>,
    bindings: BTreeMap<AttemptId, StableTaskId>,
    restarts: BTreeMap<StableTaskId, usize>,
    now: Box<dyn Fn() -> u128 + Send>,
}

impl Mailbox {
    pub fn new(
        journal: CommunicationJournal,
        lineage: impl Into<String>,
        tasks: Vec<Task>,
    ) -> Self {
        Self::with_clock(journal, lineage, tasks, || {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis()
        })
    }
    pub fn with_clock<F: Fn() -> u128 + Send + 'static>(
        journal: CommunicationJournal,
        lineage: impl Into<String>,
        tasks: Vec<Task>,
        now: F,
    ) -> Self {
        Self {
            journal,
            lineage: lineage.into(),
            tasks: tasks.into_iter().map(|t| (t.id.clone(), t)).collect(),
            bindings: BTreeMap::new(),
            restarts: BTreeMap::new(),
            now: Box::new(now),
        }
    }
    pub fn journal(&self) -> &CommunicationJournal {
        &self.journal
    }
    pub(crate) fn journal_mut(&mut self) -> &mut CommunicationJournal {
        &mut self.journal
    }
    pub fn bind(&mut self, task: &StableTaskId, attempt: AttemptId) -> io::Result<()> {
        self.require_task(task)?;
        if self.bindings.contains_key(&attempt) {
            return Err(err("attempt is already bound"));
        }
        let old = self
            .bindings
            .iter()
            .find(|(_, t)| *t == task)
            .map(|(a, _)| a.clone());
        if let Some(previous) = old {
            let count = self.restarts.entry(task.clone()).or_default();
            if *count >= MAX_RESTARTS {
                return Err(err("restart limit is 1 per task"));
            }
            *count += 1;
            self.bindings.remove(&previous);
        }
        self.bindings.insert(attempt, task.clone());
        Ok(())
    }
    pub(crate) fn register_task(&mut self, task: Task) {
        self.tasks.insert(task.id.clone(), task);
    }

    // The scheduler may dispatch a rescue alongside its primary. Each has
    // a separate checkout and attempt binding, with a shared task inbox.
    pub(crate) fn bind_worker(&mut self, task: &StableTaskId, attempt: AttemptId) {
        self.bindings.insert(attempt, task.clone());
    }

    pub fn unbind(&mut self, attempt: &AttemptId) {
        self.bindings.remove(attempt);
    }
    pub fn roster(&self) -> Vec<Task> {
        self.tasks.values().cloned().collect()
    }
    pub fn set_finished(&mut self, task: &StableTaskId, finished: bool) -> io::Result<()> {
        self.tasks
            .get_mut(task)
            .ok_or_else(|| err("unknown destination task"))?
            .finished = finished;
        Ok(())
    }
    pub fn resolve(&self, name_or_id: &str) -> io::Result<StableTaskId> {
        let found: Vec<_> = self
            .tasks
            .values()
            .filter(|t| t.id.0 == name_or_id || t.name == name_or_id)
            .collect();
        match found.as_slice() {
            [] => Err(err("unknown destination")),
            [t] => Ok(t.id.clone()),
            _ => Err(err("ambiguous destination")),
        }
    }
    pub fn ask(
        &mut self,
        attempt: &AttemptId,
        to: &str,
        body: &str,
        key: &str,
    ) -> io::Result<CommunicationEvent> {
        self.send(
            attempt,
            Some(self.resolve(to)?),
            body,
            RequestKey(key.into()),
            None,
        )
    }
    pub fn broadcast(
        &mut self,
        attempt: &AttemptId,
        body: &str,
        key_prefix: &str,
    ) -> io::Result<Vec<CommunicationEvent>> {
        let sender = self.sender(attempt)?;
        validate_body(body)?;
        let recipients: Vec<_> = self
            .tasks
            .values()
            .filter(|t| t.id != sender && !t.finished)
            .map(|t| t.id.clone())
            .collect();
        if recipients.len() > MAX_BROADCAST_RECIPIENTS {
            return Err(err("broadcast fan-out limit is 16 recipients"));
        }
        if recipients.is_empty() {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        for to in recipients {
            let key = RequestKey(format!("{key_prefix}:{}", to.0));
            out.push(
                self.send(attempt, Some(to), body, key, None)
                    .map_err(|error| {
                        err(&format!(
                            "broadcast stopped after {} deliveries: {error}",
                            out.len()
                        ))
                    })?,
            );
        }
        Ok(out)
    }
    pub(crate) fn reply_to(
        &mut self,
        attempt: &AttemptId,
        message: u64,
        body: &str,
    ) -> io::Result<CommunicationEvent> {
        let event = self
            .journal
            .events()
            .iter()
            .find(|event| event.id == message)
            .ok_or_else(|| err(&format!("unknown message {message}")))?;
        let thread = match &event.payload {
            EventPayload::Question { thread, .. } => {
                thread.clone().unwrap_or_else(|| message.to_string())
            }
            EventPayload::Reply { thread, .. } => thread.clone(),
            _ => return Err(err(&format!("message {message} cannot be replied to"))),
        };
        let sender = self.sender(attempt)?;
        if sender != event.task && event.recipient.as_ref() != Some(&sender) {
            return Err(err("sender is not a thread participant"));
        }
        // The shell helper generates a new transport key for every invocation.
        // Anchor a reply to its message and content so a retry after a lost
        // response can recover the original ID even from a new attempt.
        let digest = crate::sha256::sha256_hex(body.as_bytes());
        let reply_key = RequestKey(format!("reply:{}:{message}:{digest}", sender.0));
        if let Some(reply) = self.journal.by_key(&reply_key) {
            return Ok(reply.clone());
        }
        // Older workers journaled the transport key and thread only. Recover
        // an identical reply to the original question from that prefix.
        if matches!(event.payload, EventPayload::Question { .. }) {
            if let Some(reply) = self.journal.events().iter().find(|reply| {
                reply.task == sender
                    && !reply.request_key.0.starts_with("reply:")
                    && matches!(&reply.payload, EventPayload::Reply { thread: t, body: b }
                        if t == &thread && b == body)
            }) {
                return Ok(reply.clone());
            }
        }
        self.reply(attempt, &thread, body, &reply_key.0)
    }

    pub fn reply(
        &mut self,
        attempt: &AttemptId,
        thread: &str,
        body: &str,
        key: &str,
    ) -> io::Result<CommunicationEvent> {
        let sender = self.sender(attempt)?;
        validate_body(body)?;
        let original = thread.parse::<u64>().ok();
        let messages: Vec<_> = self
            .journal
            .events()
            .iter()
            .filter(|e| {
                matches!(&e.payload,EventPayload::Question{thread:Some(t),..} if t==thread)
                    || (Some(e.id) == original
                        && matches!(e.payload, EventPayload::Question { thread: None, .. }))
                    || matches!(&e.payload,EventPayload::Reply{thread:t,..} if t==thread)
            })
            .collect();
        if messages.is_empty() {
            return Err(err("unknown thread"));
        }
        if !messages
            .iter()
            .any(|e| e.task == sender || e.recipient.as_ref() == Some(&sender))
        {
            return Err(err("sender is not a thread participant"));
        }
        if let Some(question) = messages.first().filter(|question| self.expired(question)) {
            return Err(err(&format!(
                "question deadline expired for question {}. Ask the sender to resend it, then use the new message ID from sh .swarm/inbox or raise the blocker with the operator",
                question.id
            )));
        }
        let participants: BTreeSet<_> = messages
            .iter()
            .flat_map(|e| [Some(&e.task), e.recipient.as_ref()])
            .flatten()
            .cloned()
            .collect();
        if !participants.contains(&sender) {
            return Err(err("sender is not a thread participant"));
        }
        if messages
            .iter()
            .filter(|e| matches!(e.payload, EventPayload::Reply { .. }))
            .count()
            >= MAX_THREAD_EXCHANGES * 2
        {
            return Err(err("thread exchange limit is 4"));
        }
        let recipient = participants.iter().find(|p| *p != &sender).cloned();
        self.journal.append(
            self.lineage.clone(),
            sender,
            attempt.clone(),
            recipient,
            RequestKey(key.into()),
            EventPayload::Reply {
                body: body.into(),
                thread: thread.into(),
            },
        )
    }
    pub fn acknowledge(
        &mut self,
        attempt: &AttemptId,
        event_id: u64,
        key: &str,
    ) -> io::Result<CommunicationEvent> {
        let sender = self.sender(attempt)?;
        let event = self
            .journal
            .events()
            .iter()
            .find(|e| e.id == event_id)
            .ok_or_else(|| err(&format!("unknown message {event_id}")))?;
        if !notify(self.journal.events(), event, &sender) {
            return Err(err(&format!(
                "message {event_id} belongs to another recipient"
            )));
        }
        self.journal.append(
            self.lineage.clone(),
            sender,
            attempt.clone(),
            None,
            RequestKey(key.into()),
            EventPayload::Acknowledgement { event_id },
        )
    }
    pub fn inbox(&self, attempt: &AttemptId, after: u64, limit: usize) -> io::Result<Page> {
        let sender = self.sender(attempt)?;
        let acked: BTreeSet<u64> = self
            .journal
            .events()
            .iter()
            .filter_map(|e| {
                if e.task == sender {
                    if let EventPayload::Acknowledgement { event_id } = e.payload {
                        Some(event_id)
                    } else {
                        None
                    }
                } else {
                    None
                }
            })
            .collect();
        let mut events = Vec::new();
        let mut bytes = 0;
        let cap = limit.min(MAX_PAGE_EVENTS);
        for e in self.journal.events().iter().filter(|e| {
            e.id > after
                && notify(self.journal.events(), e, &sender)
                && !acked.contains(&e.id)
                && (!matches!(e.payload, EventPayload::Question { .. }) || !self.expired(e))
        }) {
            let size = format!("{:?}", e).len();
            if events.len() >= cap || bytes + size > MAX_PAGE_BYTES {
                break;
            }
            bytes += size;
            events.push(e.clone());
        }
        let next_after = events.last().map(|e| e.id);
        Ok(Page { events, next_after })
    }

    pub(crate) fn expired_questions(
        &self,
        attempt: &AttemptId,
        seen: &BTreeSet<u64>,
        limit: usize,
    ) -> io::Result<Vec<u64>> {
        let sender = self.sender(attempt)?;
        let events = self.journal.events();
        let answered = answers(events);
        Ok(events
            .iter()
            .filter_map(|event| {
                if event.task != sender || !self.expired(event) || seen.contains(&event.id) {
                    return None;
                }
                unanswered(event, &answered).then_some(event.id)
            })
            .take(limit)
            .collect())
    }
    fn send(
        &mut self,
        attempt: &AttemptId,
        to: Option<StableTaskId>,
        body: &str,
        key: RequestKey,
        thread: Option<String>,
    ) -> io::Result<CommunicationEvent> {
        let sender = self.sender(attempt)?;
        validate_body(body)?;
        if let Some(ref target) = to {
            let task = self.require_task(target)?;
            if task.finished {
                return Err(err("destination task is finished"));
            }
        }
        if let Some(target) = to.as_ref().filter(|_| self.journal.by_key(&key).is_none()) {
            let answered = answers(self.journal.events());
            let open = self
                .journal
                .events()
                .iter()
                .filter(|e| {
                    e.recipient.as_ref() == Some(target)
                        && unanswered(e, &answered)
                        && !self.expired(e)
                })
                .take(MAX_OPEN_QUESTIONS)
                .count();
            if open >= MAX_OPEN_QUESTIONS {
                return Err(err("open question limit is 3 per task"));
            }
        }
        self.journal.append(
            self.lineage.clone(),
            sender,
            attempt.clone(),
            to,
            key,
            EventPayload::Question {
                body: body.into(),
                thread,
            },
        )
    }
    fn sender(&self, attempt: &AttemptId) -> io::Result<StableTaskId> {
        let id = self
            .bindings
            .get(attempt)
            .ok_or_else(|| err("stale or unknown attempt"))?;
        if self.tasks.get(id).is_none_or(|t| t.finished) {
            return Err(err("attempt task is finished"));
        }
        Ok(id.clone())
    }
    fn require_task(&self, id: &StableTaskId) -> io::Result<&Task> {
        self.tasks
            .get(id)
            .ok_or_else(|| err("unknown destination task"))
    }
    fn expired(&self, event: &CommunicationEvent) -> bool {
        (self.now)().saturating_sub(event.timestamp_ms) >= QUESTION_TTL.as_millis()
    }
}

fn answers(events: &[CommunicationEvent]) -> BTreeSet<(&StableTaskId, &str)> {
    events
        .iter()
        .filter_map(|event| match &event.payload {
            EventPayload::Reply { thread, .. } => Some((&event.task, thread.as_str())),
            _ => None,
        })
        .collect()
}

fn unanswered(event: &CommunicationEvent, answers: &BTreeSet<(&StableTaskId, &str)>) -> bool {
    let (EventPayload::Question { thread, .. }, Some(target)) = (&event.payload, &event.recipient)
    else {
        return false;
    };
    let id = event.id.to_string();
    !answers.contains(&(target, thread.as_deref().unwrap_or(&id)))
}

// Older journals can contain acknowledgements of the author's own agreement
// updates. Keep their audience valid for replay but suppress new notifications.
fn notify(events: &[CommunicationEvent], event: &CommunicationEvent, task: &StableTaskId) -> bool {
    !(event.task == *task && matches!(event.payload, EventPayload::Agreement { .. }))
        && addressed_to(events, event, task)
}

pub(crate) fn addressed_to(
    events: &[CommunicationEvent],
    event: &CommunicationEvent,
    task: &StableTaskId,
) -> bool {
    event.recipient.as_ref() == Some(task) || super::agreement::addressed_to(events, event, task)
}

fn validate_body(body: &str) -> io::Result<()> {
    if body.chars().count() > MAX_BODY_CHARS {
        Err(err("body exceeds 2000 character limit"))
    } else {
        Ok(())
    }
}
fn err(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}
