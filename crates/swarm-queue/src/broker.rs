//! Machine-wide priority build-token broker over Unix domain sockets (`std`-only).
//!
//! Serializes heavy builds (`xcodebuild`, `swift`, `cargo`, etc.) across all
//! concurrent `swarm run` instances and manual terminals on a workstation:
//! - Default socket: `~/.swarm/broker.sock` (override via `SWARM_BROKER_SOCK`;
//!   falls back to `/tmp/swarm-<uid>/broker.sock` when path length > 90 bytes
//!   to stay safely inside macOS's 104-byte `sun_path` limit).
//! - Lazy auto-spawn via `flock(LOCK_EX)` on sibling `broker.lock`, with clean
//!   idle-exit once no leases, waiters, or control sockets remain.
//! - Connection-bound FD leases: thread-per-connection with `200ms` read timeout
//!   detects client `SIGKILL`/EOF in `<1ms`, reaps any registered child `pgid`
//!   (`killpg(SIGTERM)` -> 200ms -> `killpg(SIGKILL)`) BEFORE granting the next
//!   waiter, eliminating orphaned builds and overlapping compilers.
//! - `run_heavy_command` returns exit code `75` (`EX_TEMPFAIL`) on `SHED`,
//!   sets `SWARM_HEAVY_TOKEN_HELD=1`, strips the shim directory from `PATH` to
//!   prevent recursive deadlock, and passes read-only `xcrun` / metadata queries
//!   straight through without acquiring a token.

use std::collections::BTreeMap;
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
#[cfg(unix)]
use std::os::unix::io::AsRawFd;
#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};
#[cfg(unix)]
use std::os::unix::process::ExitStatusExt;

use swarm_coord::{
    AcquireOutcome, AcquireRequest, BrokerQueue, BrokerStatus, BuildPriority, RunPolicy,
    SelfCheckPolicy, ShedReason, WaiterOutcome,
};

use crate::json::json_escape;
use crate::process::{spawn_in_group, RunContext};

/// Exit code (`EX_TEMPFAIL`) returned by `run_heavy_command` when the broker
/// sheds a build. Reserved exclusively for broker SHED.
pub const EXIT_BROKER_SHED: i32 = 75;

pub const ENV_BROKER_SOCK: &str = "SWARM_BROKER_SOCK";
pub const ENV_HEAVY_TOKEN_HELD: &str = "SWARM_HEAVY_TOKEN_HELD";
pub const ENV_BUILD_PRIORITY: &str = "SWARM_BUILD_PRIORITY";
pub const ENV_WORKER_ID: &str = "SWARM_WORKER_ID";
pub const ENV_RUN_ID: &str = "SWARM_RUN_ID";
pub const ENV_SHIMS_DIR: &str = "SWARM_SHIMS_DIR";

/// Default idle-exit timeout for auto-spawned brokers (5 minutes).
pub const DEFAULT_IDLE_EXIT_SECS: u64 = 300;

/// Maximum safe `sun_path` length before falling back to `/tmp/swarm-<uid>/broker.sock`.
const MAX_SAFE_SUN_PATH_LEN: usize = 90;

/// Read timeout for connection threads so `shutdown` checks stay responsive
/// while client EOF wakes immediately (<1ms).
const SOCKET_READ_TIMEOUT: Duration = Duration::from_millis(200);

/// Handshake timeout when waiting for the initial command line from a client.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(3);

/// Default commands shimmed into `<workspace>/shims/`.
pub const DEFAULT_HEAVY_COMMANDS: &[&str] = &[
    "xcodebuild",
    "xcrun",
    "swift",
    "swiftc",
    "cargo",
    "rustc",
    "pytest",
    "gradle",
    "bazel",
];

#[cfg(unix)]
mod sys {
    pub const LOCK_EX: i32 = 2;
    pub const LOCK_NB: i32 = 4;
    #[cfg(test)]
    pub const SIGKILL: i32 = 9;

    extern "C" {
        pub fn flock(fd: i32, operation: i32) -> i32;
        pub fn getuid() -> u32;
        #[cfg(test)]
        pub fn getpgrp() -> i32;
        pub fn getpgid(pid: i32) -> i32;
        #[cfg(test)]
        pub fn killpg(pgrp: i32, sig: i32) -> i32;
        #[allow(dead_code)]
        pub fn getsockopt(
            socket: i32,
            level: i32,
            name: i32,
            value: *mut std::ffi::c_void,
            len: *mut u32,
        ) -> i32;
    }

    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    ))]
    extern "C" {
        pub fn getpeereid(socket: i32, uid: *mut u32, gid: *mut u32) -> i32;
    }
}

/// Who is on the other end of a broker connection, as the kernel reports it.
#[cfg(unix)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Peer {
    pid: Option<u32>,
    uid: Option<u32>,
}

impl Peer {
    fn verified_pid(self) -> Option<u32> {
        // SAFETY: getuid has no preconditions. Missing credentials are not
        // evidence that this is a local process belonging to the broker user.
        if self.uid != Some(unsafe { sys::getuid() }) {
            return None;
        }
        self.pid.filter(|&pid| pid > 0)
    }
}

/// macOS: `LOCAL_PEERPID` at level `SOL_LOCAL` yields the peer's `pid_t`, and
/// `getpeereid` its effective uid.
#[cfg(all(unix, any(target_os = "macos", target_os = "ios")))]
fn peer_of(stream: &UnixStream) -> Peer {
    const SOL_LOCAL: i32 = 0;
    const LOCAL_PEERPID: i32 = 0x002;
    let fd = stream.as_raw_fd();
    let mut pid: i32 = 0;
    let mut len = std::mem::size_of::<i32>() as u32;
    // SAFETY: `pid` and `len` are valid for writes of the sizes passed.
    let rc = unsafe {
        sys::getsockopt(
            fd,
            SOL_LOCAL,
            LOCAL_PEERPID,
            (&mut pid as *mut i32).cast(),
            &mut len,
        )
    };
    let pid =
        (rc == 0 && len as usize == std::mem::size_of::<i32>() && pid > 0).then_some(pid as u32);
    let (mut uid, mut gid) = (u32::MAX, u32::MAX);
    // SAFETY: both pointers are valid for a `uid_t`/`gid_t` write.
    let uid = (unsafe { sys::getpeereid(fd, &mut uid, &mut gid) } == 0).then_some(uid);
    Peer { pid, uid }
}

/// Linux: `SO_PEERCRED` yields `struct ucred { pid_t pid; uid_t uid; gid_t gid; }`
/// (three 32-bit fields). The option number is 17 at level `SOL_SOCKET` (1) on
/// the architectures listed; others use different numbers and get no answer.
#[cfg(all(
    unix,
    any(target_os = "linux", target_os = "android"),
    any(
        target_arch = "x86",
        target_arch = "x86_64",
        target_arch = "arm",
        target_arch = "aarch64",
        target_arch = "riscv64"
    )
))]
fn peer_of(stream: &UnixStream) -> Peer {
    const SOL_SOCKET: i32 = 1;
    const SO_PEERCRED: i32 = 17;
    #[repr(C)]
    struct Ucred {
        pid: i32,
        uid: u32,
        gid: u32,
    }
    let mut cred = Ucred {
        pid: 0,
        uid: u32::MAX,
        gid: u32::MAX,
    };
    let mut len = std::mem::size_of::<Ucred>() as u32;
    // SAFETY: `cred` and `len` are valid for writes of the sizes passed.
    let rc = unsafe {
        sys::getsockopt(
            stream.as_raw_fd(),
            SOL_SOCKET,
            SO_PEERCRED,
            (&mut cred as *mut Ucred).cast(),
            &mut len,
        )
    };
    if rc != 0 || len as usize != std::mem::size_of::<Ucred>() {
        return Peer::default();
    }
    let _ = cred.gid;
    Peer {
        pid: (cred.pid > 0).then_some(cred.pid as u32),
        uid: Some(cred.uid),
    }
}

/// Elsewhere the peer is unknown, and nothing is ever signalled for it.
#[cfg(all(
    unix,
    not(any(target_os = "macos", target_os = "ios")),
    not(all(
        any(target_os = "linux", target_os = "android"),
        any(
            target_arch = "x86",
            target_arch = "x86_64",
            target_arch = "arm",
            target_arch = "aarch64",
            target_arch = "riscv64"
        )
    ))
))]
fn peer_of(_stream: &UnixStream) -> Peer {
    Peer::default()
}

/// The parent of `pid`, from `/proc` where it exists and from libproc on macOS.
#[cfg(unix)]
fn parent_pid(pid: u32) -> Option<u32> {
    if let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat")) {
        let after = &stat[stat.rfind(')')? + 1..];
        return after.split_whitespace().nth(1)?.parse().ok();
    }
    parent_pid_without_proc(pid)
}

/// The parent of `pid` through libproc, which reads the same kernel data as `ps`
/// and works inside the gate sandbox, where `ps` cannot run.
#[cfg(target_os = "macos")]
fn parent_pid_without_proc(pid: u32) -> Option<u32> {
    swarm_workspace::proc_table::parent_pid(pid)
}

/// An unreadable proc entry cannot establish ownership or ancestry.
#[cfg(not(target_os = "macos"))]
fn parent_pid_without_proc(_pid: u32) -> Option<u32> {
    None
}

/// Only a complete ancestry walk can rule out a worker registering a new run.
#[cfg(unix)]
fn registration_ancestors(pid: u32, parent: impl Fn(u32) -> Option<u32>) -> Option<Vec<u32>> {
    let mut ancestors = Vec::new();
    let mut current = pid;
    for _ in 0..64 {
        if current == 1 {
            return Some(ancestors);
        }
        current = parent(current).filter(|&p| p > 0 && p != current)?;
        ancestors.push(current);
    }
    None
}

/// Decide whether the connected `peer` may ask for process group `pgid` to be
/// killed when it disconnects. Only its own group, or a group whose leader is
/// its direct child, qualifies. Returns the leader's start token, which is
/// checked again before any signal is sent.
#[cfg(unix)]
fn verify_owned_group(peer_pid: u32, pgid: u32) -> Option<String> {
    let pgid_i32 = i32::try_from(pgid).ok().filter(|p| *p > 1)?;
    // SAFETY: `getpgid` only reads process state.
    if unsafe { sys::getpgid(pgid_i32) } != pgid_i32 {
        return None;
    }
    if pgid != peer_pid && parent_pid(pgid) != Some(peer_pid) {
        return None;
    }
    crate::control::process_start_token(pgid)
}

/// Resolve the default machine-wide broker socket path.
///
/// Honors `SWARM_BROKER_SOCK` when set; otherwise prefers
/// `$SWARM_HOME/broker.sock` (when `SWARM_HOME` is set), otherwise
/// `~/.swarm/broker.sock`, falling back to `/tmp/swarm-<uid>/broker.sock` if
/// the path exceeds 90 bytes (macOS `sun_path` is 104 bytes) or neither
/// `SWARM_HOME` nor `HOME` is available.
pub fn default_socket_path() -> PathBuf {
    let broker_sock = env::var_os(ENV_BROKER_SOCK);
    let swarm_home = env::var_os("SWARM_HOME");
    let home = env::var_os("HOME");
    resolve_socket_path(
        broker_sock.as_deref(),
        swarm_home.as_deref(),
        home.as_deref(),
    )
}

/// Pure helper backing [`default_socket_path`] for deterministic testing.
pub fn resolve_socket_path(
    broker_sock: Option<&std::ffi::OsStr>,
    swarm_home: Option<&std::ffi::OsStr>,
    home: Option<&std::ffi::OsStr>,
) -> PathBuf {
    if let Some(override_sock) = broker_sock {
        if !is_blank_os(override_sock) {
            return PathBuf::from(override_sock);
        }
    }
    if let Some(sh) = swarm_home {
        if !is_blank_os(sh) {
            let candidate = PathBuf::from(sh).join("broker.sock");
            if candidate.as_os_str().len() <= MAX_SAFE_SUN_PATH_LEN {
                return candidate;
            }
            return fallback_socket_path();
        }
    }
    if let Some(h) = home {
        if !is_blank_os(h) {
            let candidate = PathBuf::from(h).join(".swarm").join("broker.sock");
            if candidate.as_os_str().len() <= MAX_SAFE_SUN_PATH_LEN {
                return candidate;
            }
        }
    }
    fallback_socket_path()
}

fn is_blank_os(s: &std::ffi::OsStr) -> bool {
    s.is_empty() || s.to_str().is_some_and(|t| t.trim().is_empty())
}

fn fallback_socket_path() -> PathBuf {
    #[cfg(unix)]
    let uid = unsafe { sys::getuid() };
    #[cfg(not(unix))]
    let uid = 0u32;
    PathBuf::from(format!("/tmp/swarm-{uid}/broker.sock"))
}

/// Sibling `broker.lock` path used for `flock` leader election and lazy auto-spawn.
pub fn lock_path_for(socket: &Path) -> PathBuf {
    socket
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("broker.lock")
}

/// Configuration for [`BrokerServer`].
#[derive(Debug, Clone)]
pub struct BrokerServerConfig {
    pub socket_path: PathBuf,
    /// Automatically shut down after being completely idle for this long.
    pub idle_exit: Option<Duration>,
    /// Default policy when no runs have registered via `SET_POLICY`.
    pub base_policy: RunPolicy,
}

impl Default for BrokerServerConfig {
    fn default() -> Self {
        Self {
            socket_path: default_socket_path(),
            idle_exit: Some(Duration::from_secs(DEFAULT_IDLE_EXIT_SECS)),
            base_policy: RunPolicy::default(),
        }
    }
}

struct RegisteredRun {
    secret: String,
    pid: u32,
    /// Only the connection that last set this policy may evict it on EOF.
    policy_owner: Option<Arc<()>>,
}

impl RegisteredRun {
    fn authenticates(&self, pid: u32, fields: &BTreeMap<String, String>) -> bool {
        self.pid == pid && fields.get("secret") == Some(&self.secret)
    }

    fn allows_registration(&self, pid: u32, ancestors: Option<&[u32]>) -> bool {
        self.pid == pid || ancestors.is_some_and(|chain| !chain.contains(&self.pid))
    }
}

#[cfg(unix)]
struct SharedState {
    gate_secrets: BTreeMap<String, RegisteredRun>,
    queue: BrokerQueue,
    active_connections: usize,
    control_connections: usize,
    last_activity: Instant,
    shutdown: bool,
}

/// Running broker handle returned by [`BrokerServer::spawn`].
#[cfg(unix)]
pub struct BrokerHandle {
    socket_path: PathBuf,
    shared: Arc<(Mutex<SharedState>, Condvar)>,
    thread: Option<JoinHandle<io::Result<()>>>,
}

#[cfg(unix)]
impl BrokerHandle {
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// Request graceful shutdown and wait for the accept loop thread to exit.
    pub fn shutdown(mut self) -> io::Result<()> {
        self.signal_shutdown();
        if let Some(handle) = self.thread.take() {
            handle
                .join()
                .map_err(|_| io::Error::other("broker thread panicked"))?
        } else {
            Ok(())
        }
    }

    fn signal_shutdown(&self) {
        let (lock, cvar) = &*self.shared;
        if let Ok(mut guard) = lock.lock() {
            guard.shutdown = true;
            cvar.notify_all();
        }
    }
}

