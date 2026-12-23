//! Stop signals: a closed terminal (SIGHUP), SIGQUIT, or a second signal must
//! never leave agents running without their coordinator.
#![cfg(unix)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "swarm-signals-{}-{nonce}-{}",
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
    let out = swarm_queue::process::git_command(repo)
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
}

#[path = "observed_pid.rs"]
mod observed_pid;
use observed_pid::observed_pid;

fn alive(pid: &str) -> bool {
    Command::new("kill")
        .args(["-0", pid])
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

fn wait_for(what: &str, limit: Duration, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + limit;
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(50));
    }
}

/// Start `swarm run` with one long-sleeping agent, send `signals` to the
/// coordinator, and check that nothing survives it.
fn agents_die_with(signals: &[&str]) {
    let tmp = Scratch::new();
    let repo = tmp.0.join("repo");
    let run = tmp.0.join("run");
    fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q"]);
    git(&repo, &["config", "user.name", "Test"]);
    git(&repo, &["config", "user.email", "test@localhost"]);
    git(&repo, &["config", "commit.gpgsign", "false"]);
    git(&repo, &["commit", "--allow-empty", "-qm", "base"]);

    let pid_file = tmp.0.join("agent.pid");
    let child_file = tmp.0.join("agent-child.pid");
    let task = tmp.0.join("task.sh");
    // The agent and a background child of it, both long-lived.
    fs::write(
        &task,
        format!(
            "sleep 300 &\necho $! > {}\necho $$ > {}\nsleep 300\n",
            child_file.display(),
            pid_file.display()
        ),
    )
    .unwrap();

    let mut swarm = Command::new(env!("CARGO_BIN_EXE_swarm"))
        .arg("run")
        .arg(&repo)
        .arg("integration/signals")
        .arg(&run)
        .args(["true", "--no-slots", "--no-broker", "--no-governor"])
        .arg(&task)
        .args(["--", "sh"])
        .env("SWARM_HOME", tmp.0.join("home"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    wait_for("the agent to start", Duration::from_secs(60), || {
        pid_file.is_file() && child_file.is_file()
    });
    let agent = observed_pid(&pid_file, &run);
    let agent_child = observed_pid(&child_file, &run);
    assert!(alive(&agent) && alive(&agent_child));

    let coordinator = swarm.id().to_string();
    for signal in signals {
        let sent = Command::new("kill")
            .args([&format!("-{signal}"), &coordinator])
            .status()
            .unwrap();
        assert!(sent.success());
    }

    let mut exited = false;
    wait_for("swarm to exit", Duration::from_secs(60), || {
        exited = exited || swarm.try_wait().unwrap().is_some();
        exited
    });
    wait_for("the agent to be killed", Duration::from_secs(10), || {
        !alive(&agent) && !alive(&agent_child)
    });
}

#[test]
fn sighup_stops_the_agents_before_the_coordinator_exits() {
    agents_die_with(&["HUP"]);
}

#[test]
fn sigquit_stops_the_agents_before_the_coordinator_exits() {
    agents_die_with(&["QUIT"]);
}

#[test]
fn a_second_signal_kills_the_agents_instead_of_orphaning_them() {
    agents_die_with(&["INT", "INT"]);
}

/// After SIGHUP the terminal is gone, so everything the coordinator prints
/// while it stops fails to write. `println!` and `eprintln!` panic on that:
/// the coordinator used to die with status 101 in the middle of its cleanup.
#[test]
fn sighup_with_the_output_gone_still_stops_cleanly_and_publishes() {
    let tmp = Scratch::new();
    let repo = tmp.0.join("repo");
    let run = tmp.0.join("run");
    fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q"]);
    git(&repo, &["config", "user.name", "Test"]);
    git(&repo, &["config", "user.email", "test@localhost"]);
    git(&repo, &["config", "commit.gpgsign", "false"]);
    git(&repo, &["commit", "--allow-empty", "-qm", "base"]);

    let pid_file = tmp.0.join("agent.pid");
    let quick = tmp.0.join("quick.sh");
    fs::write(&quick, "echo landed > landed.txt\n").unwrap();
    let slow = tmp.0.join("slow.sh");
    fs::write(
        &slow,
        format!("echo $$ > {}\nsleep 300\n", pid_file.display()),
    )
    .unwrap();

    let mut swarm = Command::new(env!("CARGO_BIN_EXE_swarm"))
        .arg("run")
        .arg(&repo)
        .arg("integration/hangup")
        .arg(&run)
        .args(["true", "--no-slots", "--no-broker", "--no-governor"])
        .arg(&quick)
        .arg(&slow)
        .args(["--", "sh"])
        .env("SWARM_HOME", tmp.0.join("home"))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    // The quick task has landed and the slow agent is running.
    wait_for("the first task to land", Duration::from_secs(60), || {
        pid_file.is_file()
            && fs::read_to_string(run.join("results.tsv"))
                .is_ok_and(|report| report.contains("agent-1\taccepted"))
    });
    let agent = observed_pid(&pid_file, &run);
    assert!(alive(&agent));

    // The "terminal" goes away: both readers close, then SIGHUP arrives.
    drop(swarm.stdout.take());
    drop(swarm.stderr.take());
    let sent = Command::new("kill")
        .args(["-HUP", &swarm.id().to_string()])
        .status()
        .unwrap();
    assert!(sent.success());

    let mut status = None;
    wait_for("swarm to exit", Duration::from_secs(60), || {
        status = status.or(swarm.try_wait().unwrap());
        status.is_some()
    });
    let status = status.unwrap();
    wait_for("the agent to be killed", Duration::from_secs(10), || {
        !alive(&agent)
    });
    // An interrupted run reports failure (1). 101 is a panic, and a signal
    // death would mean the cleanup never ran.
    assert_eq!(status.code(), Some(1), "{status:?}");
    // What had landed and was verified is still published.
    let shown = swarm_queue::process::git_command(&repo)
        .args(["show", "integration/hangup:landed.txt"])
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&shown.stdout),
        "landed\n",
        "{shown:?}"
    );
    let report = fs::read_to_string(run.join("results.tsv")).unwrap();
    assert!(report.contains("# published"), "{report}");
    assert!(report.contains("agent-2\tinterrupted"), "{report}");
}
