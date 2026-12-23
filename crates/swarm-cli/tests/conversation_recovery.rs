use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use swarm_queue::communication::{
    transport, CommunicationEvent, CommunicationJournal, EventPayload,
};
use swarm_queue::process::git_command;

const RUNNER: &str = r#"
set -e
mkdir -p .swarm
cat > .swarm/test-prompt
sed '/^### SCRIPT$/,$d' .swarm/test-prompt > .swarm/test-preamble
if grep -Fxq '# What went wrong' .swarm/test-prompt; then export TEST_REPAIR=1; fi
sed -n '/^### SCRIPT$/,/^### END SCRIPT$/p' .swarm/test-prompt | sed '1d;$d' | sh -se
"#;

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "swarm-conversation-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        let fixture = Self(path.canonicalize().unwrap());
        fs::create_dir(fixture.0.join("repo")).unwrap();
        fixture.git(&["init", "-q", "-b", "main"]);
        fixture.git(&[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.test",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "base",
            "--allow-empty",
        ]);
        fixture.put("phase", "1");
        fixture.put("runner.sh", RUNNER);
        fixture
    }

    fn git(&self, args: &[&str]) -> String {
        let output = git_command(&self.0.join("repo"))
            .args(args)
            .output()
            .unwrap();
        pass(&output);
        String::from_utf8(output.stdout).unwrap()
    }

    fn put(&self, path: &str, body: &str) {
        fs::write(self.0.join(path), body).unwrap();
    }

    fn task(&self, name: &str, dependencies: &str, script: &str) {
        self.put(
            &format!("{name}.md"),
            &format!("---\nname: {name}\ndepends_on: [{dependencies}]\n---\n### SCRIPT\n{script}\n### END SCRIPT\n"),
        );
    }

    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_swarm"));
        command
            .current_dir(&self.0)
            .env("SWARM_HOME", self.0.join("home"))
            .env("TEST_STATE", &self.0)
            .env_remove("SWARM_WORKER_ID")
            .env_remove("SWARM_WORKER_INDEX")
            .env_remove("TEST_REPAIR");
        command
    }

    fn run(&self, gate: &str, flags: &[&str], tasks: &[&str]) -> Command {
        let mut command = self.command();
        command.args([
            "run",
            "repo",
            "integration/work",
            "run",
            gate,
            "--timeout",
            "20",
            "--no-slots",
            "--no-broker",
            "--no-governor",
        ]);
        command
            .args(flags)
            .args(tasks.iter().map(|name| format!("{name}.md")));
        command.args(["--", "sh"]).arg(self.0.join("runner.sh"));
        command
    }

    fn resume(&self, name: &str) -> Output {
        self.command().args(["resume", name]).output().unwrap()
    }

    fn journal(&self, run: &str) -> Vec<CommunicationEvent> {
        CommunicationJournal::open(self.0.join(run))
            .unwrap()
            .events()
            .to_vec()
    }

    fn wait_for(&self, path: &str, child: &mut Child) {
        let deadline = Instant::now() + Duration::from_secs(12);
        while !self.0.join(path).exists() {
            assert!(Instant::now() < deadline, "waiting for {path}");
            if let Some(status) = child.try_wait().unwrap() {
                use std::io::Read;
                let mut errors = String::new();
                child
                    .stderr
                    .take()
                    .unwrap()
                    .read_to_string(&mut errors)
                    .unwrap();
                let results =
                    fs::read_to_string(self.0.join("run/results.tsv")).unwrap_or_default();
                panic!("run exited with {status} waiting for {path}: {errors}\n{results}");
            }
            thread::sleep(Duration::from_millis(25));
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn pass(out: &Output) {
    assert!(out.status.success(), "{out:?}");
}

fn start(mut command: Command) -> Child {
    command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

fn interrupt(child: Child) {
    assert!(Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap()
        .success());
    let out = child.wait_with_output().unwrap();
    assert!(!out.status.success(), "{out:?}");
}

fn record(run: &Path, id: u64) -> PathBuf {
    run.join(format!("communication/journal/{id:020}.json"))
}

#[test]
fn resume_preserves_unanswered_questions() {
    let f = Fixture::new();
    f.task(
        "follow",
        "backend",
        r#"
sh .swarm/agents | grep -F 'frontend (finished)'
touch follow.txt
"#,
    );
    f.task(
        "frontend",
        "",
        r#"
test "$(cat "$TEST_STATE/phase")" = 1
sh .swarm/ask backend 'old question'
sh .swarm/ask agent-2 'already acknowledged'
sh .swarm/ask backend 'private pending question'
cp "$TEST_STATE/follow.md" .swarm/follow.md
sh .swarm/spawn .swarm/follow.md
touch frontend.txt
"#,
    );
    f.task(
        "backend",
        "frontend",
        r#"
phase=$(cat "$TEST_STATE/phase")
case "$phase" in
1)
    grep -F 'private pending question' .swarm/test-preamble
    sh .swarm/ack 2
    touch "$TEST_STATE/before-reply"
    sleep 30
    ;;
2)
    grep -F 'private pending question' .swarm/test-preamble
    if grep -E 'old question|already acknowledged' .swarm/test-preamble; then exit 9; fi
    if sh .swarm/reply 1 'too late' > .swarm/expired 2>&1; then exit 9; fi
    grep -F 'deadline expired' .swarm/expired
    sh .swarm/agents | grep -F 'frontend (finished)'
    sh .swarm/agents | grep -F follow
    if [ ! -f prerequisite.txt ]; then
        echo 'scratch code' > draft.txt
        mkdir -p .swarm/messages/retired
        echo 'private transport data' > .swarm/messages/retired/request
        sh .swarm/blocked-on prerequisite
        exit 0
    fi
    touch "$TEST_STATE/recovered-once"
    exit 1
    ;;
3)
    grep -F 'private pending question' .swarm/test-preamble
    if sh .swarm/blocked-on frontend > .swarm/second-requeue; then exit 9; fi
    grep -F 'already restarted once' .swarm/second-requeue
    sh .swarm/reply 3 'durable answer'
    touch backend.txt
    ;;
esac
"#,
    );
    f.task("prerequisite", "frontend", "touch prerequisite.txt");
    let mut child = start(f.run(
        "true",
        &[
            "--collaboration",
            "messages",
            "--jobs",
            "1",
            "--max-spawn",
            "1",
        ],
        &["frontend", "backend", "prerequisite"],
    ));
    f.wait_for("before-reply", &mut child);
    interrupt(child);
    let run = f.0.join("run");
    let expired = record(&run, 1);
    let text = fs::read_to_string(&expired).unwrap();
    let (_, value) = text.split_once("\"timestamp_ms\":\"").unwrap();
    let (timestamp, _) = value.split_once('"').unwrap();
    fs::write(
        &expired,
        text.replace(
            &format!("\"timestamp_ms\":\"{timestamp}\""),
            "\"timestamp_ms\":\"1\"",
        ),
    )
    .unwrap();
    let pending = record(&run, 3);
    let bytes = fs::read(&pending).unwrap();
    fs::write(&pending, "{bad data").unwrap();
    f.put("phase", "2");
    let refused = f.resume("run");
    assert!(!refused.status.success(), "{refused:?}");
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains(&*pending.to_string_lossy()),
        "{refused:?}"
    );
    assert!(!f.0.join("run-resume").exists());
    fs::write(&pending, &bytes).unwrap();
    let original = f.journal("run");
    assert_eq!(original.len(), 4);
    transport::submit_request(
        &run.join("agent-2/tree"),
        "agent-2",
        &original[3].attempt.0,
        "retired-reply",
        "reply\x003\x00late write from old checkout",
    )
    .unwrap();
    let retry = f.resume("run");
    assert!(!retry.status.success(), "{retry:?}");
    assert!(f.0.join("recovered-once").is_file(), "{retry:?}");
    let patch = fs::read_to_string(f.0.join("run-resume/agent-2/requeue.patch")).unwrap();
    assert!(patch.contains("scratch code"));
    assert!(!patch.contains(".swarm/messages"));
    assert!(!patch.contains("private transport data"));
    assert_eq!(f.journal("run-resume"), original);
    f.put("phase", "3");
    pass(&f.resume("run-resume"));
    assert_eq!(f.journal("run"), original);
    assert_eq!(fs::read(&pending).unwrap(), bytes);
    assert_eq!(f.journal("run-resume"), original);
    let latest = f.journal("run-resume-resume");
    assert_eq!(&latest[..original.len()], original);
    assert_eq!(latest[4].run_lineage, original[0].run_lineage);
    assert_eq!(latest[4].task.0, "agent-2");
    let paths = f.git(&[
        "ls-tree",
        "-r",
        "--name-only",
        "integration/work-resume-resume",
    ]);
    assert_eq!(
        paths,
        "backend.txt\nfollow.txt\nfrontend.txt\nprerequisite.txt\n"
    );
}