#[cfg(unix)]
impl Drop for BrokerHandle {
    fn drop(&mut self) {
        self.signal_shutdown();
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

/// Pure-`std` Unix Domain Socket build-token broker server.
#[cfg(unix)]
pub struct BrokerServer {
    config: BrokerServerConfig,
    listener: UnixListener,
    _lock_file: File,
    shared: Arc<(Mutex<SharedState>, Condvar)>,
}

#[cfg(unix)]
impl BrokerServer {
    /// Acquire the leader `flock`, remove any stale socket, and bind `UnixListener`.
    pub fn bind(config: BrokerServerConfig) -> io::Result<Self> {
        ensure_private_parent_dir(&config.socket_path)?;
        let lock_path = lock_path_for(&config.socket_path);
        let lock_file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)?;

        // Retry non-blocking flock briefly in case a spawning client is just releasing
        // `broker.lock` immediately after `spawn()`.
        let lock_deadline = Instant::now() + Duration::from_millis(500);
        loop {
            // SAFETY: `lock_file` holds a valid open file descriptor.
            let rc = unsafe { sys::flock(lock_file.as_raw_fd(), sys::LOCK_EX | sys::LOCK_NB) };
            if rc == 0 {
                break;
            }
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::WouldBlock && Instant::now() < lock_deadline {
                thread::sleep(Duration::from_millis(10));
                continue;
            }
            return Err(io::Error::new(
                io::ErrorKind::AddrInUse,
                format!("another broker holds {}: {err}", lock_path.display()),
            ));
        }

        // Holding `LOCK_EX` guarantees any leftover socket file is stale.
        if config.socket_path.exists() {
            let _ = fs::remove_file(&config.socket_path);
        }

        let listener = UnixListener::bind(&config.socket_path)?;
        let _ = fs::set_permissions(&config.socket_path, fs::Permissions::from_mode(0o600));
        listener.set_nonblocking(true)?;

        let shared = Arc::new((
            Mutex::new(SharedState {
                gate_secrets: BTreeMap::new(),
                queue: BrokerQueue::with_policy(config.base_policy),
                active_connections: 0,
                control_connections: 0,
                last_activity: Instant::now(),
                shutdown: false,
            }),
            Condvar::new(),
        ));

        Ok(Self {
            config,
            listener,
            _lock_file: lock_file,
            shared,
        })
    }

    pub fn socket_path(&self) -> &Path {
        &self.config.socket_path
    }

    /// Spawn the broker accept loop on a background thread.
    pub fn spawn(self) -> BrokerHandle {
        let socket_path = self.config.socket_path.clone();
        let shared = Arc::clone(&self.shared);
        let thread = thread::spawn(move || self.serve());
        BrokerHandle {
            socket_path,
            shared,
            thread: Some(thread),
        }
    }

    /// Run the broker accept loop in the current thread until shutdown or idle-exit.
    pub fn serve(self) -> io::Result<()> {
        let mut workers: Vec<JoinHandle<()>> = Vec::new();
        loop {
            match self.listener.accept() {
                Ok((stream, _addr)) => {
                    let shared = Arc::clone(&self.shared);
                    {
                        let (lock, _) = &*shared;
                        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                        guard.active_connections += 1;
                        guard.last_activity = Instant::now();
                    }
                    workers.push(thread::spawn(move || handle_connection(stream, shared)));
                    workers.retain(|h| !h.is_finished());
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    let should_exit = {
                        let (lock, _) = &*self.shared;
                        let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                        if guard.shutdown {
                            true
                        } else if let Some(idle_limit) = self.config.idle_exit {
                            guard.active_connections == 0
                                && guard.control_connections == 0
                                && guard.queue.is_idle()
                                && guard.last_activity.elapsed() >= idle_limit
                        } else {
                            false
                        }
                    };
                    if should_exit {
                        break;
                    }
                    thread::sleep(Duration::from_millis(20));
                }
                Err(e) => {
                    let shutdown = self.shared.0.lock().map(|g| g.shutdown).unwrap_or(true);
                    if shutdown {
                        break;
                    }
                    return Err(e);
                }
            }
        }

        // Signal all active connection threads to wake up and finish cleanly.
        {
            let (lock, cvar) = &*self.shared;
            if let Ok(mut guard) = lock.lock() {
                guard.shutdown = true;
                cvar.notify_all();
            }
        }
        for handle in workers {
            let _ = handle.join();
        }
        let _ = fs::remove_file(&self.config.socket_path);
        Ok(())
    }
}

#[cfg(unix)]
struct ConnGuard {
    shared: Arc<(Mutex<SharedState>, Condvar)>,
}

#[cfg(unix)]
impl Drop for ConnGuard {
    fn drop(&mut self) {
        let (lock, _) = &*self.shared;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        guard.active_connections = guard.active_connections.saturating_sub(1);
        guard.last_activity = Instant::now();
    }
}

#[cfg(unix)]
struct ControlGuard {
    shared: Arc<(Mutex<SharedState>, Condvar)>,
    id: Arc<()>,
}

#[cfg(unix)]
impl Drop for ControlGuard {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.shared;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        guard.control_connections = guard.control_connections.saturating_sub(1);
        let SharedState {
            gate_secrets,
            queue,
            ..
        } = &mut *guard;
        for (run_id, run) in gate_secrets {
            if run
                .policy_owner
                .as_ref()
                .is_some_and(|id| Arc::ptr_eq(id, &self.id))
            {
                run.policy_owner = None;
                queue.drop_run_policy(run_id);
            }
        }
        guard.last_activity = Instant::now();
        cvar.notify_all();
    }
}

#[cfg(unix)]
enum LineRead {
    Line(String),
    Timeout,
    Eof,
}

/// Longest protocol line accepted. A peer that sends more without a newline
/// is disconnected instead of growing the buffer without bound.
#[cfg(unix)]
const MAX_LINE_BYTES: usize = 64 * 1024;

/// Lossless newline reader over a `UnixStream` with `read_timeout`.
#[cfg(unix)]
struct LineReader {
    stream: UnixStream,
    buf: Vec<u8>,
}

#[cfg(unix)]
impl LineReader {
    fn new(stream: UnixStream) -> Self {
        Self {
            stream,
            buf: Vec::with_capacity(256),
        }
    }

    fn write_all(&mut self, data: &[u8]) -> io::Result<()> {
        self.stream.write_all(data)?;
        self.stream.flush()
    }

    fn set_read_timeout(&self, dur: Option<Duration>) -> io::Result<()> {
        self.stream.set_read_timeout(dur)
    }

    /// Read one `\n`-terminated line without losing partial bytes across timeouts.
    fn read_line_step(&mut self) -> io::Result<LineRead> {
        if let Some(line) = self.take_buffered_line() {
            return Ok(LineRead::Line(line));
        }
        let mut chunk = [0u8; 512];
        match self.stream.read(&mut chunk) {
            Ok(0) => {
                if !self.buf.is_empty() {
                    let rest = std::mem::take(&mut self.buf);
                    let s = String::from_utf8_lossy(&rest)
                        .trim_end_matches(['\r', '\n'])
                        .to_owned();
                    Ok(LineRead::Line(s))
                } else {
                    Ok(LineRead::Eof)
                }
            }
            Ok(n) => {
                self.buf.extend_from_slice(&chunk[..n]);
                if let Some(line) = self.take_buffered_line() {
                    Ok(LineRead::Line(line))
                } else if self.buf.len() > MAX_LINE_BYTES {
                    self.buf = Vec::new();
                    Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "broker protocol line exceeds 64 KiB",
                    ))
                } else {
                    Ok(LineRead::Timeout)
                }
            }
            // A read with a timeout set is not restarted after a signal, so
            // an interruption is one more step with nothing read.
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) =>
            {
                Ok(LineRead::Timeout)
            }
            Err(e) => Err(e),
        }
    }

    /// Non-blocking check for client EOF while waiting in the priority queue.
    fn peer_disconnected(&mut self) -> bool {
        if self.stream.set_nonblocking(true).is_err() {
            return false;
        }
        let mut byte = [0u8; 64];
        let disconnected = match self.stream.read(&mut byte) {
            Ok(0) => true,
            Ok(n) => {
                self.buf.extend_from_slice(&byte[..n]);
                // An oversized line counts as a dead peer.
                self.buf.len() > MAX_LINE_BYTES && !self.buf.contains(&b'\n')
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => false,
            Err(_) => true,
        };
        let _ = self.stream.set_nonblocking(false);
        let _ = self.stream.set_read_timeout(Some(SOCKET_READ_TIMEOUT));
        disconnected
    }

    fn take_buffered_line(&mut self) -> Option<String> {
        let pos = self.buf.iter().position(|&b| b == b'\n')?;
        let raw: Vec<u8> = self.buf.drain(..=pos).collect();
        let s = String::from_utf8_lossy(&raw)
            .trim_end_matches(['\r', '\n'])
            .to_owned();
        Some(s)
    }
}

#[cfg(unix)]
fn read_line_with_deadline(
    reader: &mut LineReader,
    deadline: Instant,
    shared: &Arc<(Mutex<SharedState>, Condvar)>,
) -> io::Result<Option<String>> {
    loop {
        match reader.read_line_step()? {
            LineRead::Line(line) => return Ok(Some(line)),
            LineRead::Eof => return Ok(None),
            LineRead::Timeout => {
                if Instant::now() >= deadline {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "broker handshake timed out",
                    ));
                }
                if shared.0.lock().map(|g| g.shutdown).unwrap_or(true) {
                    return Ok(None);
                }
            }
        }
    }
}

#[cfg(unix)]
fn handle_connection(stream: UnixStream, shared: Arc<(Mutex<SharedState>, Condvar)>) {
    let _conn_guard = ConnGuard {
        shared: Arc::clone(&shared),
    };
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(SOCKET_READ_TIMEOUT));
    let peer = peer_of(&stream);
    let Some(pid) = peer.verified_pid() else {
        return;
    };
    let mut reader = LineReader::new(stream);

    let first_line =
        match read_line_with_deadline(&mut reader, Instant::now() + HANDSHAKE_TIMEOUT, &shared) {
            Ok(Some(line)) => line,
            _ => return,
        };

    let (verb, fields) = parse_frame(&first_line);
    match verb {
        "STATUS" => {
            let status = {
                let guard = shared.0.lock().unwrap_or_else(|e| e.into_inner());
                guard.queue.status()
            };
            let mut line = format_status_json(&status);
            line.push('\n');
            let _ = reader.write_all(line.as_bytes());
        }
        "SET_POLICY" => handle_control_connection(&mut reader, &fields, &shared, pid),
        "GATE_SECRET" => handle_gate_secret_connection(&mut reader, &fields, &shared, pid),
        "ACQUIRE" => handle_acquire_connection(&mut reader, &fields, &shared, pid),
        _ => {
            let _ = reader.write_all(b"ERR unknown_command\n");
        }
    }
}

#[cfg(unix)]
fn frame_run(fields: &BTreeMap<String, String>) -> &str {
    fields
        .get("run")
        .filter(|s| !s.is_empty())
        .map_or("default", String::as_str)
}

#[cfg(unix)]
fn handle_control_connection(
    reader: &mut LineReader,
    initial_fields: &BTreeMap<String, String>,
    shared: &Arc<(Mutex<SharedState>, Condvar)>,
    pid: u32,
) {
    {
        let mut guard = shared.0.lock().unwrap_or_else(|e| e.into_inner());
        guard.control_connections += 1;
    }
    let ctrl_guard = ControlGuard {
        shared: Arc::clone(shared),
        id: Arc::new(()),
    };

    let apply = |fields: &BTreeMap<String, String>| -> bool {
        let run_id = frame_run(fields);
        let max_builds = fields
            .get("max_builds")
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(1)
            .max(1);
        let self_check = fields
            .get("self_check")
            .and_then(|v| SelfCheckPolicy::from_str_name(v))
            .unwrap_or(SelfCheckPolicy::Allow);
        let max_sc_queue = fields
            .get("max_sc_queue")
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(2);

        let (lock, cvar) = &**shared;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        // A previous valid frame does not authorize this update, even
        // when the run id is unchanged. Check and apply under one lock.
        let Some(run) = guard.gate_secrets.get_mut(run_id) else {
            return false;
        };
        if !run.authenticates(pid, fields) {
            return false;
        }
        run.policy_owner = Some(Arc::clone(&ctrl_guard.id));
        guard.queue.set_run_policy(
            run_id,
            RunPolicy {
                max_builds,
                self_check,
                max_sc_queue,
            },
        );
        guard.last_activity = Instant::now();
        cvar.notify_all();
        true
    };

    if !apply(initial_fields) {
        let _ = reader.write_all(b"ERR unauthorized_policy\n");
        return;
    }
    if reader.write_all(b"OK\n").is_err() {
        return;
    }

    // Keep control socket open for run lifetime; OS EOF auto-evicts run policy via Drop.
    loop {
        match reader.read_line_step() {
            Ok(LineRead::Line(line)) => {
                let (verb, fields) = parse_frame(&line);
                let reply: &[u8] = if verb != "SET_POLICY" {
                    b"ERR expected_set_policy\n"
                } else if apply(&fields) {
                    b"OK\n"
                } else {
                    b"ERR unauthorized_policy\n"
                };
                if reader.write_all(reply).is_err() {
                    break;
                }
            }
            Ok(LineRead::Timeout) => {
                if shared.0.lock().map(|g| g.shutdown).unwrap_or(true) {
                    break;
                }
            }
            Ok(LineRead::Eof) | Err(_) => break,
        }
    }
}

/// True for the priorities reserved for a run's coordinator (gates, repair).
fn is_reserved_priority(priority: BuildPriority) -> bool {
    priority.as_u8() < BuildPriority::SelfCheck.as_u8()
}

/// Register the secret that lets one run's coordinator claim gate priority.
/// The registration lasts as long as the connection. The first registration
/// for a run id wins, and a process started by an existing registrant (a
/// worker, or anything a worker runs) cannot register one of its own.
#[cfg(unix)]
fn handle_gate_secret_connection(
    reader: &mut LineReader,
    fields: &BTreeMap<String, String>,
    shared: &Arc<(Mutex<SharedState>, Condvar)>,
    pid: u32,
) {
    let run_id = frame_run(fields);
    let secret = fields.get("secret").map_or("", String::as_str);
    let accepted = secret.len() >= 32 && {
        // Walk once outside the lock, then compare against the current set
        // of registrants atomically with insertion.
        let ancestors = registration_ancestors(pid, parent_pid);
        let mut guard = shared.0.lock().unwrap_or_else(|e| e.into_inner());
        let independent = guard
            .gate_secrets
            .values()
            .all(|run| run.allows_registration(pid, ancestors.as_deref()));
        if !independent || guard.gate_secrets.contains_key(run_id) {
            false
        } else {
            guard.gate_secrets.insert(
                run_id.to_owned(),
                RegisteredRun {
                    secret: secret.to_owned(),
                    pid,
                    policy_owner: None,
                },
            );
            guard.last_activity = Instant::now();
            true
        }
    };
    if !accepted {
        let _ = reader.write_all(b"ERR gate_secret_refused\n");
        return;
    }
    if reader.write_all(b"OK\n").is_ok() {
        loop {
            match reader.read_line_step() {
                Ok(LineRead::Line(_)) => {
                    let _ = reader.write_all(b"ERR unexpected_frame\n");
                }
                Ok(LineRead::Timeout) => {
                    if shared.0.lock().map(|g| g.shutdown).unwrap_or(true) {
                        break;
                    }
                }
                Ok(LineRead::Eof) | Err(_) => break,
            }
        }
    }
    let mut guard = shared.0.lock().unwrap_or_else(|e| e.into_inner());
    // Only this connection can remove its registration. Revoke any policy
    // immediately, even if a control socket is still open.
    guard.gate_secrets.remove(run_id);
    guard.queue.drop_run_policy(run_id);
    guard.last_activity = Instant::now();
    shared.1.notify_all();
}

