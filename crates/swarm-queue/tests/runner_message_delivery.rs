use std::env;
use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::io::FromRawFd;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use swarm_queue::assist::Collaboration;
use swarm_queue::communication::{transport, CommunicationJournal, EventPayload};
use swarm_queue::process::git_command;
use swarm_queue::sandbox::SandboxMode;
use swarm_queue::{run_with_context, Run, RunContext, RunOptions};

const HELLO: &[u8; 13] = b"SWARM-MAIL/1\n";
const WAIT: Duration = Duration::from_secs(8);
const FIRST: &str = "Which field identifies the user?";
const SECOND: &str = "Which fields can be empty?";
const THIRD: &str = "How long is the session valid?";

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = env::temp_dir().join(format!(
            "swarm-delivery-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path.canonicalize().unwrap())
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn git(repo: &Path, args: &[&str]) {
    let output = git_command(repo).args(args).output().unwrap();
    assert!(output.status.success(), "{output:?}");
}

fn run_fixture(root: &Path, case: &str, capable: bool) {
    let repo = root.join("repo");
    let run = root.join("run");
    fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(
        &repo,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@localhost",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "base",
            "--allow-empty",
        ],
    );
    let tasks = ["sender", "recipient"].map(|role| {
        let task = root.join(format!("{role}.md"));
        fs::write(&task, format!("---\nname: {role}\n---\nFake {role} task\n")).unwrap();
        task.to_str().unwrap().to_owned()
    });
    let runner = [
        env::current_exe().unwrap().to_str().unwrap(),
        case,
        "--exact",
        "--nocapture",
    ]
    .map(str::to_owned);
    let mut options = RunOptions::from(Run {
        repo: &repo,
        branch: "integration/work",
        directory: &run,
        test: "true",
        tasks: &tasks,
        runner: &runner,
        union: false,
        repair: false,
        protect: None,
        land: false,
        timeout: Some(Duration::from_secs(25)),
        test_timeout: None,
        jobs: Some(2),
        cold_gate: false,
    });
    options.assist.collaboration = Collaboration::Messages;
    options.assist.check_cmd = Some("true");
    options.use_slots = false;
    options.use_broker = false;
    options.use_governor = false;
    options.sandbox_mode = Some(SandboxMode::Off);
    assert!(run_with_context(options, &RunContext::isolated(false)).unwrap());
    assert!(root.join("recipient-done").is_file());
    let journal = CommunicationJournal::open(&run).unwrap();
    let acknowledgements = journal
        .events()
        .iter()
        .filter(|e| matches!(e.payload, EventPayload::Acknowledgement { .. }))
        .count();
    assert_eq!(acknowledgements, if capable { 3 } else { 1 });
}

fn wait_for(root: &Path, marker: &str) -> PathBuf {
    let path = root.join(marker);
    let deadline = Instant::now() + WAIT;
    while !path.is_file() {
        assert!(Instant::now() < deadline, "timed out waiting for {marker}");
        thread::sleep(Duration::from_millis(20));
    }
    path
}

fn publish(root: &Path, marker: &str, body: &str) {
    let temp = root.join(format!("{marker}.tmp"));
    fs::write(&temp, body).unwrap();
    fs::rename(temp, root.join(marker)).unwrap();
}

// The queue embeds the attempt binding in its generated helpers. Use the
// same transport entry point as the CLI from this re-executed test binary.
fn mail(args: &[&str]) -> String {
    let tree = env::current_dir().unwrap();
    let helper =
        swarm_workspace::nofollow::read_beneath_by_path(&tree, Path::new(".swarm/inbox"), 4096)
            .unwrap();
    let helper = String::from_utf8(helper).unwrap();
    let (_, assignment) = helper.rsplit_once(" _worker-message ").unwrap();
    let mut words = assignment.split_whitespace().map(|s| s.trim_matches('\''));
    let task = words.next().unwrap();
    let attempt = words.next().unwrap();
    let args: Vec<_> = [task, attempt]
        .into_iter()
        .chain(args.iter().copied())
        .collect();
    transport::worker_command(&args).unwrap()
}

fn connect() -> UnixStream {
    let fd = env::var("SWARM_MAIL_FD").unwrap().parse().unwrap();
    // SAFETY: Swarm passed ownership of this descriptor to the fake runner.
    let mut stream = unsafe { UnixStream::from_raw_fd(fd) };
    stream.set_read_timeout(Some(WAIT)).unwrap();
    stream.set_write_timeout(Some(WAIT)).unwrap();
    stream.write_all(&HELLO[..5]).unwrap();
    stream.write_all(&HELLO[5..]).unwrap();
    let mut response = [0; HELLO.len()];
    stream.read_exact(&mut response).unwrap();
    assert_eq!(&response, HELLO);
    stream
}

fn read_id(stream: &mut UnixStream) -> u64 {
    let mut frame = [0; 9];
    stream.read_exact(&mut frame).unwrap();
    assert_eq!(frame[0], 1);
    u64::from_be_bytes(frame[1..].try_into().unwrap())
}

fn run_fake(root: &Path, capable: bool) {
    let mut prompt = String::new();
    io::stdin().read_to_string(&mut prompt).unwrap();
    if prompt.contains("Fake sender task") {
        wait_for(root, "ready");
        let id = mail(&["ask", "recipient", FIRST]);
        publish(root, "first", id.trim());
        if capable {
            wait_for(root, "first-read");
            let id = mail(&["ask", "recipient", SECOND]);
            publish(root, "second", id.trim());
            wait_for(root, "disconnected");
            let id = mail(&["ask", "recipient", THIRD]);
            publish(root, "third", id.trim());
        }
        return;
    }
    assert!(prompt.contains("Fake recipient task"));
    assert!(!prompt.contains(FIRST));
    let adapter = capable.then(connect);
    publish(root, "ready", "");
    let first = fs::read_to_string(wait_for(root, "first")).unwrap();
    if let Some(mut stream) = adapter {
        assert_eq!(read_id(&mut stream).to_string(), first);
        assert!(mail(&["inbox"]).contains(FIRST));
        // Keep the first message unread while waiting for the second frame.
        publish(root, "first-read", "");
        let second = fs::read_to_string(wait_for(root, "second")).unwrap();
        assert_eq!(read_id(&mut stream).to_string(), second);
        mail(&["ack", &second]);
        assert!(!mail(&["inbox"]).contains(SECOND));
        assert!(!mail(&["checkpoint"]).contains(SECOND));
        drop(stream);
        publish(root, "disconnected", "");
        let third = fs::read_to_string(wait_for(root, "third")).unwrap();
        assert!(mail(&["checkpoint"]).contains(THIRD));
        assert!(mail(&["inbox"]).contains(THIRD));
        mail(&["ack", &third]);
    } else {
        let checkpoint = mail(&["checkpoint"]);
        assert!(checkpoint.contains(&first));
        assert!(checkpoint.contains(FIRST));
        assert!(mail(&["inbox"]).contains(FIRST));
    }
    mail(&["ack", &first]);
    assert!(!mail(&["inbox"]).contains(FIRST));
    assert!(!mail(&["checkpoint"]).contains(FIRST));
    publish(root, "recipient-done", "");
}

fn exercise(case: &str, capable: bool) {
    const FIXTURE: &str = "SWARM_DELIVERY_TEST_FIXTURE";
    if let Some(root) = env::var_os(FIXTURE) {
        let root = PathBuf::from(root);
        if env::var_os("SWARM_WORKER_ID").is_some() {
            run_fake(&root, capable);
        } else {
            run_fixture(&root, case, capable);
        }
        return;
    }
    let root = Scratch::new();
    let output = Command::new(env::current_exe().unwrap())
        .args([case, "--exact", "--nocapture"])
        .env(FIXTURE, &root.0)
        .env("SWARM_HOME", root.0.join("home"))
        .env_remove("SWARM_WORKER_ID")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "fixture failed\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
}

#[test]
fn capable_runner_receives_once() {
    exercise("capable_runner_receives_once", true);
}

#[test]
fn unsupported_runner_keeps_checkpoint_delivery() {
    exercise("unsupported_runner_keeps_checkpoint_delivery", false);
}
