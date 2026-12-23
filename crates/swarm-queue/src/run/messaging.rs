use std::collections::{BTreeSet, HashMap};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::assist::{clean_note, read_run_notes, run_notes_path, untrusted_block};
use crate::communication::agreement::{Agreement, AgreementRegistry};
use crate::communication::mailbox::{Mailbox, Task};
use crate::communication::transport::{self, WorkerRequest};
use crate::communication::{
    AttemptId, CommunicationEvent, CommunicationJournal, EventPayload, StableTaskId,
};
use crate::contract::WorkerSchema;
use crate::lifecycle::{write_atomic, ResumeMail};

pub(super) struct WorkerMailbox<'a> {
    run: &'a Mutex<RunMailbox>,
    pub task: StableTaskId,
    pub attempt: AttemptId,
    pub startup: String,
}

impl WorkerMailbox<'_> {
    pub fn next_unread(&self, after: u64) -> Option<u64> {
        self.run
            .lock()
            .unwrap()
            .mailbox
            .inbox(&self.attempt, after, 1)
            .ok()?
            .next_after
    }

    pub fn poll(&self, tree: &Path, seen: &mut BTreeSet<String>) -> io::Result<()> {
        for request in transport::poll_requests(tree, &self.task.0, &self.attempt.0, seen)? {
            self.run.lock().unwrap().handle(tree, &request);
        }
        Ok(())
    }
}

impl Drop for WorkerMailbox<'_> {
    fn drop(&mut self) {
        let mut run = self.run.lock().unwrap();
        run.active.remove(&self.attempt);
        run.mailbox.unbind(&self.attempt);
    }
}

#[derive(Default)]
struct Attempt {
    after: u64,
    expired: BTreeSet<u64>,
}

impl Attempt {
    fn checkpoint(&mut self, mailbox: &Mailbox, id: &AttemptId) -> io::Result<String> {
        let page = mailbox.inbox(id, self.after, 4)?;
        let expired = mailbox.expired_questions(id, &self.expired, 4)?;
        if let Some(after) = page.next_after {
            self.after = after;
        }
        self.expired.extend(&expired);
        Ok(render_delivery(&page.events, &expired))
    }
}

pub(super) struct RunMailbox {
    mailbox: Mailbox,
    lineage: String,
    run_dir: PathBuf,
    active: HashMap<AttemptId, Attempt>,
    next_attempt: u64,
}

// Logical task positions are retained by resume, including completed tasks
// and follow-ups. The checkout and environment slot can change independently.
fn task_id(index: usize) -> StableTaskId {
    StableTaskId(format!("agent-{}", index + 1))
}

fn task(index: usize, name: &str) -> Task {
    Task {
        id: task_id(index),
        name: name.into(),
        finished: false,
    }
}

impl RunMailbox {
    pub fn open(
        run_dir: &Path,
        run_id: &str,
        names: &[String],
        completed: &[bool],
        resume: Option<ResumeMail>,
    ) -> io::Result<Self> {
        let (lineage, next_attempt, journal) = match resume {
            Some(resume) => (resume.lineage, resume.generation, resume.journal),
            None => (run_id.to_owned(), 0, None),
        };
        let journal = match journal {
            Some(journal) => journal.copy_to(run_dir)?,
            None => CommunicationJournal::open(run_dir)?,
        };
        write_atomic(&run_dir.join("communication/lineage"), lineage.as_bytes())?;
        save_generation(run_dir, next_attempt)?;
        let tasks = names
            .iter()
            .enumerate()
            .map(|(i, name)| Task {
                finished: completed[i],
                ..task(i, name)
            })
            .collect();
        let this = Self {
            mailbox: Mailbox::new(journal, lineage.clone(), tasks),
            lineage,
            run_dir: run_dir.to_owned(),
            active: HashMap::new(),
            next_attempt,
        };
        this.agreements()?;
        Ok(this)
    }

    pub fn add_task(&mut self, index: usize, name: &str) {
        self.mailbox.register_task(task(index, name));
    }

