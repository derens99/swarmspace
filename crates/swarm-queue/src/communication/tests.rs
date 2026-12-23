use super::{
    mailbox::{Mailbox, Task, QUESTION_TTL},
    transport::{poll_requests, submit_request, MAX_REQUESTS_PER_POLL},
    AgreementRegistry, AttemptId, CommunicationJournal, StableTaskId,
};
use crate::worker_git;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

struct Temp(PathBuf);

impl Temp {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "swarm-mail-{}-{}-{:?}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            std::thread::current().id()
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn mailbox(&self) -> (Mailbox, AttemptId, AttemptId) {
        let tasks = ["a", "b"].map(|name| Task {
            id: StableTaskId(name.into()),
            name: name.into(),
            finished: false,
        });
        let mut mail = Mailbox::new(
            CommunicationJournal::open(&self.0).unwrap(),
            "run",
            tasks.to_vec(),
        );
        let [a, b] = tasks.map(|task| {
            let attempt = AttemptId(format!("{}1", task.name));
            mail.bind(&task.id, attempt.clone()).unwrap();
            attempt
        });
        (mail, a, b)
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn autonomy_mail_ambiguous_sender_guides_helper_to_question_id() {
    for target in ["backend", "agent-1"] {
        let error = super::transport::worker_command(&["b", "b1", "reply", target, "answer"])
            .unwrap_err()
            .to_string();
        assert!(error.contains(target));
        assert!(error.contains("multiple questions"));
        assert!(error.contains("sh .swarm/inbox"));
        assert!(error.contains("sh .swarm/reply <message-id>"));
    }
}

#[test]
fn autonomy_mail_numeric_reply_selects_one_question_and_deduplicates() {
    let temp = Temp::new();
    let (mut mail, a, b) = temp.mailbox();
    let first = mail.ask(&a, "b", "one", "q1").unwrap();
    let second = mail.ask(&a, "b", "two", "q2").unwrap();
    let reply = mail.reply_to(&b, second.id, "answer").unwrap();
    assert_eq!(mail.reply_to(&b, second.id, "answer").unwrap(), reply);
    assert_eq!(mail.inbox(&a, 0, 10).unwrap().events, vec![reply.clone()]);
    assert_ne!(mail.reply_to(&b, first.id, "answer").unwrap().id, reply.id);
}

#[test]
fn autonomy_mail_expired_question_requires_new_id() {
    let temp = Temp::new();
    let (mut mail, a, b) = temp.mailbox();
    let question = mail.ask(&a, "b", "one", "q1").unwrap();
    let tasks = mail.roster();
    drop(mail);
    let now = question.timestamp_ms + QUESTION_TTL.as_millis();
    let mut mail = Mailbox::with_clock(
        CommunicationJournal::open(&temp.0).unwrap(),
        "run",
        tasks,
        move || now,
    );
    mail.bind(&StableTaskId("b".into()), b.clone()).unwrap();
    let error = mail
        .reply_to(&b, question.id, "answer")
        .unwrap_err()
        .to_string();
    assert!(error.contains(&format!("expired for question {}", question.id)));
    assert!(error.contains("new message ID"));
    assert_eq!(mail.journal().events().len(), 1);
}

#[test]
fn p2_features_broadcast_tracks_recipients_across_retries() {
    let temp = Temp::new();
    let (mut mail, a, b) = temp.mailbox();
    mail.register_task(Task {
        id: StableTaskId("c".into()),
        name: "c".into(),
        finished: false,
    });
    let sent = mail.broadcast(&a, "shared question", "batch").unwrap();
    assert_eq!(sent.len(), 2);
    assert!(mail.inbox(&a, 0, 10).unwrap().events.is_empty());
    assert_eq!(mail.inbox(&b, 0, 10).unwrap().events.len(), 1);
    mail.set_finished(&StableTaskId("b".into()), true).unwrap();
    let retried = mail.broadcast(&a, "shared question", "batch").unwrap();
    assert_eq!(retried.len(), 1);
    assert_eq!(retried[0].id, sent[1].id);
    assert!(mail.broadcast(&a, "changed", "batch").is_err());
}

#[test]
fn p2_features_broadcast_respects_capacity_and_fan_out() {
    let temp = Temp::new();
    let (mut mail, a, b) = temp.mailbox();
    let question = mail.broadcast(&a, "question", "batch").unwrap();
    mail.ask(&a, "b", "two", "q2").unwrap();
    mail.ask(&a, "b", "three", "q3").unwrap();
    assert_eq!(mail.broadcast(&a, "question", "batch").unwrap(), question);
    assert!(mail.broadcast(&a, "four", "next").is_err());
    mail.reply_to(&b, question[0].id, "answer").unwrap();
    for index in 0..super::mailbox::MAX_BROADCAST_RECIPIENTS {
        let name = format!("other-{index}");
        mail.register_task(Task {
            id: StableTaskId(name.clone()),
            name,
            finished: false,
        });
    }
    assert!(mail
        .broadcast(&a, "four", "next")
        .unwrap_err()
        .to_string()
        .contains("fan-out"));
    mail.ask(&a, "b", "four", "q4").unwrap();
}

#[test]
fn p1_mail_bad_requests_do_not_discard_neighbors() {
    let temp = Temp::new();
    let tree = &temp.0;
    submit_request(tree, "a", "a1", "a", "first").unwrap();
    submit_request(tree, "b", "a1", "c", "spoof").unwrap();
    submit_request(tree, "a", "a1", "d", "last").unwrap();
    let root = worker_git::open_tree(tree).unwrap();
    let base = ".swarm/messages/a1/b";
    root.write(format!("{base}.request"), b"bad", false)
        .unwrap();
    root.create_new(format!("{base}.ready")).unwrap();
    let mut seen = BTreeSet::new();
    let batch = poll_requests(tree, "a", "a1", &mut seen).unwrap();
    assert_eq!(
        batch.iter().map(|r| r.body.as_str()).collect::<Vec<_>>(),
        ["first", "last"]
    );
    assert!(root.is_file(format!("{base}.answered")));
    assert!(root
        .read(format!("{base}.response"), 1024)
        .unwrap()
        .starts_with(b"error\n"));
    assert!(poll_requests(tree, "a", "a1", &mut seen)
        .unwrap()
        .is_empty());
}

#[test]
fn p1_mail_missing_payloads_cannot_starve_later_polls() {
    let temp = Temp::new();
    submit_request(&temp.0, "a", "a1", "z", "last").unwrap();
    let root = worker_git::open_tree(&temp.0).unwrap();
    for i in 0..MAX_REQUESTS_PER_POLL {
        root.create_new(format!(".swarm/messages/a1/{i}.ready"))
            .unwrap();
    }
    let mut seen = BTreeSet::new();
    assert!(poll_requests(&temp.0, "a", "a1", &mut seen)
        .unwrap()
        .is_empty());
    assert_eq!(
        poll_requests(&temp.0, "a", "a1", &mut seen).unwrap()[0].key,
        "z"
    );
}

#[test]
fn p1_mail_only_recipient_answers_free_capacity() {
    let temp = Temp::new();
    let (mut mail, a, b) = temp.mailbox();
    let first = mail.ask(&a, "b", "one", "q1").unwrap();
    let second = mail.ask(&a, "b", "two", "q2").unwrap();
    mail.ask(&a, "b", "three", "q3").unwrap();
    mail.acknowledge(&b, first.id, "ack").unwrap();
    mail.reply_to(&a, first.id, "clarification").unwrap();
    assert!(mail.ask(&a, "b", "four", "q4").is_err());
    mail.reply_to(&b, second.id, "answer").unwrap();
    mail.ask(&a, "b", "four", "q4").unwrap();
    assert!(mail.ask(&a, "b", "five", "q5").is_err());
}

#[test]
fn p1_mail_reply_remains_unread_after_question_expiry() {
    let temp = Temp::new();
    let (mut mail, a, b) = temp.mailbox();
    let q = mail.ask(&a, "b", "question", "q").unwrap();
    let reply = mail.reply_to(&b, q.id, "answer").unwrap();
    let tasks = mail.roster();
    drop(mail);
    let now = reply.timestamp_ms + QUESTION_TTL.as_millis();
    let mut mail = Mailbox::with_clock(
        CommunicationJournal::open(&temp.0).unwrap(),
        "run",
        tasks,
        move || now,
    );
    mail.bind(&StableTaskId("a".into()), a.clone()).unwrap();
    mail.bind(&StableTaskId("b".into()), b.clone()).unwrap();
    assert!(mail.inbox(&b, 0, 10).unwrap().events.is_empty());
    assert!(mail
        .expired_questions(&a, &BTreeSet::new(), 10)
        .unwrap()
        .is_empty());
    let id = reply.id;
    assert_eq!(mail.inbox(&a, 0, 10).unwrap().events, vec![reply]);
    mail.acknowledge(&a, id, "ack").unwrap();
    assert!(mail.inbox(&a, 0, 10).unwrap().events.is_empty());
}

#[test]
fn p1_mail_agreements_notify_only_other_tasks() {
    let temp = Temp::new();
    let (mut mail, a, b) = temp.mailbox();
    let owner = StableTaskId("a".into());
    let consumer = StableTaskId("b".into());
    let mut registry =
        AgreementRegistry::new(mail.journal_mut(), "run", [owner.clone(), consumer.clone()])
            .unwrap();
    registry.bind(owner.clone(), a.clone()).unwrap();
    registry.bind(consumer.clone(), b.clone()).unwrap();
    let version = registry
        .propose(
            &a,
            owner,
            "api",
            BTreeSet::from([consumer.clone()]),
            0,
            BTreeMap::from([("id".into(), "integer".into())]),
            "proposal",
        )
        .unwrap();
    registry
        .reject(&b, consumer, "api", version, "use string", "reject")
        .unwrap();
    for (attempt, expected) in [(&a, "reject"), (&b, "proposal")] {
        let page = mail.inbox(attempt, 0, 10).unwrap();
        assert_eq!(page.events.len(), 1);
        assert_eq!(page.events[0].request_key.0, expected);
    }
}
