use std::{
    collections::BTreeSet,
    fs,
    os::unix::fs::symlink,
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};
use swarm_queue::communication::transport::{poll_requests, reset_attempt, submit_request};

struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let p = std::env::temp_dir().join(format!(
            "swarm-message-{}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&p).unwrap();
        fs::create_dir_all(p.join("tree")).unwrap();
        Self(p)
    }
    fn tree(&self) -> PathBuf {
        self.0.join("tree")
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn requests_are_bound_to_attempts() {
    let t = Temp::new();
    let tree = t.tree();
    submit_request(&tree, "task-a", "attempt-1", "key-1", "hello").unwrap();
    let mut seen = BTreeSet::new();
    let got = poll_requests(&tree, "task-a", "attempt-1", &mut seen).unwrap();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].body, "hello");
    assert!(
        poll_requests(&tree, "task-a", "attempt-2", &mut BTreeSet::new())
            .unwrap()
            .is_empty()
    );
    assert!(poll_requests(&tree, "task-b", "attempt-1", &mut BTreeSet::new()).is_err());
    reset_attempt(&tree, "attempt-1").unwrap();
    assert!(
        poll_requests(&tree, "task-a", "attempt-1", &mut BTreeSet::new())
            .unwrap()
            .is_empty()
    );
}

#[test]
fn malicious_requests_leave_peers_untouched() {
    let t = Temp::new();
    let tree = t.tree();
    let outside = t.0.join("peer");
    fs::write(&outside, b"safe").unwrap();
    submit_request(&tree, "task-a", "attempt-a", "a1", "one").unwrap();
    submit_request(&tree, "task-b", "attempt-b", "b1", "two").unwrap();
    assert!(submit_request(&tree, "../peer", "attempt-a", "x", "attack").is_err());
    let mut seen = BTreeSet::new();
    let _ = poll_requests(&tree, "task-a", "attempt-a", &mut seen).unwrap();
    assert_eq!(
        poll_requests(&tree, "task-a", "attempt-a", &mut seen)
            .unwrap()
            .len(),
        0
    );
    assert!(
        poll_requests(&tree, "task-b", "attempt-b", &mut BTreeSet::new())
            .unwrap()
            .iter()
            .any(|r| r.body == "two")
    );
    assert_eq!(fs::read(&outside).unwrap(), b"safe");
    // A symlinked channel ancestor is rejected without touching its target.
    fs::remove_dir_all(tree.join(".swarm/messages/attempt-a")).unwrap();
    fs::remove_dir_all(tree.join(".swarm/messages")).unwrap();
    fs::remove_dir(tree.join(".swarm")).unwrap();
    symlink(&t.0, tree.join(".swarm")).unwrap();
    assert!(submit_request(&tree, "task-a", "attempt-a", "again", "x").is_err());
    assert_eq!(fs::read(&outside).unwrap(), b"safe");
}