    pub fn start(run: &Mutex<Self>, index: usize) -> io::Result<WorkerMailbox<'_>> {
        let mut this = run.lock().unwrap();
        let task = task_id(index);
        let contracts = this.contract_status(&task)?;
        let generation = this
            .next_attempt
            .checked_add(1)
            .ok_or_else(|| invalid("worker mail attempt generation overflow"))?;
        save_generation(&this.run_dir, generation)?;
        this.next_attempt = generation;
        let attempt = AttemptId(format!("{}-attempt-g-{generation}", task.0));
        this.mailbox.bind_worker(&task, attempt.clone());
        // Startup is a preview. Only an explicit acknowledgement suppresses
        // a delivery across attempts.
        let delivery = match Attempt::default().checkpoint(&this.mailbox, &attempt) {
            Ok(delivery) => delivery,
            Err(error) => {
                this.mailbox.unbind(&attempt);
                return Err(error);
            }
        };
        this.active.insert(attempt.clone(), Attempt::default());
        let roster = this.roster(Some(8));
        Ok(WorkerMailbox {
            run,
            task,
            attempt,
            startup: format!(
                "\nTask roster (use sh .swarm/agents for the full list)\n{roster}{contracts}{delivery}"
            ),
        })
    }

    pub fn finish(&mut self, index: usize) {
        let _ = self.mailbox.set_finished(&task_id(index), true);
    }

    fn handle(&mut self, tree: &Path, request: &WorkerRequest) {
        let result = self.answer(tree, request);
        if let Err(error) = transport::respond(tree, request, result) {
            eprintln!("swarm: {} mailbox response: {error}", request.task);
        }
    }

    fn roster(&self, limit: Option<usize>) -> String {
        let mut text = String::new();
        for (index, task) in self.mailbox.roster().into_iter().enumerate() {
            if limit == Some(index) {
                break;
            }
            let status = if task.finished { " (finished)" } else { "" };
            let line = format!("{}\t{}{status}\n", task.id.0, clean_note(&task.name));
            if text.len() + line.len() > 64 * 1024 {
                text.push_str("Task roster exceeds the 64 KiB display limit. You can still ask by task name.\n");
                break;
            }
            text.push_str(&line);
        }
        text
    }

    fn agreements(&self) -> io::Result<AgreementRegistry<&CommunicationJournal>> {
        AgreementRegistry::new(self.mailbox.journal(), &self.lineage, [])
    }

    fn contract_status(&self, task: &StableTaskId) -> io::Result<String> {
        let registry = self.agreements()?;
        let lines: Vec<_> = registry
            .agreements()
            .filter(|a| a.owner == *task || a.consumers.contains(task))
            .take(16)
            .map(|a| contract_status_line(a, task))
            .collect();
        Ok(if lines.is_empty() {
            String::new()
        } else {
            format!(
                "Current interface agreements (use sh .swarm/contract show <name> for fields)\n{}",
                untrusted_block(&lines)
            )
        })
    }

    pub fn plan_decision(
        &mut self,
        requester: usize,
        attempt: &AttemptId,
        recipients: &BTreeSet<usize>,
        payload: EventPayload,
    ) -> io::Result<()> {
        for &recipient in recipients {
            self.mailbox.journal_mut().append(
                &self.lineage,
                task_id(requester),
                attempt.clone(),
                Some(task_id(recipient)),
                crate::communication::RequestKey(format!("plan-{}-{recipient}", attempt.0)),
                payload.clone(),
            )?;
        }
        Ok(())
    }

    pub fn unresolved_plans(&self) -> Vec<String> {
        let mut latest = std::collections::BTreeMap::new();
        for event in self.mailbox.journal().events() {
            if event.recipient.as_ref() != Some(&event.task) {
                continue;
            }
            if let EventPayload::PlanDecision {
                action,
                revision,
                reason,
                required: true,
            } = &event.payload
            {
                if matches!(action.as_str(), "reject" | "defer") {
                    latest.insert(
                        &event.task,
                        format!("{} plan revision {revision}: {reason}", event.task.0),
                    );
                } else {
                    latest.remove(&event.task);
                }
            }
        }
        latest.into_values().collect()
    }

    pub fn has_contract_dispute(&self, index: usize) -> io::Result<bool> {
        let task = task_id(index);
        let registry = self.agreements()?;
        let disputed = registry.agreements().any(|agreement| {
            (agreement.owner == task || agreement.consumers.contains(&task))
                && agreement
                    .revisions
                    .last()
                    .is_some_and(|revision| !revision.agreed && !revision.rejections.is_empty())
        });
        Ok(disputed)
    }

    pub fn contract_review(&self) -> io::Result<Vec<String>> {
        let registry = self.agreements()?;
        let roster = self.mailbox.roster();
        Ok(registry
            .agreements()
            .filter_map(|agreement| {
                let revision = agreement.revisions.last()?;
                if revision.agreed {
                    return None;
                }
                let missing: Vec<_> = agreement
                    .consumers
                    .difference(&revision.acknowledgements)
                    .map(|task| {
                        let name = roster
                            .iter()
                            .find(|entry| entry.id == *task)
                            .map_or(task.0.as_str(), |entry| entry.name.as_str());
                        let status = if let Some(reason) = revision.rejections.get(task) {
                            format!("rejected ({})", display_text(reason))
                        } else if roster
                            .iter()
                            .any(|entry| entry.id == *task && entry.finished)
                        {
                            "closed without acceptance".into()
                        } else {
                            "did not accept".into()
                        };
                        format!("{} {status}", display_text(name))
                    })
                    .collect();
                Some(format!(
                    "{} revision {} (last agreed {}) requires review: {}",
                    display_text(&agreement.name),
                    revision.version,
                    agreement.agreed_version,
                    missing.join(", ")
                ))
            })
            .collect())
    }

    fn answer(&mut self, tree: &Path, request: &WorkerRequest) -> io::Result<String> {
        let id = AttemptId(request.attempt.clone());
        let attempt = self
            .active
            .get_mut(&id)
            .ok_or_else(|| invalid("worker message attempt is no longer active"))?;
        let words: Vec<&str> = request.body.splitn(6, '\0').collect();
        let key = format!("{}-{}", id.0, request.key);
        let event = match words.as_slice() {
            ["agents"] => return Ok(self.roster(None)),
            ["broadcast", body] => {
                let events = self.mailbox.broadcast(&id, body, &key)?;
                let ids = events.iter().map(|e| e.id.to_string()).collect::<Vec<_>>();
                return Ok(format!(
                    "Broadcast to {} tasks. Message IDs [{}]\n",
                    ids.len(),
                    ids.join(", ")
                ));
            }
            ["ask", target, body] => self
                .mailbox
                .ask(&id, target, body, &key)
                .map_err(|error| invalid(&format!("ask {target:?}: {error}")))?,
            ["reply", message, body] => self.mailbox.reply_to(&id, message_id(message)?, body)?,
            ["ack", message] => self.mailbox.acknowledge(&id, message_id(message)?, &key)?,
            ["inbox"] => {
                let page = self.mailbox.inbox(&id, 0, 100)?;
                let expired = self.mailbox.expired_questions(&id, &BTreeSet::new(), 4)?;
                let mut text = self.contract_status(&StableTaskId(request.task.clone()))?;
                text.push_str(&render_delivery(&page.events, &expired));
                return Ok(text);
            }
            ["checkpoint"] => return attempt.checkpoint(&self.mailbox, &id),
            ["contract", command @ ..] => {
                let task = StableTaskId(request.task.clone());
                return self.contract(tree, &id, task, command, &key);
            }
            ["note", body] => {
                let note = clean_note(body);
                if note.is_empty() {
                    return Err(invalid("note requires a one-line fact"));
                }
                let path = run_notes_path(&self.run_dir);
                let mut file = crate::worker_git::append_no_follow(&path)?;
                if file.metadata()?.len() + note.len() as u64 + 98
                    > crate::communication::journal::MAX_RUN_BYTES as u64
                {
                    return Err(invalid("notes exceed the 8388608 byte run limit"));
                }
                writeln!(file, "{}\t{note}", request.task)?;
                return Ok("Noted. Other agents will see it.\n".into());
            }
            ["notes"] => {
                let mut lines: Vec<_> = read_run_notes(&self.run_dir)
                    .into_iter()
                    .rev()
                    .take(25)
                    .map(|(agent, note)| format!("- {note} ({agent})"))
                    .collect();
                if lines.is_empty() {
                    return Ok("No notes yet.\n".into());
                }
                lines.reverse();
                return Ok(untrusted_block(&lines));
            }
            _ => return Err(invalid("invalid worker message command or arguments")),
        };
        Ok(format!("{}\n", event.id))
    }

    fn contract(
        &mut self,
        tree: &Path,
        attempt: &AttemptId,
        task: StableTaskId,
        command: &[&str],
        key: &str,
    ) -> io::Result<String> {
        let [action, name, args @ ..] = command else {
            return Err(invalid("contract requires an action and name"));
        };
        let result = (|| {
            if *action == "show" && args.is_empty() {
                let registry = self.agreements()?;
                let agreement = registry
                    .inspect(name)
                    .filter(|a| a.owner == task || a.consumers.contains(&task))
                    .ok_or_else(|| invalid("no agreement for this task"))?;
                return Ok(render_contract(agreement, &task));
            }
            let roster = self.mailbox.roster();
            let proposal = if let ("propose", [path]) = (*action, args) {
                let schema = WorkerSchema::read(tree, path)?;
                let mut consumers = BTreeSet::new();
                for target in &schema.consumers {
                    let id = self
                        .mailbox
                        .resolve(target)
                        .map_err(|e| invalid(&format!("consumer {target:?}: {e}")))?;
                    if !consumers.insert(id) {
                        return Err(invalid(&format!("duplicate consumer {target:?}")));
                    }
                }
                Some((schema, consumers))
            } else {
                None
            };
            let mut registry = AgreementRegistry::new(
                self.mailbox.journal_mut(),
                &self.lineage,
                roster.iter().map(|entry| entry.id.clone()),
            )?;
            registry.bind(task.clone(), attempt.clone())?;
            if let Some((schema, consumers)) = proposal {
                if let Some(supersedes) = schema.supersedes {
                    let current = registry.inspect(name).and_then(|a| a.revisions.last());
                    if current.is_none_or(|r| r.version != supersedes) {
                        return Err(invalid(&format!(
                            "supersedes revision {supersedes} is stale or unknown"
                        )));
                    }
                    registry.supersede(
                        attempt,
                        task.clone(),
                        name,
                        consumers,
                        schema.base_version,
                        schema.fields,
                        key,
                    )?;
                } else {
                    registry.propose(
                        attempt,
                        task.clone(),
                        name,
                        consumers,
                        schema.base_version,
                        schema.fields,
                        key,
                    )?;
                }
                let agreement = registry.inspect(name).expect("proposal has been committed");
                let closed: Vec<_> = roster
                    .iter()
                    .filter(|entry| entry.finished && agreement.consumers.contains(&entry.id))
                    .map(|entry| entry.id.0.as_str())
                    .collect();
                let mut text = render_contract(agreement, &task);
                if !closed.is_empty() {
                    text.push_str(&format!("Consumers {} have already finished. Their tasks will stay closed. The revision requires review if they cannot accept it.\n", closed.join(", ")));
                }
                return Ok(text);
            }
            match (*action, args) {
                ("accept", [revision]) => registry.accept(
                    attempt,
                    task.clone(),
                    name,
                    contract_version(revision)?,
                    key,
                )?,
                ("reject", [revision, reason]) => registry.reject(
                    attempt,
                    task.clone(),
                    name,
                    contract_version(revision)?,
                    reason,
                    key,
                )?,
                _ => return Err(invalid("invalid contract action or arguments")),
            }
            Ok(render_contract(
                registry.inspect(name).expect("decision has been committed"),
                &task,
            ))
        })();
        result.map_err(|e| invalid(&format!("contract {action} {name:?}: {e}")))
    }
}

