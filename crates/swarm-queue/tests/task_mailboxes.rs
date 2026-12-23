use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};
use swarm_queue::communication::{
    mailbox::{Mailbox, Task},
    AttemptId, CommunicationJournal, EventPayload, StableTaskId,
};

struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let p = std::env::temp_dir().join(format!(
            "mailbox-{}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&p).unwrap();
        Self(p)
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn task(id: &str, name: &str) -> Task {
    Task {
        id: StableTaskId(id.into()),
        name: name.into(),
        finished: false,
    }
}

#[test]
fn threads_follow_tasks_across_attempts() {
    let tmp = Temp::new();
    let run = tmp.0.join("run");
    let journal = CommunicationJournal::open(&run).unwrap();
    let mut m = Mailbox::with_clock(
        journal,
        "lineage",
        vec![task("a", "frontend"), task("b", "backend")],
        || 1000,
    );
    let old = AttemptId("a1".into());
    let backend = AttemptId("b1".into());
    m.bind(&StableTaskId("a".into()), old.clone()).unwrap();
    m.bind(&StableTaskId("b".into()), backend.clone()).unwrap();
    let q = m.ask(&old, "backend", "which field?", "q1").unwrap();
    assert_eq!(m.inbox(&backend, 0, 10).unwrap().events, vec![q.clone()]);
    assert_eq!(m.inbox(&backend, 0, 10).unwrap().events, vec![q.clone()]);
    m.acknowledge(&backend, q.id, "ack1").unwrap();
    assert!(m.inbox(&backend, 0, 10).unwrap().events.is_empty());
    m.unbind(&old);
    let next = AttemptId("a2".into());
    m.bind(&StableTaskId("a".into()), next.clone()).unwrap();
    assert!(m.ask(&old, "backend", "spoof", "bad").is_err());
    assert!(m.reply(&backend, "thread-1", "answer", "r1").is_err());
    drop(m);
    let mut replay = Mailbox::new(
        CommunicationJournal::open(&run).unwrap(),
        "lineage",
        vec![task("a", "frontend"), task("b", "backend")],
    );
    replay
        .bind(&StableTaskId("b".into()), AttemptId("b2".into()))
        .unwrap();
    assert!(replay
        .inbox(&AttemptId("b2".into()), 0, 10)
        .unwrap()
        .events
        .is_empty());
}

#[test]
fn routing_rejects_spoofing_and_limits() {
    let tmp = Temp::new();
    let run = tmp.0.join("run");
    let mut m = Mailbox::with_clock(
        CommunicationJournal::open(&run).unwrap(),
        "lineage",
        vec![task("a", "alpha"), task("b", "beta"), task("c", "beta")],
        || 1000,
    );
    let a = AttemptId("a1".into());
    let b = AttemptId("b1".into());
    m.bind(&StableTaskId("a".into()), a.clone()).unwrap();
    m.bind(&StableTaskId("b".into()), b.clone()).unwrap();
    assert!(m
        .ask(&a, "beta", "x", "x")
        .unwrap_err()
        .to_string()
        .contains("ambiguous"));
    assert!(m.ask(&AttemptId("stale".into()), "b", "x", "x").is_err());
    let q = m.ask(&a, "b", "x", "q").unwrap();
    assert!(m.acknowledge(&a, q.id, "wrong-ack").is_err());
    assert!(m
        .ask(&a, "b", &"x".repeat(2001), "too-long")
        .unwrap_err()
        .to_string()
        .contains("2000"));
    m.set_finished(&StableTaskId("b".into()), true).unwrap();
    assert!(m
        .ask(&a, "b", "x", "finished")
        .unwrap_err()
        .to_string()
        .contains("finished"));
    assert!(matches!(q.payload, EventPayload::Question { .. }));
}