#[cfg(unix)]
fn handle_acquire_connection(
    reader: &mut LineReader,
    fields: &BTreeMap<String, String>,
    shared: &Arc<(Mutex<SharedState>, Condvar)>,
    pid: u32,
) {
    let priority = fields
        .get("prio")
        .and_then(|v| BuildPriority::from_str_name(v))
        .unwrap_or(BuildPriority::SelfCheck);
    let cost = fields
        .get("cost")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(1)
        .max(1);
    let worker = fields.get("worker").cloned().unwrap_or_default();
    let run_id = frame_run(fields).to_owned();
    let key = fields.get("key").filter(|s| !s.is_empty()).cloned();
    let preemptable = fields
        .get("preemptable")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(priority.is_self_check());
    let timeout_ms = fields
        .get("timeout_ms")
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|&ms| ms > 0);
    let mut req = AcquireRequest {
        priority,
        cost,
        worker,
        run_id,
        key,
        preemptable,
        pid,
    };

    let (outcome, allocated_threads) = {
        let (lock, cvar) = &**shared;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let authenticated = guard
            .gate_secrets
            .get(&req.run_id)
            .is_some_and(|run| run.authenticates(pid, fields));
        if !authenticated {
            req.cost = 1;
            if is_reserved_priority(req.priority) {
                req.priority = BuildPriority::SelfCheck;
                req.preemptable = true;
                // A downgraded gate must never consume a worker's result.
                req.key = None;
            }
        }
        let out = guard.queue.enqueue(req);
        let active = guard.queue.status().active_leases.len().max(1);
        let threads = compute_allocated_threads(active);
        guard.last_activity = Instant::now();
        cvar.notify_all();
        (out, threads)
    };

    let (lease_id, capacity, threads) = match outcome {
        AcquireOutcome::Granted { lease_id, capacity } => (lease_id, capacity, allocated_threads),
        AcquireOutcome::Coalesced {
            waiter_id,
            leader_lease_id,
        } => {
            let queued_msg =
                format!("QUEUED pos=0 holder=leader-{leader_lease_id} wait_est_ms=0 coalesced=1\n");
            if reader.write_all(queued_msg.as_bytes()).is_err() {
                cancel_waiter_and_notify(shared, waiter_id);
                return;
            }
            let deadline = timeout_ms.map(|ms| Instant::now() + Duration::from_millis(ms));
            match wait_for_promotion(reader, shared, waiter_id, deadline) {
                Some((lease_id, capacity)) => {
                    let active = {
                        let guard = shared.0.lock().unwrap_or_else(|e| e.into_inner());
                        guard.queue.status().active_leases.len().max(1)
                    };
                    (lease_id, capacity, compute_allocated_threads(active))
                }
                None => return,
            }
        }
        AcquireOutcome::Shed {
            reason,
            wait_est_ms,
        } => {
            let msg = format!(
                "SHED reason={} wait_est_ms={wait_est_ms}\n",
                reason.as_str()
            );
            let _ = reader.write_all(msg.as_bytes());
            return;
        }
        AcquireOutcome::Queued {
            waiter_id,
            position,
            holder,
            wait_est_ms,
            ..
        } => {
            let holder_tok = sanitize_token(if holder.is_empty() { "-" } else { &holder });
            let queued_msg =
                format!("QUEUED pos={position} holder={holder_tok} wait_est_ms={wait_est_ms}\n");
            if reader.write_all(queued_msg.as_bytes()).is_err() {
                cancel_waiter_and_notify(shared, waiter_id);
                return;
            }
            let deadline = timeout_ms.map(|ms| Instant::now() + Duration::from_millis(ms));
            match wait_for_promotion(reader, shared, waiter_id, deadline) {
                Some((lease_id, capacity)) => {
                    let active = {
                        let guard = shared.0.lock().unwrap_or_else(|e| e.into_inner());
                        guard.queue.status().active_leases.len().max(1)
                    };
                    (lease_id, capacity, compute_allocated_threads(active))
                }
                None => return,
            }
        }
    };

    // Send GRANT and hold the lease for the lifetime of the connection (or until RELEASE).
    let grant_msg = format!("GRANT lease={lease_id} capacity={capacity} threads={threads}\n");
    if reader.write_all(grant_msg.as_bytes()).is_err() {
        release_lease_and_notify(shared, lease_id, None, false, None);
        return;
    }

    let _ = reader.set_read_timeout(Some(SOCKET_READ_TIMEOUT));
    let mut clean_release = false;
    // The one process group this connection may have killed: verified to be
    // the peer's own, with the start time of its leader.
    let mut owned_group: Option<(u32, String)> = None;

    loop {
        match reader.read_line_step() {
            Ok(LineRead::Line(line)) => {
                let (verb, f) = parse_frame(&line);
                match verb {
                    "EXEC" => {
                        // A pgid is a claim. It is recorded only when the kernel
                        // confirms the group belongs to the connected process.
                        let claimed = f.get("pgid").and_then(|v| v.parse::<u32>().ok());
                        let verified =
                            claimed.and_then(|pgid| Some((pgid, verify_owned_group(pid, pgid)?)));
                        let reply: &[u8] = match verified {
                            Some((pgid, started)) => {
                                let mut guard = shared.0.lock().unwrap_or_else(|e| e.into_inner());
                                guard.queue.register_pgid(lease_id, pgid);
                                guard.last_activity = Instant::now();
                                owned_group = Some((pgid, started));
                                b"OK\n"
                            }
                            None => b"ERR pgid_not_owned\n",
                        };
                        if reader.write_all(reply).is_err() {
                            break;
                        }
                    }
                    "RELEASE" => {
                        let wall_ms = f.get("wall_ms").and_then(|v| v.parse::<u64>().ok());
                        let exit_code = f
                            .get("exit")
                            .and_then(|v| v.parse::<i32>().ok())
                            .unwrap_or(0);
                        let summary = f.get("summary").cloned().unwrap_or_default();
                        clean_release = true;
                        release_lease_and_notify(
                            shared,
                            lease_id,
                            wall_ms,
                            false,
                            Some((exit_code, summary)),
                        );
                        let _ = reader.write_all(b"OK\n");
                        break;
                    }
                    _ => {
                        let _ = reader.write_all(b"ERR unexpected_frame\n");
                    }
                }
            }
            Ok(LineRead::Timeout) => {
                let shutdown = shared.0.lock().unwrap_or_else(|e| e.into_inner()).shutdown;
                if shutdown {
                    break;
                }
            }
            Ok(LineRead::Eof) | Err(_) => break,
        }
    }

    if !clean_release {
        // Unexpected EOF (client died/SIGKILL'd without RELEASE): reap any registered
        // child process group BEFORE releasing the lease to the next waiter!
        let reaped = owned_group.is_some_and(|(pgid, started)| {
            // A leader that is still there must be the one that was verified:
            // otherwise the pid has been recycled and the group is not ours.
            // Only a group whose leader is gone is reaped without a match. A leader
            // that exists but cannot be read is not known to be the one recorded.
            let same = match crate::control::start_lookup(pgid) {
                crate::control::StartLookup::Gone => true,
                crate::control::StartLookup::Token(now) => now == started,
                crate::control::StartLookup::Unknown => false,
            };
            same && reap_orphan_pgid(pgid)
        });
        release_lease_and_notify(shared, lease_id, None, reaped, None);
    }
}

#[cfg(unix)]
fn wait_for_promotion(
    reader: &mut LineReader,
    shared: &Arc<(Mutex<SharedState>, Condvar)>,
    waiter_id: u64,
    deadline: Option<Instant>,
) -> Option<(u64, usize)> {
    let (lock, cvar) = &**shared;
    let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        match guard.queue.poll_waiter(waiter_id) {
            WaiterOutcome::Granted { lease_id, capacity } => return Some((lease_id, capacity)),
            WaiterOutcome::Coalesced {
                leader_lease_id,
                exit_code,
                summary,
            } => {
                drop(guard);
                let summary_tok = sanitize_token(if summary.is_empty() { "-" } else { &summary });
                let msg = format!(
                    "COALESCED lease={leader_lease_id} exit={exit_code} summary={summary_tok}\n"
                );
                let _ = reader.write_all(msg.as_bytes());
                return None;
            }
            WaiterOutcome::Shed {
                reason,
                wait_est_ms,
            } => {
                drop(guard);
                let msg = format!(
                    "SHED reason={} wait_est_ms={wait_est_ms}\n",
                    reason.as_str()
                );
                let _ = reader.write_all(msg.as_bytes());
                return None;
            }
            WaiterOutcome::StillQueued { .. } | WaiterOutcome::WaitingCoalesced { .. } => {}
        }

        if guard.shutdown {
            guard.queue.cancel_waiter(waiter_id);
            cvar.notify_all();
            return None;
        }
        if deadline.is_some_and(|dl| Instant::now() >= dl) {
            guard.queue.cancel_waiter(waiter_id);
            cvar.notify_all();
            drop(guard);
            let _ = reader.write_all(b"SHED reason=timed_out wait_est_ms=0\n");
            return None;
        }

        // Release mutex briefly to check for peer EOF while waiting.
        drop(guard);
        if reader.peer_disconnected() {
            cancel_waiter_and_notify(shared, waiter_id);
            return None;
        }
        guard = lock.lock().unwrap_or_else(|e| e.into_inner());

        // Re-check after re-acquiring mutex before sleeping on Condvar.
        match guard.queue.poll_waiter(waiter_id) {
            WaiterOutcome::Granted { lease_id, capacity } => return Some((lease_id, capacity)),
            WaiterOutcome::Coalesced {
                leader_lease_id,
                exit_code,
                summary,
            } => {
                drop(guard);
                let summary_tok = sanitize_token(if summary.is_empty() { "-" } else { &summary });
                let msg = format!(
                    "COALESCED lease={leader_lease_id} exit={exit_code} summary={summary_tok}\n"
                );
                let _ = reader.write_all(msg.as_bytes());
                return None;
            }
            WaiterOutcome::Shed {
                reason,
                wait_est_ms,
            } => {
                drop(guard);
                let msg = format!(
                    "SHED reason={} wait_est_ms={wait_est_ms}\n",
                    reason.as_str()
                );
                let _ = reader.write_all(msg.as_bytes());
                return None;
            }
            WaiterOutcome::StillQueued { .. } | WaiterOutcome::WaitingCoalesced { .. } => {}
        }

        let (next_guard, _) = cvar
            .wait_timeout(guard, Duration::from_millis(50))
            .unwrap_or_else(|e| e.into_inner());
        guard = next_guard;
    }
}

#[cfg(unix)]
fn cancel_waiter_and_notify(shared: &Arc<(Mutex<SharedState>, Condvar)>, waiter_id: u64) {
    let (lock, cvar) = &**shared;
    let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    guard.queue.cancel_waiter(waiter_id);
    guard.last_activity = Instant::now();
    cvar.notify_all();
}

#[cfg(unix)]
fn release_lease_and_notify(
    shared: &Arc<(Mutex<SharedState>, Condvar)>,
    lease_id: u64,
    wall_ms: Option<u64>,
    reaped: bool,
    outcome: Option<(i32, String)>,
) {
    let (lock, cvar) = &**shared;
    let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    guard
        .queue
        .release_with_result(lease_id, wall_ms, reaped, outcome);
    guard.last_activity = Instant::now();
    cvar.notify_all();
}

fn host_cores() -> usize {
    thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(4)
}

fn compiler_daemon_active() -> bool {
    if let Ok(raw) = env::var("SWARM_DAEMON_CPUS") {
        if raw.trim() != "0" && !raw.trim().is_empty() {
            return true;
        }
    }
    let configured = env::var_os("SCCACHE_DIR").is_some()
        || env::var("RUSTC_WRAPPER")
            .ok()
            .is_some_and(|v| v.contains("sccache"))
        || env::var("SWARM_SCCACHE")
            .ok()
            .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
    configured || compiler_daemon_running()
}

fn compiler_daemon_running() -> bool {
    #[cfg(target_os = "linux")]
    if let Ok(entries) = fs::read_dir("/proc") {
        for entry in entries.flatten().take(256) {
            if let Ok(comm) = fs::read_to_string(entry.path().join("comm")) {
                let name = comm.trim();
                if matches!(name, "sccache" | "rust-analyzer" | "swift-frontend") {
                    return true;
                }
            }
        }
    }
    false
}

fn compute_allocated_threads(active_builds: usize) -> usize {
    swarm_coord::compute_cpu_quota(host_cores(), active_builds, compiler_daemon_active())
        .allocated_threads
}

/// Safely terminate an orphaned build process group: `SIGTERM` -> up to 200ms -> `SIGKILL`.
///
/// Strictly refuses to signal `pgid <= 1` or the broker's own process group.
#[cfg(unix)]
fn reap_orphan_pgid(pgid: u32) -> bool {
    crate::process::terminate_group_by_pid(pgid, Duration::from_millis(200)).unwrap_or(false)
}

/// Outcome returned by [`BrokerClient::acquire`].
#[cfg(unix)]
pub enum AcquireResult {
    Granted(LeaseGuard),
    /// Request coalesced onto an active identical in-flight build/test leader.
    Coalesced {
        leader_lease_id: u64,
        exit_code: i32,
        summary: String,
    },
    Shed {
        reason: ShedReason,
        wait_est_ms: u64,
    },
}

/// RAII build-token lease bound to an open Unix domain socket.
///
/// Call [`LeaseGuard::release`] for clean completion. Dropping without calling
/// `release` closes the socket without `RELEASE`, triggering broker-side
/// orphan `pgid` reaping before the next waiter is granted.
#[cfg(unix)]
pub struct LeaseGuard {
    reader: LineReader,
    lease_id: u64,
    capacity: usize,
    allocated_threads: usize,
    released: bool,
}

#[cfg(unix)]
impl LeaseGuard {
    pub fn lease_id(&self) -> u64 {
        self.lease_id
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn allocated_threads(&self) -> usize {
        self.allocated_threads.max(1)
    }

    /// Register the spawned child's process group ID (`EXEC`) so the broker can
    /// reap the entire build tree if this client dies unexpectedly.
    pub fn register_pgid(&mut self, pgid: u32) -> io::Result<()> {
        let msg = format!("EXEC lease={} pgid={pgid}\n", self.lease_id);
        self.reader.write_all(msg.as_bytes())?;
        self.read_ack(Duration::from_secs(2))
    }

    /// Cleanly release the lease with build exit status and duration.
    pub fn release(self, exit_code: i32, wall_ms: u64, oom: bool) -> io::Result<()> {
        self.release_with_summary(exit_code, wall_ms, oom, "")
    }

    /// Cleanly release the lease and broadcast a short single-line summary to coalesced followers.
    pub fn release_with_summary(
        mut self,
        exit_code: i32,
        wall_ms: u64,
        oom: bool,
        summary: &str,
    ) -> io::Result<()> {
        if self.released {
            return Ok(());
        }
        self.released = true;
        let oom_flag = u8::from(oom);
        let summary_tok = sanitize_token(if summary.is_empty() { "-" } else { summary });
        let msg = format!(
            "RELEASE lease={} exit={exit_code} wall_ms={wall_ms} oom={oom_flag} summary={summary_tok}\n",
            self.lease_id
        );
        self.reader.write_all(msg.as_bytes())?;
        let _ = self.read_ack(Duration::from_secs(2));
        Ok(())
    }

    fn read_ack(&mut self, timeout: Duration) -> io::Result<()> {
        let _ = self.reader.set_read_timeout(Some(SOCKET_READ_TIMEOUT));
        let deadline = Instant::now() + timeout;
        loop {
            match self.reader.read_line_step()? {
                LineRead::Line(line) => {
                    if line.starts_with("OK") {
                        return Ok(());
                    }
                    return Err(io::Error::other(format!("broker returned: {line}")));
                }
                LineRead::Eof => {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "broker closed connection",
                    ));
                }
                LineRead::Timeout => {
                    if Instant::now() >= deadline {
                        return Err(io::Error::new(
                            io::ErrorKind::TimedOut,
                            "broker ack timed out",
                        ));
                    }
                }
            }
        }
    }
}