fn save_generation(run_dir: &Path, generation: u64) -> io::Result<()> {
    let path = run_dir.join("communication/generation");
    write_atomic(&path, format!("{generation}\n").as_bytes())
        .map_err(|error| io::Error::new(error.kind(), format!("{}: {error}", path.display())))
}

fn contract_version(text: &str) -> io::Result<u64> {
    text.parse::<u64>()
        .ok()
        .filter(|version| *version != 0)
        .ok_or_else(|| invalid(&format!("invalid contract revision {text:?}")))
}

fn display_text(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .replace("<<<", "[[[")
        .replace(">>>", "]]]")
}

fn contract_status_line(agreement: &Agreement, task: &StableTaskId) -> String {
    let revision = agreement
        .revisions
        .last()
        .expect("agreement has a revision");
    let action = if revision.agreed {
        "agreed"
    } else if !revision.rejections.is_empty() && agreement.owner == *task {
        "rejected. Owner action: resolve the disagreement and propose a revision"
    } else if !revision.rejections.is_empty() {
        "rejected. Review the reason with the owner"
    } else if revision.acknowledgements.contains(task) || agreement.owner == *task {
        "awaiting remaining consumer decisions"
    } else {
        "consumer action: accept or reject this exact revision"
    };
    format!(
        "{} revision {} {action} (last agreed {}, owner {})",
        display_text(&agreement.name),
        revision.version,
        agreement.agreed_version,
        agreement.owner.0
    )
}