#[test]
fn retries_do_not_duplicate_replies() {
    let f = Fixture::new();
    f.task(
        "frontend",
        "",
        r#"
test "$(sh .swarm/ask backend 'private repair question')" = 1
touch frontend.txt
"#,
    );
    f.task(
        "backend",
        "frontend",
        r#"
phase=$(cat "$TEST_STATE/phase")
if [ "$phase" = 1 ]; then
    if [ "$SWARM_WORKER_INDEX" = 2 ]; then
        grep -F 'private repair question' .swarm/test-preamble
        sh .swarm/ack 1
        touch "$TEST_STATE/ready-to-reply"
    else
        test -z "$(sh .swarm/inbox)"
        test "$(sh .swarm/reply 1 'stable answer')" = 3
        printf '%s\n' "$SWARM_WORKER_INDEX" > "$TEST_STATE/rescue-slot"
        touch "$TEST_STATE/rescued"
        while [ ! -f "$TEST_STATE/stale-submitted" ]; do sleep 0.05; done
        sh .swarm/agents
        touch "$TEST_STATE/stale-polled"
    fi
    sleep 30
else
    test -z "$(sh .swarm/inbox)"
    test "$(sh .swarm/reply 1 'stable answer')" = 3
    if [ "${TEST_REPAIR:-}" = 1 ]; then
        rm broken.txt
        touch fixed.txt
    else
        touch broken.txt
    fi
fi
"#,
    );
    let mut child = start(f.run(
        "! test -f broken.txt",
        &["--collaboration", "messages", "--jobs", "2", "--repair"],
        &["frontend", "backend"],
    ));
    f.wait_for("ready-to-reply", &mut child);
    let run = f.0.join("run");
    let attempt = f.journal("run")[1].attempt.clone();
    // Publish a reply without a helper waiting for the response.
    transport::submit_request(
        &run.join("agent-2/tree"),
        "agent-2",
        &attempt.0,
        "reply-before-interruption",
        "reply\x001\x00stable answer",
    )
    .unwrap();
    f.wait_for(
        "run/communication/journal/00000000000000000003.json",
        &mut child,
    );
    let original = f.journal("run");
    assert_eq!(original.len(), 3);
    swarm_queue::control::request_rescue(&run, "agent-2", None).unwrap();
    f.wait_for("rescued", &mut child);
    assert_ne!(
        fs::read_to_string(f.0.join("rescue-slot")).unwrap().trim(),
        "2"
    );
    let rescue = run.join("agent-2-rescue/tree");
    // An old primary's transport identity cannot write through the rescue checkout.
    transport::submit_request(
        &rescue,
        "agent-2",
        &attempt.0,
        "stale",
        "reply\x001\x00stale answer",
    )
    .unwrap();
    f.put("stale-submitted", "");
    f.wait_for("stale-polled", &mut child);
    assert_eq!(f.journal("run"), original);
    assert!(!rescue
        .join(format!(".swarm/messages/{}/stale.answered", attempt.0))
        .exists());
    interrupt(child);
    let generation = fs::read_to_string(run.join("communication/generation"))
        .unwrap()
        .trim()
        .parse::<u64>()
        .unwrap();

    f.put("phase", "2");
    pass(&f.resume("run"));
    let events = f.journal("run-resume");
    assert_eq!(events, original);
    assert!(matches!(events[2].payload, EventPayload::Reply { .. }));
    assert_fresh_generations(&f.0.join("run-resume"), generation + 2);
    assert_eq!(
        f.git(&["ls-tree", "-r", "--name-only", "integration/work-resume"]),
        "fixed.txt\nfrontend.txt\n"
    );
}

