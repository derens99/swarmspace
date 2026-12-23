//! A run attached to a terminal that goes away: the window is closed or the
//! SSH session drops. The kernel hangs up the terminal (every write to it
//! fails from then on) and sends SIGHUP to the coordinator. The run must stop
//! its agents, publish what was verified and exit normally.
//!
//! The terminal is a real pseudo-terminal: the coordinator is started as the
//! leader of a new session with the slave side as its controlling terminal,
//! and the test closes the master side.
#![cfg(any(target_os = "macos", target_os = "linux"))]

use std::ffi::{c_char, c_int, c_ulong, CStr};
use std::fs::{self, File, OpenOptions};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::io::FromRawFd;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const O_RDWR: c_int = 2;
/// Do not make the terminal the controlling terminal of the opener.
#[cfg(target_os = "macos")]
const O_NOCTTY: c_int = 0x0002_0000;
#[cfg(target_os = "linux")]
const O_NOCTTY: c_int = 0o400;
/// `ioctl` request: make this terminal the caller's controlling terminal.
#[cfg(target_os = "macos")]
const TIOCSCTTY: c_ulong = 0x2000_7461;
#[cfg(target_os = "linux")]
const TIOCSCTTY: c_ulong = 0x540E;

extern "C" {
    fn posix_openpt(flags: c_int) -> c_int;
    fn grantpt(fd: c_int) -> c_int;
    fn unlockpt(fd: c_int) -> c_int;
    /// Returns a static buffer on macOS: callers hold `PTSNAME`.
    #[cfg(target_os = "macos")]
    fn ptsname(fd: c_int) -> *const c_char;
    #[cfg(target_os = "linux")]
    fn ptsname_r(fd: c_int, buffer: *mut c_char, length: usize) -> c_int;
    fn setsid() -> c_int;
    fn ioctl(fd: c_int, request: c_ulong, ...) -> c_int;
    fn fcntl(fd: c_int, command: c_int, ...) -> c_int;
}

/// `fcntl` command and flag to close a descriptor on exec: the same values
/// on macOS and Linux.
const F_SETFD: c_int = 2;
const FD_CLOEXEC: c_int = 1;

static PTSNAME: Mutex<()> = Mutex::new(());

/// A pseudo-terminal: the master side, and the path of the slave side.
struct Pty {
    master: File,
    slave: PathBuf,
}

fn open_pty() -> Pty {
    // SAFETY: plain libc calls on a descriptor this function owns until it
    // is wrapped in a `File`.
    unsafe {
        let fd = posix_openpt(O_RDWR | O_NOCTTY);
        assert!(fd >= 0, "posix_openpt: {}", std::io::Error::last_os_error());
        let master = File::from_raw_fd(fd);
        // The coordinator must not inherit the master side: the terminal
        // only goes away when its last holder closes it.
        assert_eq!(fcntl(fd, F_SETFD, FD_CLOEXEC), 0, "fcntl");
        assert_eq!(grantpt(fd), 0, "grantpt");
        assert_eq!(unlockpt(fd), 0, "unlockpt");
        let _guard = PTSNAME.lock().unwrap_or_else(|poison| poison.into_inner());
        #[cfg(target_os = "macos")]
        let name = {
            let name = ptsname(fd);
            assert!(!name.is_null(), "ptsname");
            CStr::from_ptr(name).to_string_lossy().into_owned()
        };
        #[cfg(target_os = "linux")]
        let name = {
            let mut buffer = [0 as c_char; 128];
            assert_eq!(ptsname_r(fd, buffer.as_mut_ptr(), buffer.len()), 0);
            CStr::from_ptr(buffer.as_ptr())
                .to_string_lossy()
                .into_owned()
        };
        Pty {
            master,
            slave: PathBuf::from(name),
        }
    }
}