/// Persistent governor control connection for pushing `SET_POLICY` updates.
///
/// Dropping this handle closes the socket, automatically removing the run's
/// federated policy from the broker.
#[cfg(unix)]
pub struct ControlClient {
    reader: LineReader,
    client: BrokerClient,
}

#[cfg(unix)]
impl ControlClient {
    pub fn set_policy(&mut self, run_id: &str, policy: RunPolicy) -> io::Result<()> {
        let run_tok = run_token(run_id);
        let gate = self.client.gate_for(&run_tok)?;
        let secret = gate.secret_for(&self.reader.stream)?;
        let msg = format!(
            "SET_POLICY run={run_tok} secret={secret} max_builds={} self_check={} max_sc_queue={}\n",
            policy.max_builds.max(1),
            policy.self_check.as_str(),
            policy.max_sc_queue
        );
        self.reader.write_all(msg.as_bytes())?;
        let _ = self.reader.set_read_timeout(Some(SOCKET_READ_TIMEOUT));
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match self.reader.read_line_step()? {
                LineRead::Line(line) if line == "OK" => return Ok(()),
                LineRead::Line(_) => {
                    return Err(io::Error::other(format!(
                        "broker refused SET_POLICY for run {run_tok}"
                    )));
                }
                LineRead::Eof => {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "broker closed control connection",
                    ));
                }
                LineRead::Timeout => {
                    if Instant::now() >= deadline {
                        return Err(io::Error::new(
                            io::ErrorKind::TimedOut,
                            "broker SET_POLICY timed out",
                        ));
                    }
                }
            }
        }
    }
}

/// Client handle for talking to the machine-wide [`BrokerServer`].
#[cfg(unix)]
#[derive(Debug, Clone)]
pub struct BrokerClient {
    socket_path: PathBuf,
    gates: Arc<Mutex<BTreeMap<String, Arc<GateCredentials>>>>,
}

/// The secret that proves a request comes from this process (a run's
/// coordinator) and not from a worker that merely knows the socket path. It
/// is generated here, kept in memory, and never placed in a worker's
/// environment or on disk.
#[cfg(unix)]
struct GateCredentials {
    secret: String,
    broker_pid: u32,
    // EOF revokes the registration. Hold the socket for the life of the client.
    _registration: UnixStream,
}

#[cfg(unix)]
impl std::fmt::Debug for GateCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("GateCredentials(..)")
    }
}

#[cfg(unix)]
impl GateCredentials {
    fn secret_for(&self, stream: &UnixStream) -> io::Result<&str> {
        // The socket path could have been replaced since registration.
        if peer_of(stream).verified_pid() != Some(self.broker_pid) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "broker peer changed after gate registration",
            ));
        }
        Ok(&self.secret)
    }

    fn register(socket_path: &Path, run: &str, ctx: Option<&RunContext>) -> io::Result<Self> {
        let mut bytes = [0u8; 16];
        fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
        let secret: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        let stream = UnixStream::connect(socket_path)?;
        let broker_pid = peer_of(&stream).verified_pid().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::PermissionDenied,
                "cannot verify broker peer for gate registration",
            )
        })?;
        stream.set_read_timeout(Some(SOCKET_READ_TIMEOUT))?;
        let mut reader = LineReader::new(stream);
        reader.write_all(format!("GATE_SECRET run={run} secret={secret}\n").as_bytes())?;
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            check_acquire_stop(ctx)?;
            match reader.read_line_step()? {
                LineRead::Line(line) if line == "OK" => {
                    return Ok(Self {
                        secret,
                        broker_pid,
                        _registration: reader.stream,
                    })
                }
                LineRead::Line(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        format!("broker refused gate registration for run {run}"),
                    ))
                }
                LineRead::Eof => return Err(io::ErrorKind::UnexpectedEof.into()),
                LineRead::Timeout if Instant::now() >= deadline => {
                    return Err(io::ErrorKind::TimedOut.into())
                }
                LineRead::Timeout => {}
            }
        }
    }
}

#[cfg(unix)]
fn check_acquire_stop(ctx: Option<&RunContext>) -> io::Result<()> {
    if ctx.is_some_and(RunContext::stopped) {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "run stopped while acquiring a broker lease",
        ));
    }
    Ok(())
}

#[cfg(unix)]
impl BrokerClient {
    /// Connect to an already-running broker at `socket_path`.
    pub fn connect(socket_path: PathBuf) -> io::Result<Self> {
        // Verify reachability with a quick connect check.
        let _ = UnixStream::connect(&socket_path)?;
        Ok(Self::new(socket_path))
    }

    /// Create a client bound to `socket_path` without probing immediately.
    pub fn new(socket_path: PathBuf) -> Self {
        Self {
            socket_path,
            gates: Arc::default(),
        }
    }

    /// Connect to an existing broker or lazily auto-spawn one under `flock(LOCK_EX)`.
    pub fn connect_or_spawn(
        socket_path: PathBuf,
        swarm_bin: Option<&Path>,
        idle_exit_secs: u64,
    ) -> io::Result<Self> {
        if UnixStream::connect(&socket_path).is_ok() {
            return Ok(Self::new(socket_path));
        }

        ensure_private_parent_dir(&socket_path)?;
        let lock_path = lock_path_for(&socket_path);
        let lock_file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)?;

        // Blocking `flock(LOCK_EX)` serializes concurrent cold-start spawns.
        // SAFETY: `lock_file` holds a valid open file descriptor.
        if unsafe { sys::flock(lock_file.as_raw_fd(), sys::LOCK_EX) } != 0 {
            return Err(io::Error::last_os_error());
        }

        // Double-check after acquiring lock: another client may have spawned it.
        if UnixStream::connect(&socket_path).is_ok() {
            return Ok(Self::new(socket_path));
        }

        let bin = match swarm_bin {
            Some(p) => p.to_path_buf(),
            None => env::current_exe()?,
        };
        let mut cmd = Command::new(bin);
        cmd.args(["broker", "--socket"])
            .arg(&socket_path)
            .args(["--idle-exit", &idle_exit_secs.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let _child = spawn_in_group(&mut cmd)?;

        // Release `broker.lock` immediately so the spawned broker can acquire it.
        drop(lock_file);

        let deadline = Instant::now() + Duration::from_secs(3);
        let mut delay = Duration::from_millis(10);
        while Instant::now() < deadline {
            if UnixStream::connect(&socket_path).is_ok() {
                return Ok(Self::new(socket_path));
            }
            thread::sleep(delay);
            delay = (delay * 2).min(Duration::from_millis(50));
        }

        Err(io::Error::new(
            io::ErrorKind::TimedOut,
            format!(
                "timed out waiting for auto-spawned broker at {}",
                socket_path.display()
            ),
        ))
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// Reserve the run before starting any workers or opening a control connection.
    pub(crate) fn register_run(&self, run_id: &str) -> io::Result<()> {
        self.gate_for(&run_token(run_id)).map(|_| ())
    }

    fn gate_for(&self, run: &str) -> io::Result<Arc<GateCredentials>> {
        self.gate_for_run(run, None)
    }

    fn gate_for_run(
        &self,
        run: &str,
        ctx: Option<&RunContext>,
    ) -> io::Result<Arc<GateCredentials>> {
        let mut gates = self.gates.lock().unwrap_or_else(|e| e.into_inner());
        check_acquire_stop(ctx)?;
        if let Some(gate) = gates.get(run) {
            return Ok(Arc::clone(gate));
        }
        let gate = Arc::new(GateCredentials::register(&self.socket_path, run, ctx)?);
        gates.insert(run.to_owned(), Arc::clone(&gate));
        Ok(gate)
    }

    /// Acquire a build token lease, blocking while queued until `GRANT`, `SHED`, or timeout.
    pub fn acquire(
        &self,
        req: &AcquireRequest,
        timeout_ms: Option<u64>,
    ) -> io::Result<AcquireResult> {
        self.acquire_inner(req, timeout_ms, None)
    }

    /// Return Interrupted when the run stops, even for an unbounded queue wait.
    pub fn acquire_with_context(
        &self,
        req: &AcquireRequest,
        timeout_ms: Option<u64>,
        ctx: &RunContext,
    ) -> io::Result<AcquireResult> {
        self.acquire_inner(req, timeout_ms, Some(ctx))
    }

    fn acquire_inner(
        &self,
        req: &AcquireRequest,
        timeout_ms: Option<u64>,
        ctx: Option<&RunContext>,
    ) -> io::Result<AcquireResult> {
        check_acquire_stop(ctx)?;
        let stream = UnixStream::connect(&self.socket_path)?;
        stream.set_read_timeout(Some(SOCKET_READ_TIMEOUT))?;
        let mut reader = LineReader::new(stream);

        let worker_tok = sanitize_token(if req.worker.is_empty() {
            "anon"
        } else {
            &req.worker
        });
        let run_tok = run_token(&req.run_id);
        let mut frame = format!(
            "ACQUIRE prio={} cost={} worker={worker_tok} run={run_tok} preemptable={} pid={}",
            req.priority.as_u8(),
            req.cost.max(1),
            u8::from(req.preemptable),
            if req.pid == 0 {
                std::process::id()
            } else {
                req.pid
            }
        );
        if let Some(key) = &req.key {
            if !key.is_empty() {
                frame.push_str(&format!(" key={}", sanitize_token(key)));
            }
        }
        if let Some(ms) = timeout_ms {
            frame.push_str(&format!(" timeout_ms={ms}"));
        }
        let gate = if is_reserved_priority(req.priority) {
            Some(self.gate_for_run(&run_tok, ctx)?)
        } else if req.cost > 1 {
            // A worker asking for a larger cost must not create a registration.
            self.gates
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&run_tok)
                .cloned()
        } else {
            None
        };
        if let Some(gate) = gate {
            let secret = gate.secret_for(&reader.stream)?;
            frame.push_str(&format!(" secret={secret}"));
        }
        frame.push('\n');
        check_acquire_stop(ctx)?;
        reader.write_all(frame.as_bytes())?;

        let client_deadline =
            timeout_ms.map(|ms| Instant::now() + Duration::from_millis(ms.saturating_add(500)));

        loop {
            let response = reader.read_line_step();
            // EOF cancels a queued waiter and reclaims a racing grant. Check
            // before handing out the socket, including on every read timeout.
            check_acquire_stop(ctx)?;
            match response? {
                LineRead::Line(line) => {
                    let (verb, fields) = parse_frame(&line);
                    match verb {
                        "QUEUED" => continue,
                        "GRANT" => {
                            let lease_id = fields
                                .get("lease")
                                .and_then(|v| v.parse::<u64>().ok())
                                .ok_or_else(|| {
                                    io::Error::new(io::ErrorKind::InvalidData, "missing lease id")
                                })?;
                            let capacity = fields
                                .get("capacity")
                                .and_then(|v| v.parse::<usize>().ok())
                                .unwrap_or(1);
                            let allocated_threads = fields
                                .get("threads")
                                .and_then(|v| v.parse::<usize>().ok())
                                .unwrap_or(1)
                                .max(1);
                            return Ok(AcquireResult::Granted(LeaseGuard {
                                reader,
                                lease_id,
                                capacity,
                                allocated_threads,
                                released: false,
                            }));
                        }
                        "COALESCED" => {
                            let leader_lease_id = fields
                                .get("lease")
                                .and_then(|v| v.parse::<u64>().ok())
                                .unwrap_or(0);
                            let exit_code = fields
                                .get("exit")
                                .and_then(|v| v.parse::<i32>().ok())
                                .unwrap_or(1);
                            let summary = fields
                                .get("summary")
                                .filter(|s| s.as_str() != "-")
                                .cloned()
                                .unwrap_or_default();
                            return Ok(AcquireResult::Coalesced {
                                leader_lease_id,
                                exit_code,
                                summary,
                            });
                        }
                        "SHED" => {
                            let reason = fields
                                .get("reason")
                                .and_then(|v| ShedReason::from_str_name(v))
                                .unwrap_or(ShedReason::QueueFull);
                            let wait_est_ms = fields
                                .get("wait_est_ms")
                                .and_then(|v| v.parse::<u64>().ok())
                                .unwrap_or(0);
                            return Ok(AcquireResult::Shed {
                                reason,
                                wait_est_ms,
                            });
                        }
                        _ => {
                            return Err(io::Error::new(
                                io::ErrorKind::InvalidData,
                                format!("unexpected broker response: {line}"),
                            ));
                        }
                    }
                }
                LineRead::Timeout => {
                    if client_deadline.is_some_and(|dl| Instant::now() >= dl) {
                        return Ok(AcquireResult::Shed {
                            reason: ShedReason::TimedOut,
                            wait_est_ms: 0,
                        });
                    }
                }
                LineRead::Eof => {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "broker closed connection before granting lease",
                    ));
                }
            }
        }
    }

    /// Open a persistent control socket to push `SET_POLICY` updates.
    pub fn connect_control(&self) -> io::Result<ControlClient> {
        let stream = UnixStream::connect(&self.socket_path)?;
        stream.set_read_timeout(Some(SOCKET_READ_TIMEOUT))?;
        Ok(ControlClient {
            reader: LineReader::new(stream),
            client: self.clone(),
        })
    }

    /// Fetch the single-line JSON snapshot from `STATUS`.
    pub fn status(&self) -> io::Result<String> {
        let stream = UnixStream::connect(&self.socket_path)?;
        stream.set_read_timeout(Some(SOCKET_READ_TIMEOUT))?;
        let mut reader = LineReader::new(stream);
        reader.write_all(b"STATUS\n")?;
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match reader.read_line_step()? {
                LineRead::Line(line) => return Ok(line),
                LineRead::Eof => {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "broker closed connection before STATUS reply",
                    ));
                }
                LineRead::Timeout => {
                    if Instant::now() >= deadline {
                        return Err(io::Error::new(
                            io::ErrorKind::TimedOut,
                            "broker STATUS timed out",
                        ));
                    }
                }
            }
        }
    }
}

/// Options for [`run_heavy_command`].
#[derive(Debug, Clone)]
pub struct HeavyCommandOptions {
    pub socket_path: PathBuf,
    pub priority: BuildPriority,
    pub cost: usize,
    pub worker: String,
    pub run_id: String,
    pub timeout_ms: Option<u64>,
    pub key: Option<String>,
    pub shims_dir: Option<PathBuf>,
    pub swarm_bin: Option<PathBuf>,
    pub auto_spawn: bool,
    pub idle_exit_secs: u64,
    /// The caller already holds a broker token (or is a gate that does), so
    /// the command runs without contacting the broker.
    pub token_held: bool,
}