fn assert_fresh_generations(run: &Path, expected: u64) {
    let value = fs::read_to_string(run.join("communication/generation")).unwrap();
    assert_eq!(value.trim().parse::<u64>().unwrap(), expected);
}

#[test]
fn legacy_runs_resume_without_mail() {
    let f = Fixture::new();
    f.task(
        "plain",
        "",
        r#"
test ! -e .swarm/inbox
test "$(cat "$TEST_STATE/phase")" = 2
touch plain.txt
"#,
    );
    let original = f.run("true", &[], &["plain"]).output().unwrap();
    assert!(!original.status.success(), "{original:?}");
    let manifest = f.0.join("run/run-manifest.tsv");
    let original = fs::read_to_string(&manifest).unwrap();
    // Mimic the saved flags of a run created before collaboration was recorded.
    let legacy = original.replace("\tassist_collaboration=off", "");
    assert_ne!(legacy, original);
    fs::write(&manifest, legacy).unwrap();
    f.put(
        "repo/swarm.toml",
        "[worker]\ncollaboration = \"messages\"\n",
    );
    f.put("phase", "2");
    pass(&f.resume("run"));
    assert!(!f.0.join("run/communication").exists());
    assert!(!f.0.join("run-resume/communication").exists());
    assert_eq!(
        f.git(&["ls-tree", "-r", "--name-only", "integration/work-resume"]),
        "plain.txt\n"
    );
}