/// Start `cmd` as the leader of a new session whose controlling terminal,
/// standard input, output and error are the slave side of `pty`.
fn spawn_on_terminal(cmd: &mut Command, pty: &Pty) -> Child {
    let open_slave = || {
        OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(O_NOCTTY)
            .open(&pty.slave)
            .unwrap()
    };
    cmd.stdin(Stdio::from(open_slave()))
        .stdout(Stdio::from(open_slave()))
        .stderr(Stdio::from(open_slave()));
    // SAFETY: `setsid` and `ioctl` are async-signal-safe and run between
    // fork and exec in the child only.
    unsafe {
        cmd.pre_exec(|| {
            if setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            // Standard input is the slave side by now.
            if ioctl(0, TIOCSCTTY, 0 as c_int) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    // The parent's copies of the slave are closed when `cmd` releases its
    // `Stdio` values; the child keeps its own.
    cmd.spawn().unwrap()
}

/// Ends the coordinator if the test fails before it exited by itself.
struct Coordinator(Child);

impl Drop for Coordinator {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            let pid = self.0.id().to_string();
            for _ in 0..2 {
                let _ = Command::new("kill").args(["-INT", &pid]).status();
                thread::sleep(Duration::from_millis(100));
            }
            let _ = self.0.wait();
        }
    }
}

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "swarm-hangup-{}-{nonce}-{}",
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

mod observed_pid;
fn alive(target: &str) -> bool {
    Command::new("kill")
        .args(["-0", "--", target])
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

#[test]
fn a_closed_terminal_stops_the_agents_and_still_publishes() {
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
    let quick = tmp.0.join("quick.sh");
    fs::write(&quick, "echo landed > landed.txt\n").unwrap();
    // The slow agent and a background child of it, both long-lived.
    let slow = tmp.0.join("slow.sh");
    fs::write(
        &slow,
        format!(
            "sleep 300 &\necho $! > {}\necho $$ > {}\nsleep 300\n",
            child_file.display(),
            pid_file.display()
        ),
    )
    .unwrap();

    let pty = open_pty();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_swarm"));
    cmd.arg("run")
        .arg(&repo)
        .arg("integration/hangup")
        .arg(&run)
        .args(["true", "--no-slots", "--no-broker", "--no-governor"])
        .arg(&quick)
        .arg(&slow)
        .args(["--", "sh"])
        .env("SWARM_HOME", tmp.0.join("home"));
    let mut swarm = Coordinator(spawn_on_terminal(&mut cmd, &pty));
    // Release the parent's copies of the slave side: from here on only the
    // coordinator and its children hold the terminal open.
    drop(cmd);

    // The quick task has landed and the slow agent is running.
    wait_for("the first task to land", Duration::from_secs(60), || {
        pid_file.is_file()
            && child_file.is_file()
            && fs::read_to_string(run.join("results.tsv"))
                .is_ok_and(|report| report.contains("agent-1\taccepted"))
    });
    let agent = observed_pid::observed_pid(&pid_file, &run);
    let agent_child = observed_pid::observed_pid(&child_file, &run);
    // With a PID namespace the leader can be the sandbox, not the shell.
    extern "C" {
        fn getpgid(pid: c_int) -> c_int;
    }
    // SAFETY: getpgid only queries a numeric process ID.
    let agent_group = unsafe { getpgid(agent.parse().unwrap()) };
    assert!(agent_group > 0);
    assert!(alive(&agent) && alive(&agent_child) && swarm_workspace::group_running(agent_group));

    // The terminal goes away. The kernel hangs up the slave side and sends
    // SIGHUP to the session leader, which is the coordinator.
    drop(pty.master);

    let mut status = None;
    wait_for("swarm to exit", Duration::from_secs(60), || {
        status = status.or(swarm.0.try_wait().unwrap());
        status.is_some()
    });
    let status = status.unwrap();
    wait_for(
        "the agent's process group to be gone",
        Duration::from_secs(10),
        || !swarm_workspace::group_running(agent_group) && !alive(&agent) && !alive(&agent_child),
    );
    // An interrupted run reports failure (1). 101 is a panic (a failed
    // `println!` to the dead terminal), and a signal death would mean the
    // cleanup never ran.
    assert_ne!(status.code(), Some(101), "{status:?}");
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