fn render_contract(agreement: &Agreement, task: &StableTaskId) -> String {
    let revision = agreement
        .revisions
        .last()
        .expect("agreement has a revision");
    let mut lines = vec![contract_status_line(agreement, task)];
    lines.extend(
        revision
            .schema
            .iter()
            .map(|(field, ty)| format!("{}: {ty}", display_text(field))),
    );
    lines.extend(agreement.consumers.iter().map(|consumer| {
        if let Some(reason) = revision.rejections.get(consumer) {
            format!("{} rejected: {}", consumer.0, display_text(reason))
        } else if revision.acknowledgements.contains(consumer) {
            format!("{} accepted", consumer.0)
        } else {
            format!("{} has not accepted", consumer.0)
        }
    }));
    untrusted_block(&lines)
}

fn message_id(text: &str) -> io::Result<u64> {
    text.parse::<u64>()
        .ok()
        .filter(|id| *id != 0)
        .ok_or_else(|| {
            invalid(&format!(
                "invalid message ID {text:?}. Use the positive number at the start of the message in sh .swarm/inbox"
            ))
        })
}

fn invalid(text: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, text)
}

fn render_delivery(events: &[CommunicationEvent], expired: &[u64]) -> String {
    let mut text = render_mail(events);
    for id in expired {
        text.push_str(&format!(
            "Question {id} expired without a reply. If it still blocks you, raise it with the operator.\n"
        ));
    }
    text
}

fn render_mail(events: &[CommunicationEvent]) -> String {
    let lines: Vec<_> = events
        .iter()
        .filter_map(|event| {
            let (kind, body) = match &event.payload {
                EventPayload::Question { body, .. } => ("question", display_text(body)),
                EventPayload::Reply { body, .. } => ("reply", display_text(body)),
                EventPayload::PlanDecision {
                    action,
                    revision,
                    reason,
                    ..
                } => (
                    "plan decision",
                    format!("{action} at revision {revision}: {}", display_text(reason)),
                ),
                EventPayload::Agreement { .. } => (
                    "contract update",
                    display_text(&crate::communication::agreement::notification(
                        &event.payload,
                    )?),
                ),
                _ => return None,
            };
            Some(format!(
                "- {} {kind} from {}: {body}",
                event.id, event.task.0
            ))
        })
        .collect();
    if lines.is_empty() {
        String::new()
    } else {
        let mut text = format!("Unread task mail\n{}", untrusted_block(&lines));
        for event in events {
            if matches!(event.payload, EventPayload::Question { .. }) {
                text.push_str(&format!(
                    "Reply with sh .swarm/reply {} \"<answer>\"\n",
                    event.id
                ));
            }
        }
        text
    }
}