impl Default for HeavyCommandOptions {
    fn default() -> Self {
        let priority = env::var(ENV_BUILD_PRIORITY)
            .ok()
            .and_then(|v| BuildPriority::from_str_name(&v))
            .unwrap_or(BuildPriority::SelfCheck);
        let worker = env::var(ENV_WORKER_ID).unwrap_or_default();
        let run_id = env::var(ENV_RUN_ID).unwrap_or_default();
        let shims_dir = env::var_os(ENV_SHIMS_DIR).map(PathBuf::from);
        let token_held = env::var_os(ENV_HEAVY_TOKEN_HELD).is_some_and(|v| v == "1");
        Self {
            socket_path: default_socket_path(),
            priority,
            cost: 1,
            worker,
            run_id,
            timeout_ms: None,
            key: None,
            shims_dir,
            swarm_bin: None,
            auto_spawn: true,
            idle_exit_secs: DEFAULT_IDLE_EXIT_SECS,
            token_held,
        }
    }
}

/// Run a heavy build command under a broker token lease.
///
/// - If `opts.token_held` is set (by default from `SWARM_HEAVY_TOKEN_HELD=1`) OR
///   the command is a read-only metadata / `xcrun` passthrough query, executes
///   directly without contacting the broker (stripping `shims_dir` from `PATH`
///   to avoid recursion).
/// - On `SHED`, writes clear recovery guidance to stderr and returns exit code
///   `75` (`EX_TEMPFAIL`).
/// - On `GRANT`, spawns the child via `process::spawn_in_group`, registers its
///   `pgid` via `EXEC`, sets `SWARM_HEAVY_TOKEN_HELD=1`, strips `shims_dir`
///   from child `PATH`, and cleanly releases the lease on exit.
#[cfg(unix)]
pub fn run_heavy_command(
    program: &str,
    args: &[String],
    opts: &HeavyCommandOptions,
) -> io::Result<i32> {
    let shims_dir = opts
        .shims_dir
        .clone()
        .or_else(|| env::var_os(ENV_SHIMS_DIR).map(PathBuf::from));

    if opts.token_held || is_passthrough_command(program, args) {
        return run_child_unbrokered(program, args, shims_dir.as_deref(), opts.token_held);
    }

    if opts.priority.is_self_check()
        && matches!(
            UnixStream::connect(&opts.socket_path),
            Err(ref err) if err.kind() == io::ErrorKind::PermissionDenied
        )
    {
        eprintln!("swarm heavy: broker socket denied by sandbox; running self-check directly");
        return run_child_unbrokered(program, args, shims_dir.as_deref(), false);
    }

    let client = if opts.auto_spawn {
        BrokerClient::connect_or_spawn(
            opts.socket_path.clone(),
            opts.swarm_bin.as_deref(),
            opts.idle_exit_secs,
        )?
    } else {
        BrokerClient::connect(opts.socket_path.clone())?
    };

    let req = AcquireRequest {
        priority: opts.priority,
        cost: opts.cost.max(1),
        worker: opts.worker.clone(),
        run_id: opts.run_id.clone(),
        key: opts.key.clone(),
        preemptable: opts.priority.is_self_check(),
        pid: std::process::id(),
    };

    let mut guard = match client.acquire(&req, opts.timeout_ms)? {
        AcquireResult::Granted(g) => g,
        AcquireResult::Coalesced {
            leader_lease_id,
            exit_code,
            summary,
        } => {
            if !summary.is_empty() {
                eprintln!(
                    "swarm heavy: coalesced with in-flight lease {leader_lease_id}: {summary}"
                );
            }
            return Ok(exit_code);
        }
        AcquireResult::Shed {
            reason,
            wait_est_ms,
        } => {
            eprintln!(
                "swarm heavy: build shed by broker (reason={}, wait_est_ms={wait_est_ms}). \
                 Build queue is busy or the warm build slot is reserved for the gate train; \
                 run `sh .swarm/land` to build & verify in the next batch.",
                reason.as_str()
            );
            return Ok(EXIT_BROKER_SHED);
        }
    };

    let mut cmd = build_stripped_command(program, args, shims_dir.as_deref(), true);
    let threads = guard.allocated_threads().to_string();
    cmd.env("SWARM_ALLOCATED_THREADS", &threads)
        .env("CARGO_BUILD_JOBS", &threads)
        .env("RAYON_NUM_THREADS", &threads);
    let started = Instant::now();
    let mut child = spawn_in_group(&mut cmd)?;
    let pgid = child.id();
    // Register pgid immediately so broker reaps the child group if we are SIGKILL'd.
    let _ = guard.register_pgid(pgid);

    let status = child.wait()?;
    let wall_ms = started.elapsed().as_millis().min(u64::MAX as u128) as u64;
    let code = status
        .code()
        .or_else(|| status.signal().map(|sig| 128 + sig))
        .unwrap_or(1);
    let oom = code == 137;
    let _ = guard.release(code, wall_ms, oom);
    Ok(code)
}

#[cfg(unix)]
fn run_child_unbrokered(
    program: &str,
    args: &[String],
    shims_dir: Option<&Path>,
    set_held: bool,
) -> io::Result<i32> {
    let mut cmd = build_stripped_command(program, args, shims_dir, set_held);
    let status = cmd.status()?;
    Ok(status
        .code()
        .or_else(|| status.signal().map(|sig| 128 + sig))
        .unwrap_or(1))
}

fn build_stripped_command(
    program: &str,
    args: &[String],
    shims_dir: Option<&Path>,
    set_held: bool,
) -> Command {
    let mut cmd = Command::new(program);
    cmd.args(args);
    if set_held {
        cmd.env(ENV_HEAVY_TOKEN_HELD, "1");
    }
    if let Some(dir) = shims_dir {
        if let Some(path_var) = env::var_os("PATH") {
            let cleaned = strip_dir_from_path(&path_var.to_string_lossy(), dir);
            cmd.env("PATH", cleaned);
        }
    }
    cmd
}

/// Remove `dir_to_strip` from a colon-delimited `PATH` string.
pub fn strip_dir_from_path(path_env: &str, dir_to_strip: &Path) -> String {
    let needle = trim_trailing_slash(dir_to_strip);
    let kept: Vec<PathBuf> = env::split_paths(path_env)
        .filter(|entry| trim_trailing_slash(entry) != needle)
        .collect();
    env::join_paths(kept)
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|_| path_env.to_owned())
}

fn trim_trailing_slash(p: &Path) -> String {
    let s = p.to_string_lossy();
    let trimmed = s.trim_end_matches('/');
    if trimmed.is_empty() && !s.is_empty() {
        "/".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// True when `program` + `args` is a cheap read-only metadata query that should
/// bypass the build token broker completely.
///
/// Includes `xcrun` read-only queries (`--find`, `--show-sdk-path`,
/// `--show-sdk-version`, `simctl list`) as well as `--version`/`--help` and
/// cheap `cargo` / `xcodebuild` inspection flags.
pub fn is_passthrough_command(program: &str, args: &[String]) -> bool {
    let tool = Path::new(program)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(program);

    if let Some(first) = args.first().map(String::as_str) {
        if matches!(
            first,
            "--version" | "-version" | "-V" | "--help" | "-h" | "-help"
        ) {
            return true;
        }
    }

    match tool {
        "xcrun" => is_xcrun_passthrough(args),
        "swift" => is_swift_passthrough(args),
        "cargo" => args.first().is_some_and(|a| {
            matches!(
                a.as_str(),
                "fmt" | "metadata" | "pkgid" | "locate-project" | "tree" | "version" | "help"
            )
        }),
        "xcodebuild" => args.iter().any(|a| {
            matches!(
                a.as_str(),
                "-version" | "-list" | "-showsdks" | "-showdestinations" | "-showBuildSettings"
            )
        }),
        _ => false,
    }
}

fn is_swift_passthrough(args: &[String]) -> bool {
    let Some(first) = args.first().map(String::as_str) else {
        return false;
    };
    match first {
        "package" => args.iter().any(|a| {
            matches!(
                a.as_str(),
                "dump-package"
                    | "describe"
                    | "show-dependencies"
                    | "tools-version"
                    | "dump-pif"
                    | "help"
            )
        }),
        "build" => args.iter().any(|a| a == "--show-bin-path"),
        "format" => true,
        _ => false,
    }
}

fn is_xcrun_passthrough(args: &[String]) -> bool {
    // Only interpret xcrun options up to the selected tool. Keep the shim in sync.
    let mut args = args.iter().map(String::as_str);
    let tool = loop {
        match args.next() {
            Some("--sdk" | "-sdk" | "--toolchain" | "-toolchain") => {
                args.next();
            }
            Some("--") => break args.next(),
            Some(
                "--find"
                | "-f"
                | "--show-sdk-path"
                | "--show-sdk-version"
                | "--show-sdk-build-version"
                | "--show-sdk-platform-path"
                | "--show-sdk-platform-version"
                | "--version"
                | "--help",
            ) => return true,
            Some(flag) if flag.starts_with('-') => continue,
            tool => break tool,
        }
    };
    match tool {
        Some("swift-format" | "xcresulttool" | "mcpbridge" | "sourcekit-lsp") => true,
        Some("simctl") => matches!(
            args.next(),
            Some("list" | "runtime" | "devicetypes" | "help")
        ),
        _ => false,
    }
}

/// Install executable POSIX `PATH` shim scripts into `shims_dir` for each tool
/// in `heavy_commands`.
///
/// Each shim:
/// 1. Fast-paths `SWARM_HEAVY_TOKEN_HELD=1` (strips `shims_dir` from `PATH` and
///    `exec`s the real binary with zero Rust startup overhead).
/// 2. For `xcrun`, fast-paths read-only queries (`--find`, `--show-sdk-path`,
///    `--show-sdk-version`, `simctl list`) directly without acquiring a token.
/// 3. Delegates heavy invocations to `<swarm_bin> heavy --shim <cmd> -- "$@"`.
pub fn install_build_shims(
    shims_dir: &Path,
    heavy_commands: &[&str],
    swarm_bin: &Path,
) -> io::Result<Vec<PathBuf>> {
    fs::create_dir_all(shims_dir)?;
    let mut installed = Vec::new();
    let shims_str = shell_single_quote(&shims_dir.to_string_lossy());
    let swarm_str = shell_single_quote(&swarm_bin.to_string_lossy());

    for &cmd in heavy_commands {
        if cmd.is_empty() || cmd.contains('/') || cmd.contains('\\') || cmd == "." || cmd == ".." {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("unsafe heavy command name for shim: {cmd:?}"),
            ));
        }
        let cmd_q = shell_single_quote(cmd);
        let xcrun_bypass = if cmd == "xcrun" {
            r#"
# Shift only the function's arguments so exec receives the original command.
xcrun_bypass() {
  while [ "$#" -gt 0 ]; do
    case "$1" in
      --sdk|-sdk|--toolchain|-toolchain)
        [ "$#" -ge 2 ] || return 0
        shift 2 ;;
      --) shift; break ;;
      --find|-f|--show-sdk-path|--show-sdk-version|--show-sdk-build-version|--show-sdk-platform-path|--show-sdk-platform-version|--version|--help)
        bypass=1
        return 0 ;;
      -*) shift ;;
      *) break ;;
    esac
  done
  case "${1:-}" in
    swift-format|xcresulttool|mcpbridge|sourcekit-lsp) bypass=1 ;;
    simctl)
      case "${2:-}" in
        list|runtime|devicetypes|help) bypass=1 ;;
      esac
      ;;
  esac
}
xcrun_bypass "$@"
"#
        } else if cmd == "swift" {
            r#"
case "${1:-}" in
  --version|-version|-V|--help|-h|format)
    bypass=1
    ;;
  package)
    for arg in "$@"; do
      case "$arg" in
        dump-package|describe|show-dependencies|tools-version|dump-pif|help)
          bypass=1
          break
          ;;
      esac
    done
    ;;
  build)
    for arg in "$@"; do
      if [ "$arg" = "--show-bin-path" ]; then
        bypass=1
        break
      fi
    done
    ;;
esac
"#
        } else if cmd == "xcodebuild" {
            r#"
for arg in "$@"; do
  case "$arg" in
    -version|-list|-showsdks|-showdestinations|-showBuildSettings|-help|--help)
      bypass=1
      break
      ;;
  esac
done
"#
        } else {
            ""
        };

        let script = format!(
            "#!/bin/sh\n\
             set -e\n\
             SHIMS_DIR={shims_str}\n\
             strip_shims() {{\n\
               old_ifs=\"$IFS\"\n\
               IFS=':'\n\
               new_path=\"\"\n\
               for p in $PATH; do\n\
                 if [ \"$p\" != \"$SHIMS_DIR\" ] && [ \"$p\" != \"$SHIMS_DIR/\" ]; then\n\
                   if [ -z \"$new_path\" ]; then new_path=\"$p\"; else new_path=\"$new_path:$p\"; fi\n\
                 fi\n\
               done\n\
               IFS=\"$old_ifs\"\n\
               PATH=\"$new_path\"\n\
               export PATH\n\
             }}\n\
             bypass=0\n\
             if [ \"$SWARM_HEAVY_TOKEN_HELD\" = \"1\" ]; then\n\
               bypass=1\n\
             fi\n\
             {xcrun_bypass}\
             if [ \"$bypass\" = \"1\" ]; then\n\
               strip_shims\n\
               exec {cmd_q} \"$@\"\n\
             fi\n\
             SWARM_SHIMS_DIR=\"$SHIMS_DIR\" export SWARM_SHIMS_DIR\n\
             exec {swarm_str} heavy --shim {cmd_q} -- \"$@\"\n"
        );

        let path = shims_dir.join(cmd);
        fs::write(&path, script)?;
        #[cfg(unix)]
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755))?;
        installed.push(path);
    }

    Ok(installed)
}

fn shell_single_quote(s: &str) -> String {
    let escaped = s.replace('\'', "'\\''");
    format!("'{escaped}'")
}

fn run_token(run_id: &str) -> String {
    // Replacing separators with '_' would give distinct runs the same
    // credentials and coalescing scope. Escape the escape character too.
    if run_id.is_empty() {
        return "default".to_owned();
    }
    let mut token = String::with_capacity(run_id.len());
    for byte in run_id.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            token.push(char::from(byte));
        } else {
            token.push_str(&format!("%{byte:02X}"));
        }
    }
    token
}

fn sanitize_token(s: &str) -> String {
    let cleaned: String = s
        .chars()
        .map(|c| {
            if c.is_whitespace() || c == '=' {
                '_'
            } else {
                c
            }
        })
        .collect();
    if cleaned.is_empty() {
        "-".to_owned()
    } else {
        cleaned
    }
}

fn parse_frame(line: &str) -> (&str, BTreeMap<String, String>) {
    let mut parts = line.split_whitespace();
    let verb = parts.next().unwrap_or("");
    let mut fields = BTreeMap::new();
    for tok in parts {
        if let Some((k, v)) = tok.split_once('=') {
            fields.insert(k.to_owned(), v.to_owned());
        }
    }
    (verb, fields)
}

