use std::{
    fs,
    os::unix::fs::symlink,
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};
use swarm_queue::communication::{
    AttemptId, CommunicationJournal, EventPayload, RequestKey, StableTaskId,
};

struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let p = std::env::temp_dir().join(format!(
            "swarm-communication-{}-{}-{}",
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
fn append(
    j: &mut CommunicationJournal,
    body: &str,
    key: &str,
) -> swarm_queue::communication::CommunicationEvent {
    j.append(
        "lineage",
        StableTaskId("task-a".into()),
        AttemptId("attempt-1".into()),
        None,
        RequestKey(key.into()),
        EventPayload::Question {
            body: body.into(),
            thread: Some("thread\n\u{1}".into()),
        },
    )
    .unwrap()
}

#[test]
fn journal_replays_committed_events() {
    let t = Temp::new();
    let run = t.0.join("run");
    let mut j = CommunicationJournal::open(&run).unwrap();
    fs::write(run.join("communication/journal/.tmp-abandoned"), b"partial").unwrap();
    let first = append(&mut j, "which field?", "request-1");
    assert_eq!(first.id, 1);
    assert_eq!(append(&mut j, "which field?", "request-1"), first);
    let decision = j
        .append(
            "lineage",
            StableTaskId("task-a".into()),
            AttemptId("attempt-1".into()),
            None,
            RequestKey("decision-1".into()),
            EventPayload::Decision {
                accepted: true,
                reason: "safe\nchoice".into(),
            },
        )
        .unwrap();
    assert_eq!(decision.id, 2);
    drop(j);
    let j = CommunicationJournal::open(&run).unwrap();
    assert_eq!(j.events().len(), 2);
    assert_eq!(j.next_id(), 3);
    assert_eq!(j.recorded_decisions().len(), 1);
    assert!(
        j.events()[0].payload
            == EventPayload::Question {
                body: "which field?".into(),
                thread: Some("thread\n\u{1}".into())
            }
    );
    let mut j = CommunicationJournal::open(&run).unwrap();
    assert!(j
        .append(
            "lineage",
            StableTaskId("task-a".into()),
            AttemptId("attempt-1".into()),
            None,
            RequestKey("request-1".into()),
            EventPayload::Question {
                body: "changed".into(),
                thread: None
            }
        )
        .is_err());
}

#[test]
fn journal_rejects_corrupt_or_unsafe_records() {
    let t = Temp::new();
    let run = t.0.join("run");
    let dir = run.join("communication/journal");
    let j = CommunicationJournal::open(&run).unwrap();
    drop(j);
    fs::write(dir.join("00000000000000000001.json"), [0xff, 0xfe]).unwrap();
    let e = CommunicationJournal::open(&run).unwrap_err();
    assert!(e.to_string().contains("00000000000000000001.json"));
    assert!(e.to_string().contains("UTF-8"));
    fs::remove_file(dir.join("00000000000000000001.json")).unwrap();
    let outside = t.0.join("outside");
    fs::write(&outside, b"{}").unwrap();
    symlink(&outside, dir.join("00000000000000000001.json")).unwrap();
    let e = CommunicationJournal::open(&run).unwrap_err();
    assert!(e.to_string().contains("regular file"));
    fs::remove_file(dir.join("00000000000000000001.json")).unwrap();
    fs::write(dir.join("00000000000000000002.json"), b"{}").unwrap();
    let e = CommunicationJournal::open(&run).unwrap_err();
    assert!(e.to_string().contains("gap"));
}
