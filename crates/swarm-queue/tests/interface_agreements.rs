use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};
use swarm_queue::communication::{
    AgreementRegistry, AttemptId, CommunicationJournal, StableTaskId,
};

struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let p = std::env::temp_dir().join(format!(
            "agreements-{}-{}-{}",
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
fn id(s: &str) -> StableTaskId {
    StableTaskId(s.into())
}
fn schema(ty: &str) -> BTreeMap<String, String> {
    BTreeMap::from([("user_id".into(), ty.into())])
}
fn registry(run: &PathBuf) -> AgreementRegistry {
    AgreementRegistry::new(
        CommunicationJournal::open(run).unwrap(),
        "lineage",
        [id("owner"), id("web"), id("mobile")],
    )
    .unwrap()
}

#[test]
fn all_consumers_accept_same_version() {
    let tmp = Temp::new();
    let run = tmp.0.join("run");
    let mut r = registry(&run);
    let owner = AttemptId("owner-1".into());
    let web = AttemptId("web-1".into());
    let mobile = AttemptId("mobile-1".into());
    r.bind(id("owner"), owner.clone()).unwrap();
    r.bind(id("web"), web.clone()).unwrap();
    r.bind(id("mobile"), mobile.clone()).unwrap();
    let consumers = BTreeSet::from([id("web"), id("mobile")]);
    assert_eq!(
        r.propose(
            &owner,
            id("owner"),
            "login-response",
            consumers,
            0,
            schema("string"),
            "p1"
        )
        .unwrap(),
        1
    );
    assert_eq!(r.inspect("login-response").unwrap().agreed_version, 0);
    r.accept(&web, id("web"), "login-response", 1, "a1")
        .unwrap();
    assert_eq!(r.inspect("login-response").unwrap().agreed_version, 0);
    r.accept(&mobile, id("mobile"), "login-response", 1, "a2")
        .unwrap();
    assert_eq!(r.inspect("login-response").unwrap().agreed_version, 1);
    drop(r);
    let replay = registry(&run);
    assert_eq!(replay.inspect("login-response").unwrap().agreed_version, 1);
}

#[test]
fn competing_changes_do_not_overwrite() {
    let tmp = Temp::new();
    let run = tmp.0.join("run");
    let mut r = registry(&run);
    let owner = AttemptId("owner-1".into());
    let web = AttemptId("web-1".into());
    r.bind(id("owner"), owner.clone()).unwrap();
    r.bind(id("web"), web.clone()).unwrap();
    let consumers = BTreeSet::from([id("web")]);
    r.propose(
        &owner,
        id("owner"),
        "login-response",
        consumers.clone(),
        0,
        schema("string"),
        "p1",
    )
    .unwrap();
    r.accept(&web, id("web"), "login-response", 1, "a1")
        .unwrap();
    r.propose(
        &owner,
        id("owner"),
        "login-response",
        consumers.clone(),
        1,
        schema("integer"),
        "p2",
    )
    .unwrap();
    assert!(r
        .propose(
            &owner,
            id("owner"),
            "login-response",
            consumers,
            1,
            schema("boolean"),
            "p3"
        )
        .is_err());
    let a = r.inspect("login-response").unwrap();
    assert_eq!(a.agreed_version, 1);
    assert_eq!(a.revisions[0].schema, schema("string"));
    assert_eq!(a.revisions[1].schema, schema("integer"));
}