/// Format [`BrokerStatus`] as a single-line JSON object for `STATUS`.
pub fn format_status_json(status: &BrokerStatus) -> String {
    let leases: Vec<String> = status
        .active_leases
        .iter()
        .map(|l| {
            let pgid = l
                .pgid
                .map_or_else(|| "null".to_owned(), |p| p.to_string());
            format!(
                "{{\"lease_id\":{},\"priority\":\"{}\",\"cost\":{},\"worker\":\"{}\",\"run_id\":\"{}\",\"pid\":{},\"pgid\":{}}}",
                l.lease_id,
                l.priority.as_str(),
                l.cost,
                json_escape(&l.worker),
                json_escape(&l.run_id),
                l.pid,
                pgid,
            )
        })
        .collect();

    let waiters: Vec<String> = status
        .waiters
        .iter()
        .map(|w| {
            format!(
                "{{\"waiter_id\":{},\"enqueue_seq\":{},\"priority\":\"{}\",\"cost\":{},\"worker\":\"{}\",\"run_id\":\"{}\"}}",
                w.waiter_id,
                w.enqueue_seq,
                w.priority.as_str(),
                w.cost,
                json_escape(&w.worker),
                json_escape(&w.run_id),
            )
        })
        .collect();

    let policies: Vec<String> = status
        .run_policies
        .iter()
        .map(|(run_id, p)| {
            format!(
                "\"{}\":{{\"max_builds\":{},\"self_check\":\"{}\",\"max_sc_queue\":{}}}",
                json_escape(run_id),
                p.max_builds,
                p.self_check.as_str(),
                p.max_sc_queue,
            )
        })
        .collect();

    let allocated_threads_hint = compute_allocated_threads(status.active_leases.len().max(1));
    format!(
        "{{\"effective_max_builds\":{},\"effective_self_check\":\"{}\",\"effective_max_sc_queue\":{},\"used_capacity\":{},\"active_leases\":[{}],\"waiters\":[{}],\"run_policies\":{{{}}},\"total_grants\":{},\"total_sheds\":{},\"total_reaps\":{},\"total_coalesced\":{},\"allocated_threads_hint\":{},\"avg_lease_ms\":{}}}",
        status.effective_max_builds,
        status.effective_self_check.as_str(),
        status.effective_max_sc_queue,
        status.used_capacity,
        leases.join(","),
        waiters.join(","),
        policies.join(","),
        status.total_grants,
        status.total_sheds,
        status.total_reaps,
        status.total_coalesced,
        allocated_threads_hint,
        status.avg_lease_ms,
    )
}

/// Make sure the socket's directory cannot be tampered with by other users.
///
/// A directory this call creates is made `0700`. One that already exists is
/// never chmod-ed (it may be shared, such as `/tmp`): it must already be a
/// real directory, owned by the current user and not writable by anyone
/// else, or the broker refuses to use it.
#[cfg(unix)]
fn ensure_private_parent_dir(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};

    let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) else {
        return Ok(());
    };
    if let Some(grand) = parent.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(grand)?;
    }
    let refuse = |why: &str| {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "broker socket directory {} {why}; use a private directory you own \
                 (mode 700), or set SWARM_HOME or SWARM_BROKER_SOCK to one",
                parent.display()
            ),
        ))
    };
    // SAFETY: `getuid` has no preconditions.
    let uid = unsafe { sys::getuid() };
    match fs::DirBuilder::new().mode(0o700).create(parent) {
        Ok(()) => {
            // The umask may have cleared bits but cannot add any; make sure.
            fs::set_permissions(parent, fs::Permissions::from_mode(0o700))?;
            let meta = fs::symlink_metadata(parent)?;
            if !meta.is_dir() || meta.uid() != uid || meta.mode() & 0o077 != 0 {
                return refuse("could not be made private");
            }
            Ok(())
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            let meta = fs::symlink_metadata(parent)?;
            if !meta.is_dir() {
                return refuse("is not a directory (or is a symlink)");
            }
            if meta.uid() != uid {
                return refuse("is owned by another user");
            }
            if meta.mode() & 0o022 != 0 {
                return refuse("is writable by other users");
            }
            Ok(())
        }
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json::parse_json;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_sock_dir(tag: &str) -> PathBuf {
        use std::os::unix::fs::DirBuilderExt;
        // Keep path short (< 80 bytes) so macOS 104-byte sun_path is never exceeded.
        let n = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        // Under a native gate the checkout is the writable socket root.
        // Keep the name relative so long slot paths fit sockaddr_un.
        let root = if std::env::var_os("SWARM_SANDBOX").is_some() {
            Path::new(".")
        } else {
            Path::new("/tmp")
        };
        let dir = root.join(format!("swb-{tag}-{}-{n}", std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        dir
    }

    #[cfg(unix)]
    #[test]
    fn uds_priority_ordering_gate_full_over_gate_fast_over_self_check() {
        let dir = temp_sock_dir("prio");
        let sock = dir.join("broker.sock");
        let server = BrokerServer::bind(BrokerServerConfig {
            socket_path: sock.clone(),
            idle_exit: None,
            base_policy: RunPolicy {
                max_builds: 1,
                self_check: SelfCheckPolicy::Allow,
                max_sc_queue: 2,
            },
        })
        .unwrap();
        let handle = server.spawn();

        let client = BrokerClient::connect(sock.clone()).unwrap();

        // Hold slot 1 with a Background lease so SelfCheck, GateFast, and GateFull all queue.
        let AcquireResult::Granted(holder) = client
            .acquire(
                &AcquireRequest::new(BuildPriority::Background, "holder"),
                None,
            )
            .unwrap()
        else {
            panic!("expected holder grant");
        };

        let order = Arc::new(Mutex::new(Vec::<&'static str>::new()));

        let spawn_waiter = |prio: BuildPriority, label: &'static str| {
            let c = client.clone();
            let ord = Arc::clone(&order);
            thread::spawn(move || {
                let AcquireResult::Granted(g) = c
                    .acquire(&AcquireRequest::new(prio, label), Some(5_000))
                    .unwrap()
                else {
                    panic!("{label} should have been granted");
                };
                ord.lock().unwrap().push(label);
                thread::sleep(Duration::from_millis(20));
                g.release(0, 20, false).unwrap();
            })
        };

        // Enqueue SelfCheck first, then GateFast, then GateFull, waiting until all 3 are queued.
        let t_sc = spawn_waiter(BuildPriority::SelfCheck, "self_check");
        wait_for_waiters(&client, 1);
        let t_fast = spawn_waiter(BuildPriority::GateFast, "gate_fast");
        wait_for_waiters(&client, 2);
        let t_full = spawn_waiter(BuildPriority::GateFull, "gate_full");
        wait_for_waiters(&client, 3);

        // Verify STATUS is valid JSON showing 1 active lease and 3 waiters.
        let status_json = client.status().unwrap();
        let parsed = parse_json(&status_json).expect("STATUS must be valid JSON");
        assert_eq!(
            parsed.get("used_capacity").and_then(|v| v.as_u64()),
            Some(1)
        );
        assert_eq!(
            parsed
                .get("waiters")
                .and_then(|v| v.as_arr())
                .map(|a| a.len()),
            Some(3)
        );

        // Release initial holder -> grants must follow strict priority: GateFull > GateFast > SelfCheck.
        holder.release(0, 10, false).unwrap();

        t_sc.join().unwrap();
        t_fast.join().unwrap();
        t_full.join().unwrap();

        assert_eq!(
            *order.lock().unwrap(),
            vec!["gate_full", "gate_fast", "self_check"]
        );

        handle.shutdown().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    fn wait_for_waiters(client: &BrokerClient, expected: usize) {
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if let Ok(raw) = client.status() {
                if let Ok(v) = parse_json(&raw) {
                    let count = v
                        .get("waiters")
                        .and_then(|w| w.as_arr())
                        .map_or(0, |a| a.len());
                    if count >= expected {
                        return;
                    }
                }
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("timed out waiting for {expected} waiters");
    }

    #[cfg(unix)]
    #[test]
    fn uds_shed_returns_exit_75_from_run_heavy_command() {
        let dir = temp_sock_dir("shed");
        let sock = dir.join("broker.sock");
        let server = BrokerServer::bind(BrokerServerConfig {
            socket_path: sock.clone(),
            idle_exit: None,
            base_policy: RunPolicy {
                max_builds: 1,
                self_check: SelfCheckPolicy::Shed,
                max_sc_queue: 0,
            },
        })
        .unwrap();
        let handle = server.spawn();

        let opts = HeavyCommandOptions {
            socket_path: sock.clone(),
            priority: BuildPriority::SelfCheck,
            worker: "w-1".to_owned(),
            run_id: "shed-run".to_owned(),
            shims_dir: Some(dir.join("shims")),
            token_held: false,
            auto_spawn: false,
            ..HeavyCommandOptions::default()
        };
        let code = run_heavy_command("true", &[], &opts).unwrap();
        assert_eq!(code, EXIT_BROKER_SHED);
        assert_eq!(code, 75);

        // GateFull still runs and succeeds even while SelfCheckPolicy is Shed.
        let gate_opts = HeavyCommandOptions {
            priority: BuildPriority::GateFull,
            ..opts
        };
        let gate_code = run_heavy_command("true", &[], &gate_opts).unwrap();
        assert_eq!(gate_code, 0);

        handle.shutdown().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn uds_client_drop_triggers_immediate_lease_reclaim_and_orphan_killpg() {
        let dir = temp_sock_dir("reap");
        let sock = dir.join("broker.sock");
        let server = BrokerServer::bind(BrokerServerConfig {
            socket_path: sock.clone(),
            idle_exit: None,
            base_policy: RunPolicy::default(),
        })
        .unwrap();
        let handle = server.spawn();

        let client = BrokerClient::connect(sock.clone()).unwrap();
        let AcquireResult::Granted(mut guard) = client
            .acquire(&AcquireRequest::new(BuildPriority::Repair, "crasher"), None)
            .unwrap()
        else {
            panic!("expected grant");
        };

        // Spawn a child process group simulating a long-running compiler build.
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "sleep 60 & sleep 60 & wait"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut child = spawn_in_group(&mut cmd).unwrap();
        let pgid = child.id();
        guard.register_pgid(pgid).unwrap();

        // Queue a second waiter that must ONLY be granted after the orphan pgid is reaped.
        let c2 = client.clone();
        let next_waiter = thread::spawn(move || {
            let AcquireResult::Granted(g2) = c2
                .acquire(
                    &AcquireRequest::new(BuildPriority::GateFull, "next-gate"),
                    Some(5_000),
                )
                .unwrap()
            else {
                panic!("expected grant after orphan reap");
            };
            g2.release(0, 5, false).unwrap();
        });
        wait_for_waiters(&client, 1);

        // Drop `guard` WITHOUT calling `release()` (simulates SIGKILL / unexpected EOF).
        let dropped_at = Instant::now();
        drop(guard);

        // Next waiter receives the lease promptly.
        next_waiter.join().unwrap();
        assert!(dropped_at.elapsed() < Duration::from_secs(5));

        // The orphaned child process group must have been killed by the broker!
        let status = child.wait().unwrap();
        assert!(
            status.signal().is_some(),
            "orphan child should be terminated by signal, got {status:?}"
        );

        let parsed = parse_json(&client.status().unwrap()).unwrap();
        assert_eq!(parsed.get("total_reaps").and_then(|v| v.as_u64()), Some(1));

        handle.shutdown().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn uds_control_socket_federated_policy_and_auto_evict_on_eof() {
        let dir = temp_sock_dir("ctrl");
        let sock = dir.join("broker.sock");
        let server = BrokerServer::bind(BrokerServerConfig {
            socket_path: sock.clone(),
            idle_exit: None,
            base_policy: RunPolicy {
                max_builds: 1,
                self_check: SelfCheckPolicy::Allow,
                max_sc_queue: 2,
            },
        })
        .unwrap();
        let handle = server.spawn();

        let client = BrokerClient::connect(sock.clone()).unwrap();
        let mut ctrl_a = client.connect_control().unwrap();
        ctrl_a
            .set_policy(
                "run-a",
                RunPolicy {
                    max_builds: 3,
                    self_check: SelfCheckPolicy::Allow,
                    max_sc_queue: 2,
                },
            )
            .unwrap();

        let mut ctrl_b = client.connect_control().unwrap();
        ctrl_b
            .set_policy(
                "run-b",
                RunPolicy {
                    max_builds: 1,
                    self_check: SelfCheckPolicy::Shed,
                    max_sc_queue: 0,
                },
            )
            .unwrap();

        let snap = parse_json(&client.status().unwrap()).unwrap();
        assert_eq!(
            snap.get("effective_max_builds").and_then(|v| v.as_u64()),
            Some(1)
        );
        assert_eq!(
            snap.get("effective_self_check").and_then(|v| v.as_str()),
            Some("shed")
        );

        // Drop ctrl_b -> run-b's policy auto-evicts and effective policy relaxes to run-a!
        drop(ctrl_b);
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut relaxed = false;
        while Instant::now() < deadline {
            let s = parse_json(&client.status().unwrap()).unwrap();
            if s.get("effective_max_builds").and_then(|v| v.as_u64()) == Some(3)
                && s.get("effective_self_check").and_then(|v| v.as_str()) == Some("allow")
            {
                relaxed = true;
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        assert!(relaxed, "expected federated policy to relax on control EOF");

        drop(ctrl_a);
        handle.shutdown().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    fn test_server(tag: &str) -> (PathBuf, PathBuf, BrokerHandle) {
        let dir = temp_sock_dir(tag);
        let sock = dir.join("broker.sock");
        let server = BrokerServer::bind(BrokerServerConfig {
            socket_path: sock.clone(),
            idle_exit: None,
            base_policy: RunPolicy {
                max_builds: 1,
                self_check: SelfCheckPolicy::Allow,
                max_sc_queue: 4,
            },
        })
        .unwrap();
        (dir, sock, server.spawn())
    }

    #[cfg(unix)]
    #[test]
    fn p1_broker_stopped_before_connect() {
        let dir = temp_sock_dir("prestop");
        let client = BrokerClient::new(dir.join("absent.sock"));
        let ctx = RunContext::isolated(false);
        ctx.request_stop();
        let req = AcquireRequest::new(BuildPriority::GateFull, "stopped");
        assert!(matches!(
            client.acquire_with_context(&req, None, &ctx),
            Err(err) if err.kind() == io::ErrorKind::Interrupted
        ));
        fs::remove_dir(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn p1_broker_stop_cancels_unbounded_and_timed_waits() {
        let (dir, sock, handle) = test_server("stop");
        let client = BrokerClient::new(sock);
        let req = AcquireRequest::new(BuildPriority::Background, "holder");
        let AcquireResult::Granted(holder) = client.acquire(&req, None).unwrap() else {
            panic!("expected holder grant");
        };
        for (priority, timeout) in [
            (BuildPriority::GateFull, None),
            (BuildPriority::SelfCheck, Some(30_000)),
        ] {
            let ctx = Arc::new(RunContext::isolated(false));
            let waiting_ctx = Arc::clone(&ctx);
            let waiting_client = client.clone();
            let (tx, rx) = std::sync::mpsc::channel();
            let waiter = thread::spawn(move || {
                let req = AcquireRequest::new(priority, "waiting");
                let result = waiting_client.acquire_with_context(&req, timeout, &waiting_ctx);
                tx.send(result.err().map(|err| err.kind())).unwrap();
            });
            wait_for_waiters(&client, 1);
            ctx.request_stop();
            assert_eq!(
                rx.recv_timeout(Duration::from_secs(2)).unwrap(),
                Some(io::ErrorKind::Interrupted)
            );
            waiter.join().unwrap();

            // The server must discard the waiter without needing a release.
            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                let status = parse_json(&client.status().unwrap()).unwrap();
                if status.get("waiters").unwrap().as_arr().unwrap().is_empty() {
                    assert_eq!(
                        status.get("active_leases").unwrap().as_arr().unwrap().len(),
                        1
                    );
                    break;
                }
                assert!(Instant::now() < deadline, "stopped waiter still queued");
                thread::sleep(Duration::from_millis(10));
            }
        }
        holder.release(0, 1, false).unwrap();
        let AcquireResult::Granted(next) = client.acquire(&req, Some(2000)).unwrap() else {
            panic!("cancelled waiter consumed the next slot");
        };
        next.release(0, 1, false).unwrap();
        drop(client);
        handle.shutdown().unwrap();
        let _ = fs::remove_dir_all(dir);
    }

    /// Speak the wire protocol directly, as a worker that knows the socket
    /// path can.
    fn raw_peer(sock: &Path, first: &str) -> LineReader {
        let stream = UnixStream::connect(sock).unwrap();
        stream.set_read_timeout(Some(SOCKET_READ_TIMEOUT)).unwrap();
        let mut reader = LineReader::new(stream);
        reader.write_all(first.as_bytes()).unwrap();
        reader
    }

    fn next_line(reader: &mut LineReader) -> String {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match reader.read_line_step().unwrap() {
                LineRead::Line(line) => return line,
                LineRead::Eof => return "<eof>".to_owned(),
                LineRead::Timeout => assert!(Instant::now() < deadline, "no reply"),
            }
        }
    }

    #[test]
    fn policy_checks_every_frame_against_the_named_run() {
        let (dir, sock, handle) = test_server("policy-auth");
        let client = BrokerClient::connect(sock.clone()).unwrap();
        client.register_run("a").unwrap();
        client.register_run("b").unwrap();
        // Registration already protects the run before the first gate or policy.
        let other = BrokerClient::new(sock.clone());
        assert!(other.register_run("a").is_err());
        let secret_b = client.gate_for("b").unwrap().secret.clone();
        let mut control = client.connect_control().unwrap();
        let policy = |max_builds| RunPolicy {
            max_builds,
            ..RunPolicy::default()
        };
        control.set_policy("a", policy(3)).unwrap();
        for fields in [
            "run=a".to_owned(),
            "run=a secret=wrong".to_owned(),
            format!("run=a secret={secret_b}"),
            format!("run=unregistered secret={secret_b}"),
            "run=b".to_owned(),
        ] {
            let frame = format!("SET_POLICY {fields} max_builds=1 self_check=shed\n");
            // Try both a new socket and an established, authenticated connection.
            let mut forged = raw_peer(&sock, &frame);
            assert_eq!(next_line(&mut forged), "ERR unauthorized_policy");
            control.reader.write_all(frame.as_bytes()).unwrap();
            assert_eq!(next_line(&mut control.reader), "ERR unauthorized_policy");
            let status = parse_json(&client.status().unwrap()).unwrap();
            assert_eq!(
                status.get("effective_max_builds").unwrap().as_u64(),
                Some(3)
            );
            assert_eq!(
                status.get("effective_self_check").unwrap().as_str(),
                Some("allow")
            );
        }
        // Governor updates keep working on the original socket and the
        // control client keeps the registration alive independently.
        drop(client);
        control.set_policy("a", policy(4)).unwrap();
        let status = parse_json(&other.status().unwrap()).unwrap();
        assert_eq!(
            status.get("effective_max_builds").unwrap().as_u64(),
            Some(4)
        );
        drop(control);
        handle.shutdown().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn distinct_run_ids_keep_separate_wire_credentials_and_results() {
        let (dir, sock, handle) = test_server("run-scope");
        let client = BrokerClient::new(sock);
        let mut control = client.connect_control().unwrap();
        let mut request = AcquireRequest::new(BuildPriority::GateFull, "gate");
        request.key = Some("same-key".to_owned());
        let mut leases = Vec::new();
        for run in ["run_a", "run a", "run%20a"] {
            control
                .set_policy(
                    run,
                    RunPolicy {
                        max_builds: 3,
                        ..RunPolicy::default()
                    },
                )
                .unwrap();
            request.run_id = run.to_owned();
            let AcquireResult::Granted(lease) = client.acquire(&request, Some(2000)).unwrap()
            else {
                panic!("expected independent gate for {run}");
            };
            leases.push(lease);
        }
        let status = parse_json(&client.status().unwrap()).unwrap();
        assert_eq!(
            status.get("run_policies").unwrap().as_obj().unwrap().len(),
            3
        );
        for lease in leases {
            lease.release(0, 1, false).unwrap();
        }
        drop(control);
        handle.shutdown().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn policy_is_revoked_when_its_registration_closes() {
        let (dir, sock, handle) = test_server("policy-eof");
        let client = BrokerClient::new(sock.clone());
        let secret = "0".repeat(32); // Synthetic registration for this test server.
        let mut registration = raw_peer(&sock, &format!("GATE_SECRET run=a secret={secret}\n"));
        assert_eq!(next_line(&mut registration), "OK");
        let frame = format!("SET_POLICY run=a secret={secret} max_builds=5\n");
        let mut control = raw_peer(&sock, &frame);
        assert_eq!(next_line(&mut control), "OK");
        drop(registration);
        let deadline = Instant::now() + Duration::from_secs(2);
        while client
            .status()
            .unwrap()
            .contains("\"effective_max_builds\":5")
        {
            assert!(
                Instant::now() < deadline,
                "stale policy after registration EOF"
            );
            thread::sleep(Duration::from_millis(10));
        }
        control.write_all(frame.as_bytes()).unwrap();
        assert_eq!(next_line(&mut control), "ERR unauthorized_policy");
        drop(control);
        handle.shutdown().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn worker_costs_are_one_and_a_worker_cannot_answer_a_gate() {
        let (dir, sock, handle) = test_server("worker-cost");
        let client = BrokerClient::new(sock.clone());
        let mut control = client.connect_control().unwrap();
        control
            .set_policy(
                "a",
                RunPolicy {
                    max_builds: 6,
                    ..RunPolicy::default()
                },
            )
            .unwrap();
        let mut workers = Vec::new();
        for fields in [
            "prio=3 worker=self key=shared",
            "prio=4 worker=background",
            "prio=0 worker=forged secret=wrong",
        ] {
            let mut worker = raw_peer(&sock, &format!("ACQUIRE run=a {fields} cost=999 pid=1\n"));
            assert!(next_line(&mut worker).starts_with("GRANT "));
            workers.push(worker);
        }
        let mut gate = AcquireRequest::new(BuildPriority::GateFull, "gate");
        gate.run_id = "a".to_owned();
        gate.key = Some("shared".to_owned());
        gate.cost = 3;
        let AcquireResult::Granted(lease) = client.acquire(&gate, Some(2000)).unwrap() else {
            panic!("gate must run independently of worker leases");
        };
        let status = parse_json(&client.status().unwrap()).unwrap();
        assert_eq!(status.get("used_capacity").unwrap().as_u64(), Some(6));
        let leases = status.get("active_leases").unwrap().as_arr().unwrap();
        assert_eq!(leases.len(), 4);
        for active in leases {
            let is_gate = active.get("worker").unwrap().as_str() == Some("gate");
            assert_eq!(
                active.get("cost").unwrap().as_u64(),
                Some(if is_gate { 3 } else { 1 })
            );
            assert_eq!(
                active.get("pid").unwrap().as_u64(),
                Some(u64::from(std::process::id()))
            );
        }
        lease.release(0, 1, false).unwrap();
        drop((control, workers));
        handle.shutdown().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn incomplete_peer_credentials_and_ancestry_fail_closed() {
        let pid = std::process::id();
        // SAFETY: getuid has no preconditions.
        let uid = unsafe { sys::getuid() };
        assert_eq!(
            Peer {
                pid: Some(pid),
                uid: None
            }
            .verified_pid(),
            None
        );
        assert_eq!(
            Peer {
                pid: None,
                uid: Some(uid)
            }
            .verified_pid(),
            None
        );
        assert_eq!(
            Peer {
                pid: Some(pid),
                uid: Some(uid ^ 1)
            }
            .verified_pid(),
            None
        );
        assert_eq!(registration_ancestors(3, |_| None), None);
        assert_eq!(registration_ancestors(3, |p| Some(p + 1)), None);
        let run = RegisteredRun {
            pid: 2,
            secret: "held".to_owned(),
            policy_owner: None,
        };
        let ancestors = registration_ancestors(3, |p| Some(p - 1)).unwrap();
        assert!(!run.allows_registration(3, Some(&ancestors)));
        assert!(!run.allows_registration(3, None));
        assert!(run.allows_registration(4, Some(&[1])));
        assert!(run.allows_registration(2, None));
        let (_, fields) = parse_frame("SET_POLICY pid=2 secret=held");
        assert!(!run.authenticates(3, &fields));
    }

    #[test]
    fn peer_cannot_have_a_foreign_process_group_killed() {
        let (dir, sock, handle) = test_server("foreign-pgid");
        // A process group that belongs to someone else: its leader is the
        // child of a short-lived intermediate, not of this process.
        let pid_file = dir.join("bystander.pid");
        let mut launcher = Command::new("sh");
        launcher
            .arg("-c")
            .arg(format!(
                "(set -m; sleep 60 & echo $! > '{}'; wait) >/dev/null 2>&1 &",
                pid_file.display()
            ))
            .stdin(Stdio::null());
        launcher.status().unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let bystander: u32 = loop {
            if let Some(pid) = fs::read_to_string(&pid_file)
                .ok()
                .and_then(|text| text.trim().parse().ok())
            {
                break pid;
            }
            assert!(Instant::now() < deadline, "bystander did not start");
            thread::sleep(Duration::from_millis(10));
        };
        let alive = |pid: u32| crate::control::process_start_token(pid).is_some();
        assert!(alive(bystander));

        let mut peer = raw_peer(&sock, "ACQUIRE prio=3 cost=1 worker=evil run=default\n");
        let grant = next_line(&mut peer);
        assert!(grant.starts_with("GRANT"), "{grant}");
        let lease = parse_frame(&grant).1["lease"].clone();
        for target in [bystander, std::process::id(), 1, 0] {
            peer.write_all(format!("EXEC lease={lease} pgid={target}\n").as_bytes())
                .unwrap();
            if target == std::process::id() {
                // Its own group is the peer's to name; do not let it be reaped.
                let _ = next_line(&mut peer);
                peer.write_all(format!("EXEC lease={lease} pgid={bystander}\n").as_bytes())
                    .unwrap();
            }
            assert_eq!(next_line(&mut peer), "ERR pgid_not_owned", "{target}");
        }
        // Disconnect without RELEASE: the broker reaps what was registered.
        drop(peer);
        thread::sleep(Duration::from_millis(400));
        assert!(
            alive(bystander),
            "the broker killed a foreign process group"
        );

        let own_pgid = unsafe { sys::getpgrp() } as u32;
        assert_eq!(
            Peer::default()
                .verified_pid()
                .and_then(|pid| verify_owned_group(pid, own_pgid)),
            None,
            "an unverified peer owns nothing"
        );
        let me = std::process::id();
        assert_eq!(verify_owned_group(me, bystander), None);
        assert_eq!(verify_owned_group(me, 1), None);

        // SAFETY: signals only the bystander group started above.
        unsafe { sys::killpg(bystander as i32, sys::SIGKILL) };
        handle.shutdown().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn gate_priority_needs_the_run_secret() {
        let (dir, sock, handle) = test_server("gate-secret");
        let coordinator = BrokerClient::connect(sock.clone()).unwrap();
        let mut request = AcquireRequest::new(BuildPriority::Background, "holder");
        request.run_id = "run-1".to_owned();
        let AcquireResult::Granted(holder) = coordinator.acquire(&request, None).unwrap() else {
            panic!("expected holder grant");
        };

        // A worker asserts the top priority on the wire, with and without a guess.
        let mut forged = raw_peer(&sock, "ACQUIRE prio=0 cost=1 worker=evil run=run-1\n");
        assert!(next_line(&mut forged).starts_with("QUEUED"));
        let mut guessed = raw_peer(
            &sock,
            "ACQUIRE prio=0 cost=1 worker=evil2 run=run-1 secret=00000000000000000000000000000000\n",
        );
        assert!(next_line(&mut guessed).starts_with("QUEUED"));
        // The coordinator's own gate request, made later, still goes first.
        let gate_client = coordinator.clone();
        let gate = thread::spawn(move || {
            let mut request = AcquireRequest::new(BuildPriority::GateFull, "gate");
            request.run_id = "run-1".to_owned();
            match gate_client.acquire(&request, Some(5_000)).unwrap() {
                AcquireResult::Granted(lease) => lease.release(0, 1, false).unwrap(),
                AcquireResult::Coalesced { .. } => {}
                AcquireResult::Shed { .. } => panic!("gate was shed"),
            }
        });
        wait_for_waiters(&coordinator, 3);
        let status = parse_json(&coordinator.status().unwrap()).unwrap();
        let waiting: Vec<(String, String)> = status
            .get("waiters")
            .and_then(|v| v.as_arr())
            .unwrap()
            .iter()
            .map(|w| {
                (
                    w.get("worker").and_then(|v| v.as_str()).unwrap().to_owned(),
                    w.get("priority")
                        .and_then(|v| v.as_str())
                        .unwrap()
                        .to_owned(),
                )
            })
            .collect();
        for (worker, priority) in &waiting {
            let expected = if worker == "gate" {
                "gate_full"
            } else {
                "self_check"
            };
            assert_eq!(priority, expected, "{waiting:?}");
        }
        // Nobody else can register a secret for a run that already has one.
        let mut second = raw_peer(
            &sock,
            "GATE_SECRET run=run-1 secret=ffffffffffffffffffffffffffffffff\n",
        );
        assert_eq!(next_line(&mut second), "ERR gate_secret_refused");
        let mut short = raw_peer(&sock, "GATE_SECRET run=run-9 secret=abc\n");
        assert_eq!(next_line(&mut short), "ERR gate_secret_refused");

        holder.release(0, 1, false).unwrap();
        gate.join().unwrap();
        drop((forged, guessed));
        let gate = coordinator.gate_for("run-1").unwrap();
        assert!(!format!("{coordinator:?}").contains(&gate.secret));
        assert!(!coordinator.status().unwrap().contains(&gate.secret));
        handle.shutdown().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn oversized_protocol_line_drops_the_connection() {
        let (dir, sock, handle) = test_server("long-line");
        let stream = UnixStream::connect(&sock).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        stream
            .set_write_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut writer = stream.try_clone().unwrap();
        // Far more than the limit, never a newline. The broker hangs up
        // instead of buffering it, so the write ends early or the read sees EOF.
        let chunk = vec![b'a'; 64 * 1024];
        let mut sent = 0usize;
        for _ in 0..64 {
            match writer.write_all(&chunk) {
                Ok(()) => sent += chunk.len(),
                Err(_) => break,
            }
        }
        let mut reader = stream;
        let mut reply = Vec::new();
        let _ = reader.read_to_end(&mut reply);
        assert!(reply.is_empty(), "{}", String::from_utf8_lossy(&reply));
        assert!(sent <= 64 * chunk.len());
        // The broker is still serving.
        let client = BrokerClient::connect(sock.clone()).unwrap();
        assert!(client.status().unwrap().contains("used_capacity"));

        let mut local = LineReader::new(UnixStream::pair().unwrap().0);
        local.buf = vec![b'x'; MAX_LINE_BYTES + 1];
        assert!(local.take_buffered_line().is_none());
        handle.shutdown().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn socket_directory_must_be_private_and_is_never_chmodded() {
        use std::os::unix::fs::MetadataExt;
        let root = temp_sock_dir("private-dir");

        // A directory the broker creates is 0700.
        let fresh = root.join("fresh");
        ensure_private_parent_dir(&fresh.join("broker.sock")).unwrap();
        assert_eq!(fs::metadata(&fresh).unwrap().mode() & 0o777, 0o700);

        // An existing shared directory is refused, and left exactly as it was.
        let shared = root.join("shared");
        fs::create_dir(&shared).unwrap();
        fs::set_permissions(&shared, fs::Permissions::from_mode(0o1777)).unwrap();
        let err = ensure_private_parent_dir(&shared.join("broker.sock")).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied, "{err}");
        assert!(err.to_string().contains("writable by other users"), "{err}");
        assert_eq!(fs::metadata(&shared).unwrap().mode() & 0o7777, 0o1777);
        assert!(BrokerServer::bind(BrokerServerConfig {
            socket_path: shared.join("broker.sock"),
            ..BrokerServerConfig::default()
        })
        .is_err());

        // An existing directory of the user's own is used without a chmod.
        let own = root.join("own");
        fs::create_dir(&own).unwrap();
        fs::set_permissions(&own, fs::Permissions::from_mode(0o755)).unwrap();
        ensure_private_parent_dir(&own.join("broker.sock")).unwrap();
        assert_eq!(fs::metadata(&own).unwrap().mode() & 0o777, 0o755);

        // A symlink in place of the directory is refused.
        let link = root.join("link");
        std::os::unix::fs::symlink(&own, &link).unwrap();
        assert!(ensure_private_parent_dir(&link.join("broker.sock")).is_err());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn uds_idle_exit_stops_cleanly() {
        let dir = temp_sock_dir("idle");
        let sock = dir.join("broker.sock");
        let server = BrokerServer::bind(BrokerServerConfig {
            socket_path: sock.clone(),
            idle_exit: Some(Duration::from_millis(80)),
            base_policy: RunPolicy::default(),
        })
        .unwrap();
        let started = Instant::now();
        server.serve().unwrap();
        assert!(started.elapsed() < Duration::from_secs(3));
        assert!(!sock.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn xcrun_and_metadata_passthrough_and_path_stripping() {
        let s = |xs: &[&str]| xs.iter().map(|x| (*x).to_owned()).collect::<Vec<_>>();

        assert!(is_passthrough_command("xcrun", &s(&["--find", "clang"])));
        assert!(is_passthrough_command("xcrun", &s(&["--show-sdk-path"])));
        assert!(is_passthrough_command(
            "xcrun",
            &s(&["--sdk", "iphonesimulator", "--show-sdk-version"])
        ));
        assert!(is_passthrough_command(
            "/usr/bin/xcrun",
            &s(&["simctl", "list", "devices"])
        ));
        assert!(!is_passthrough_command(
            "xcrun",
            &s(&["xcodebuild", "test"])
        ));
        assert!(!is_passthrough_command(
            "xcrun",
            &s(&["simctl", "boot", "UUID"])
        ));
        assert!(is_passthrough_command("cargo", &s(&["metadata"])));
        assert!(!is_passthrough_command("cargo", &s(&["test"])));

        let stripped =
            strip_dir_from_path("/a/shims:/usr/bin:/a/shims/:/bin", Path::new("/a/shims"));
        assert_eq!(stripped, "/usr/bin:/bin");
    }

    #[cfg(unix)]
    #[test]
    fn xcrun_and_shim_stop_parsing_options_at_the_tool() {
        let dir = temp_sock_dir("xcrun");
        let shims = dir.join("shims");
        install_build_shims(&shims, &["xcrun"], Path::new("/bin/echo")).unwrap();
        let tool = dir.join("xcrun");
        fs::write(&tool, "#!/bin/sh\necho direct \"$@\"\n").unwrap();
        fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).unwrap();

        for (command, direct) in [
            ("-f make", true),
            ("make -f Build.mk all", false),
            ("--sdk macosx --toolchain default simctl list devices", true),
            ("--sdk macosx make --help", false),
            ("simctl boot --find", false),
            ("clang -o swift-format", false),
        ] {
            let args = command
                .split_whitespace()
                .map(String::from)
                .collect::<Vec<_>>();
            assert_eq!(is_passthrough_command("xcrun", &args), direct, "{command}");
            let out = Command::new(shims.join("xcrun"))
                .args(&args)
                .env_remove(ENV_HEAVY_TOKEN_HELD)
                .env("PATH", &dir)
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
            let prefix = if direct {
                "direct"
            } else {
                "heavy --shim xcrun --"
            };
            assert_eq!(
                String::from_utf8(out.stdout).unwrap(),
                format!("{prefix} {command}\n")
            );
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn install_build_shims_creates_executable_scripts_with_xcrun_bypass() {
        let dir = temp_sock_dir("shims");
        let shims = dir.join("shims");
        let paths = install_build_shims(
            &shims,
            &["xcrun", "cargo"],
            Path::new("/usr/local/bin/swarm"),
        )
        .unwrap();
        assert_eq!(paths.len(), 2);

        let xcrun_script = fs::read_to_string(shims.join("xcrun")).unwrap();
        assert!(xcrun_script.contains("SWARM_HEAVY_TOKEN_HELD"));
        assert!(xcrun_script.contains("--show-sdk-path"));
        assert!(xcrun_script.contains("simctl"));
        assert!(xcrun_script.contains("heavy --shim 'xcrun'"));

        let mode = fs::metadata(shims.join("cargo"))
            .unwrap()
            .permissions()
            .mode();
        assert_ne!(mode & 0o111, 0, "shim must be executable");

        // Reject unsafe command names.
        assert!(install_build_shims(&shims, &["../bad"], Path::new("/bin/swarm")).is_err());

        // Verify nested recursion guard in the installed shim: when SWARM_HEAVY_TOKEN_HELD=1
        // is set, the shim strips itself from PATH and execs the real tool without calling swarm_bin!
        let fake_bin = dir.join("realbin");
        fs::create_dir_all(&fake_bin).unwrap();
        let real_tool = fake_bin.join("mybuild");
        fs::write(&real_tool, "#!/bin/sh\necho REAL_TOOL:$PATH\n").unwrap();
        fs::set_permissions(&real_tool, fs::Permissions::from_mode(0o755)).unwrap();

        install_build_shims(&shims, &["mybuild"], Path::new("/nonexistent/swarm")).unwrap();
        let path_with_shim = format!("{}:{}:/usr/bin:/bin", shims.display(), fake_bin.display());
        let out = Command::new(shims.join("mybuild"))
            .env("PATH", &path_with_shim)
            .env(ENV_HEAVY_TOKEN_HELD, "1")
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(stdout.starts_with("REAL_TOOL:"), "{stdout}");
        assert!(
            !stdout.contains(&shims.to_string_lossy().into_owned()),
            "shims dir must be stripped from child PATH: {stdout}"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn run_heavy_command_sets_token_held_and_strips_shims_from_child_path() {
        let dir = temp_sock_dir("heavy-env");
        let sock = dir.join("broker.sock");
        let shims = dir.join("shims");
        fs::create_dir_all(&shims).unwrap();
        let server = BrokerServer::bind(BrokerServerConfig {
            socket_path: sock.clone(),
            idle_exit: None,
            base_policy: RunPolicy::default(),
        })
        .unwrap();
        let handle = server.spawn();

        let marker = dir.join("out.txt");
        let opts = HeavyCommandOptions {
            socket_path: sock.clone(),
            priority: BuildPriority::GateFull,
            worker: "gate".to_owned(),
            run_id: "heavy-env-run".to_owned(),
            shims_dir: Some(shims.clone()),
            token_held: false,
            auto_spawn: false,
            ..HeavyCommandOptions::default()
        };
        let script = format!(
            "printf '%s|%s' \"$SWARM_HEAVY_TOKEN_HELD\" \"$PATH\" > '{}'",
            marker.display()
        );
        let code = run_heavy_command("sh", &["-c".to_owned(), script], &opts).unwrap();
        assert_eq!(code, 0);

        let recorded = fs::read_to_string(&marker).unwrap();
        assert!(
            recorded.starts_with("1|"),
            "expected token held=1, got {recorded}"
        );
        assert!(
            !recorded.contains(&shims.to_string_lossy().into_owned()),
            "shims dir should not appear in child PATH: {recorded}"
        );

        handle.shutdown().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn run_heavy_command_token_held_skips_broker_only_when_set() {
        let dir = temp_sock_dir("token-held");
        // No broker listens here: a held token must never try to connect.
        let base = HeavyCommandOptions {
            socket_path: dir.join("no-broker.sock"),
            priority: BuildPriority::GateFull,
            worker: "gate".to_owned(),
            run_id: "token-held-run".to_owned(),
            shims_dir: Some(dir.join("shims")),
            token_held: true,
            auto_spawn: false,
            ..HeavyCommandOptions::default()
        };
        let args = ["-c".to_owned(), "exit 3".to_owned()];
        let code = run_heavy_command("sh", &args, &base).unwrap();
        assert_eq!(code, 3);

        let not_held = HeavyCommandOptions {
            token_held: false,
            ..base
        };
        assert!(
            run_heavy_command("sh", &args, &not_held).is_err(),
            "without a held token the broker connection must fail"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_socket_path_honors_swarm_home_and_sun_path_fallback() {
        use std::ffi::OsStr;

        // Explicit SWARM_BROKER_SOCK always wins.
        assert_eq!(
            resolve_socket_path(
                Some(OsStr::new("/tmp/custom.sock")),
                Some(OsStr::new("/tmp/sh")),
                Some(OsStr::new("/Users/dev")),
            ),
            PathBuf::from("/tmp/custom.sock")
        );

        // Short SWARM_HOME uses $SWARM_HOME/broker.sock.
        assert_eq!(
            resolve_socket_path(
                None,
                Some(OsStr::new("/tmp/swarm-pilot")),
                Some(OsStr::new("/Users/dev")),
            ),
            PathBuf::from("/tmp/swarm-pilot/broker.sock")
        );

        // Overlong SWARM_HOME (> 90-byte sun_path) falls back to /tmp/swarm-<uid>/broker.sock,
        // NOT $HOME/.swarm/broker.sock.
        let long_home = format!("/Volumes/{}/swarm-home", "a".repeat(80));
        assert_eq!(
            resolve_socket_path(
                None,
                Some(OsStr::new(&long_home)),
                Some(OsStr::new("/Users/dev")),
            ),
            fallback_socket_path()
        );

        // Without SWARM_HOME, uses $HOME/.swarm/broker.sock.
        assert_eq!(
            resolve_socket_path(None, None, Some(OsStr::new("/Users/dev"))),
            PathBuf::from("/Users/dev/.swarm/broker.sock")
        );
    }

    #[test]
    fn passthrough_allows_swift_format_xcresulttool_and_swift_metadata() {
        let s = |vals: &[&str]| vals.iter().map(|v| (*v).to_owned()).collect::<Vec<_>>();
        assert!(is_passthrough_command(
            "xcrun",
            &s(&["swift-format", "lint", "--strict", "Foo.swift"])
        ));
        assert!(is_passthrough_command(
            "xcrun",
            &s(&[
                "xcresulttool",
                "get",
                "test-results",
                "tests",
                "--path",
                "x.xcresult"
            ])
        ));
        assert!(is_passthrough_command("xcrun", &s(&["mcpbridge"])));
        assert!(is_passthrough_command(
            "swift",
            &s(&[
                "package",
                "--package-path",
                "ios/Packages/App",
                "dump-package"
            ])
        ));
        assert!(is_passthrough_command(
            "swift",
            &s(&[
                "build",
                "--package-path",
                "ios/Packages/App",
                "--show-bin-path"
            ])
        ));
        assert!(!is_passthrough_command(
            "swift",
            &s(&["test", "--package-path", "ios/Packages/App"])
        ));
        assert!(!is_passthrough_command(
            "swift",
            &s(&["build", "--package-path", "ios/Packages/App"])
        ));
        assert!(!is_passthrough_command(
            "xcrun",
            &s(&["xctest", "Foo.xctest"])
        ));
        assert!(is_passthrough_command("cargo", &s(&["fmt", "--all"])));
        assert!(is_passthrough_command(
            "cargo",
            &s(&["fmt", "--all", "--check"])
        ));
        assert!(!is_passthrough_command("cargo", &s(&["test", "--locked"])));
    }

    #[test]
    fn uds_broker_coalesces_duplicate_in_flight_keys_and_exposes_thread_budget() {
        let dir = env::temp_dir().join(format!("swarm-broker-sf-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("broker.sock");
        let server = BrokerServer::bind(BrokerServerConfig {
            socket_path: sock.clone(),
            idle_exit: None,
            base_policy: RunPolicy {
                max_builds: 2,
                self_check: SelfCheckPolicy::Allow,
                max_sc_queue: 4,
            },
        })
        .unwrap();
        let _handle = server.spawn();

        let client = BrokerClient::connect(sock).unwrap();
        let leader_req = AcquireRequest {
            priority: BuildPriority::GateFull,
            cost: 1,
            worker: "gate-1".into(),
            run_id: "r1".into(),
            key: Some("tree-sha-abc:test".into()),
            preemptable: false,
            pid: std::process::id(),
        };
        let AcquireResult::Granted(leader) = client.acquire(&leader_req, Some(2000)).unwrap()
        else {
            panic!("expected leader grant");
        };
        assert!(leader.allocated_threads() >= 1);

        let follower_client = client.clone();
        let follower_thread = thread::spawn(move || {
            let req = AcquireRequest {
                priority: BuildPriority::SelfCheck,
                cost: 1,
                worker: "agent-2".into(),
                run_id: "r1".into(),
                key: Some("tree-sha-abc:test".into()),
                preemptable: true,
                pid: std::process::id(),
            };
            follower_client.acquire(&req, Some(5000)).unwrap()
        });

        let deadline = Instant::now() + Duration::from_secs(4);
        loop {
            let status = client.status().unwrap();
            if status.contains("\"total_coalesced\":1") {
                break;
            }
            assert!(Instant::now() < deadline, "follower did not join: {status}");
            thread::sleep(Duration::from_millis(10));
        }
        leader
            .release_with_summary(0, 120, false, "all_green")
            .unwrap();

        match follower_thread.join().unwrap() {
            AcquireResult::Coalesced {
                exit_code, summary, ..
            } => {
                assert_eq!(exit_code, 0);
                assert_eq!(summary, "all_green");
            }
            AcquireResult::Granted(_) => panic!("expected coalesced response"),
            AcquireResult::Shed { reason, .. } => panic!("unexpected shed: {}", reason.as_str()),
        }
        let status_json = client.status().unwrap();
        assert!(
            status_json.contains("\"total_coalesced\":1"),
            "{status_json}"
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
