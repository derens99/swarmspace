//! Process-group execution, signal handling, and per-run runtime context.

use std::io;
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

/// Set by the SIGINT, SIGTERM, SIGHUP and SIGQUIT handlers. A `StopState`
/// configured to watch process signals checks this flag alongside its
/// per-instance stop flag.
static SIGNAL_STOP: AtomicBool = AtomicBool::new(false);
/// How many stop signals have arrived since the last watching `StopState`
/// was created. The first asks the run to stop; a second makes the signal
/// watcher kill every tracked process group and exit.
static SIGNAL_COUNT: AtomicUsize = AtomicUsize::new(0);
/// The most recent stop signal, for the exit status of a forced exit.
static LAST_SIGNAL: AtomicI32 = AtomicI32::new(0);

/// Set once the standard streams were checked after a stop signal.
static STDIO_CHECKED_AFTER_STOP: AtomicBool = AtomicBool::new(false);

/// How long a process group gets between SIGTERM and SIGKILL when what is
/// left of it is cleaned up after its leader exited.
const REMNANT_GRACE: Duration = Duration::from_millis(500);
/// How long tracked groups get between SIGTERM and SIGKILL on a forced exit.
const FORCED_EXIT_GRACE: Duration = Duration::from_millis(500);

/// A process group this process started with [`spawn_in_group`].
struct SpawnedGroup {
    pgid: i32,
    /// Killed on a forced exit. False for a group nobody waits on, such as a
    /// detached daemon.
    tracked: bool,
}

/// Every group started by [`spawn_in_group`] that has not been reaped through
/// one of the helpers below. A PID that is not in here is never signalled, so
/// a made-up or recycled PID cannot reach an unrelated process.
static GROUPS: Mutex<Vec<SpawnedGroup>> = Mutex::new(Vec::new());

fn groups() -> std::sync::MutexGuard<'static, Vec<SpawnedGroup>> {
    GROUPS.lock().unwrap_or_else(|poison| poison.into_inner())
}

/// Live policy needed by child waits and gate command construction.
pub trait ProcessContext {
    fn stopped(&self) -> bool;
    fn gate_wrapper(&self) -> Option<String>;
    fn gate_sandbox(&self) -> Option<crate::sandbox::GateSandbox>;
}

/// A local cancellation flag with optional process-wide signal monitoring.
#[derive(Debug)]
pub struct StopState {
    stop: AtomicBool,
    watch_signal: bool,
}

impl StopState {
    pub fn new(watch_signal: bool) -> Self {
        if watch_signal {
            SIGNAL_STOP.store(false, Ordering::Relaxed);
            SIGNAL_COUNT.store(0, Ordering::Relaxed);
            STDIO_CHECKED_AFTER_STOP.store(false, Ordering::Relaxed);
            watch_signals();
        }
        Self {
            stop: AtomicBool::new(false),
            watch_signal,
        }
    }

    /// Preserve process-wide cancellation when a nested check needs its own
    /// policy. Only the top-level context may clear a pending signal.
    pub fn nested_check() -> Self {
        watch_signals();
        Self {
            watch_signal: true,
            ..Self::new(false)
        }
    }

    pub fn stopped(&self) -> bool {
        if self.watch_signal && SIGNAL_STOP.load(Ordering::Relaxed) {
            // The first caller to see the signal makes sure the messages
            // printed while stopping have somewhere to go: after SIGHUP the
            // terminal is usually gone.
            if !STDIO_CHECKED_AFTER_STOP.swap(true, Ordering::Relaxed) {
                detach_dead_stdio();
            }
            return true;
        }
        self.stop.load(Ordering::Relaxed)
    }

    /// Request a graceful stop for this run instance only.
    pub fn request_stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

#[cfg(unix)]
mod sys {
    // The same numbers on macOS and Linux, on aarch64 and x86_64.
    pub const SIGHUP: i32 = 1;
    pub const SIGINT: i32 = 2;
    pub const SIGQUIT: i32 = 3;
    pub const SIGKILL: i32 = 9;
    pub const SIGTERM: i32 = 15;

    extern "C" {
        pub fn getpgrp() -> i32;
        pub fn killpg(pgrp: i32, sig: i32) -> i32;
        pub fn kill(pid: i32, sig: i32) -> i32;
        /// `sighandler_t signal(int, sighandler_t)`: the handler is a
        /// pointer-sized function address on every supported target.
        pub fn signal(number: i32, handler: usize) -> usize;
    }
}

/// Install handlers for SIGINT, SIGTERM, SIGHUP (a closed terminal or SSH
/// session) and SIGQUIT. The first signal asks the run to stop, which makes
/// every worker and gate kill its own process group. A second signal does not
/// simply end the process, which would orphan those groups: a watcher thread
/// kills every tracked group first and then exits.
#[cfg(unix)]
pub fn watch_signals() {
    // Only atomics are touched here, so the handler is async-signal-safe.
    extern "C" fn stop(number: i32) {
        LAST_SIGNAL.store(number, Ordering::Relaxed);
        SIGNAL_STOP.store(true, Ordering::Relaxed);
        SIGNAL_COUNT.fetch_add(1, Ordering::Relaxed);
    }
    let handler = stop as extern "C" fn(i32) as usize;
    for number in [sys::SIGINT, sys::SIGTERM, sys::SIGHUP, sys::SIGQUIT] {
        // SAFETY: `stop` has the C signature of a signal handler and only
        // stores to atomics.
        unsafe { sys::signal(number, handler) };
    }
    static WATCHER: std::sync::Once = std::sync::Once::new();
    WATCHER.call_once(|| {
        stdio::remember_terminals();
        let spawned = thread::Builder::new()
            .name("swarm-signals".to_owned())
            .spawn(|| loop {
                thread::sleep(Duration::from_millis(20));
                if SIGNAL_COUNT.load(Ordering::Relaxed) >= 2 {
                    forced_exit();
                }
                // A terminal or pipe can go away at any time, with or
                // without a signal; the run and its cleanup must go on.
                detach_dead_stdio();
            });
        if let Err(error) = spawned {
            eprintln!("swarm: could not start the signal watcher: {error}");
        }
    });
}

#[cfg(not(unix))]
pub fn watch_signals() {}

/// Point standard output and standard error at `/dev/null` once whatever
/// they were connected to is gone: a terminal that hung up (SIGHUP, a closed
/// SSH session) or a pipe whose reader exited.
///
/// `println!` and `eprintln!` panic when the write fails (`EIO`, `EPIPE`;
/// the Rust runtime already ignores SIGPIPE, so there is no signal). A
/// coordinator that panics while stopping would skip publishing the verified
/// tip and leave its exit status at 101. Its results are in the run
/// directory, so losing the messages loses nothing.
///
/// A stream is only ever replaced when it is provably dead, so a live
/// terminal, file or pipe is never silenced: a stream that was a terminal
/// must have stopped being one or report a hangup, and a pipe or socket must
/// report a hangup or an error. Called by the signal watcher on every tick and by the first
/// `StopState::stopped()` that sees a stop signal.
#[cfg(unix)]
pub fn detach_dead_stdio() {
    stdio::detach_dead();
}

#[cfg(not(unix))]
pub fn detach_dead_stdio() {}

#[cfg(unix)]
mod stdio {
    use std::fs::File;
    use std::mem::ManuallyDrop;
    use std::os::unix::fs::FileTypeExt;
    use std::os::unix::io::{AsRawFd, FromRawFd};
    use std::sync::atomic::{AtomicBool, Ordering};

    /// `struct pollfd`: the same layout on macOS and Linux.
    #[repr(C)]
    struct PollFd {
        fd: i32,
        events: i16,
        revents: i16,
    }
    /// `nfds_t` is `unsigned long` on Linux and `unsigned int` on macOS.
    #[cfg(target_os = "linux")]
    type NFds = std::ffi::c_ulong;
    #[cfg(not(target_os = "linux"))]
    type NFds = std::ffi::c_uint;
    // The same values on macOS and Linux.
    const POLLOUT: i16 = 0x0004;
    const POLLERR: i16 = 0x0008;
    const POLLHUP: i16 = 0x0010;
    const POLLNVAL: i16 = 0x0020;

    extern "C" {
        fn poll(fds: *mut PollFd, nfds: NFds, timeout: i32) -> i32;
        fn dup2(old: i32, new: i32) -> i32;
        fn isatty(fd: i32) -> i32;
    }

    /// Whether fd 1 and fd 2 were terminals when the run started.
    static WAS_TERMINAL: [AtomicBool; 2] = [AtomicBool::new(false), AtomicBool::new(false)];
    static DETACHED: [AtomicBool; 2] = [AtomicBool::new(false), AtomicBool::new(false)];

    pub(super) fn remember_terminals() {
        for (slot, fd) in WAS_TERMINAL.iter().zip([1, 2]) {
            // SAFETY: `isatty` only inspects the descriptor.
            slot.store(unsafe { isatty(fd) } == 1, Ordering::Relaxed);
        }
    }

    fn pipe_or_socket(fd: i32) -> bool {
        // SAFETY: the descriptor is only borrowed: `ManuallyDrop` keeps the
        // `File` from closing it.
        let file = ManuallyDrop::new(unsafe { File::from_raw_fd(fd) });
        file.metadata().is_ok_and(|meta| {
            let kind = meta.file_type();
            kind.is_fifo() || kind.is_socket()
        })
    }

    fn dead(index: usize, fd: i32) -> bool {
        if WAS_TERMINAL[index].load(Ordering::Relaxed) {
            // On Linux a terminal that hung up no longer answers terminal
            // requests.
            // SAFETY: `isatty` only inspects the descriptor.
            if unsafe { isatty(fd) } != 1 {
                return true;
            }
            // On macOS it still does (`isatty` stays true after the other
            // side of a pseudo-terminal closed) while every write fails with
            // `EIO`. The hangup shows in `poll`, as it does for a pipe.
        } else if !pipe_or_socket(fd) {
            // A file or a device such as `/dev/null` does not go away.
            return false;
        }
        // macOS reports a hangup only when some event was asked for.
        let mut request = PollFd {
            fd,
            events: POLLOUT,
            revents: 0,
        };
        // SAFETY: `request` is one valid `pollfd`; a zero timeout never blocks.
        let ready = unsafe { poll(&mut request, 1, 0) };
        ready > 0 && request.revents & (POLLERR | POLLHUP | POLLNVAL) != 0
    }

    pub(super) fn detach_dead() {
        for (index, fd) in [(0usize, 1), (1usize, 2)] {
            if DETACHED[index].load(Ordering::Relaxed) || !dead(index, fd) {
                continue;
            }
            if let Ok(null) = std::fs::OpenOptions::new().write(true).open("/dev/null") {
                // SAFETY: both descriptors are valid; `dup2` atomically
                // replaces `fd`, and `null` is closed when it drops.
                if unsafe { dup2(null.as_raw_fd(), fd) } == fd {
                    DETACHED[index].store(true, Ordering::Relaxed);
                }
            }
        }
    }
}

/// A second stop signal arrived: kill what this process started, then leave.
#[cfg(unix)]
fn forced_exit() -> ! {
    use std::io::Write;
    // The terminal may be gone (SIGHUP), so a failed write is not an error.
    let _ = writeln!(
        io::stderr(),
        "swarm: second stop signal; killing agent and test processes and exiting"
    );
    kill_tracked_groups(FORCED_EXIT_GRACE);
    let signal = LAST_SIGNAL.load(Ordering::Relaxed);
    std::process::exit(128 + if signal > 0 { signal } else { sys::SIGINT });
}

/// SIGTERM, a grace period, then SIGKILL for every tracked process group.
/// Used when the process is about to exit without unwinding the run.
#[cfg(unix)]
pub fn kill_tracked_groups(grace: Duration) {
    let pgids: Vec<i32> = groups()
        .iter()
        .filter(|group| group.tracked)
        .map(|group| group.pgid)
        .collect();
    for &pgid in &pgids {
        signal_group(pgid, sys::SIGTERM);
    }
    let deadline = Instant::now() + grace;
    while Instant::now() < deadline && pgids.iter().any(|&pgid| group_alive(pgid)) {
        thread::sleep(Duration::from_millis(10));
    }
    for &pgid in &pgids {
        signal_group(pgid, sys::SIGKILL);
    }
}

#[cfg(not(unix))]
pub fn kill_tracked_groups(_grace: Duration) {}

/// Send `signal` to the group `pgid`. True if the group exists and took it.
#[cfg(unix)]
fn signal_group(pgid: i32, signal: i32) -> bool {
    // Group 0 is the caller's own group and 1 is init: neither is ever a
    // group this process created.
    // SAFETY: `getpgrp` has no preconditions and `killpg` only sends a signal.
    pgid > 1 && pgid != unsafe { sys::getpgrp() } && unsafe { sys::killpg(pgid, signal) } == 0
}

#[cfg(unix)]
fn group_alive(pgid: i32) -> bool {
    // Not `killpg(pgid, 0)` alone: on Linux that still succeeds for a group
    // of killed processes nobody has reaped.
    pgid > 1 && pgid != unsafe { sys::getpgrp() } && swarm_workspace::group_running(pgid)
}

/// Ask the process group led by `pid` to stop (SIGTERM only), or the process
/// itself when it leads no group. Whoever waits on the process escalates. The
/// caller's own group, group 0 and init are never signalled.
#[cfg(unix)]
pub fn request_group_stop(pid: u32) {
    let Ok(pgid) = i32::try_from(pid) else {
        return;
    };
    // SAFETY: `getpgrp` has no preconditions.
    if pgid <= 1 || pgid == unsafe { sys::getpgrp() } {
        return;
    }
    if !signal_group(pgid, sys::SIGTERM) {
        // SAFETY: `kill` only sends a signal, and `pgid` was checked above.
        unsafe { sys::kill(pgid, sys::SIGTERM) };
    }
}

#[cfg(not(unix))]
pub fn request_group_stop(_pid: u32) {}

/// SIGTERM, up to `grace`, then SIGKILL for the process group `pid` leads,
/// given only its number (a PID file, a broker lease): the group may belong
/// to another `swarm` process. `Ok(false)` when no such group is running.
/// `Err` for a number that must never be signalled: group 0 ("my own
/// group"), init, or the caller's own group.
#[cfg(unix)]
pub fn terminate_group_by_pid(pid: u32, grace: Duration) -> io::Result<bool> {
    // SAFETY: `getpgrp` has no preconditions.
    let own_group = unsafe { sys::getpgrp() };
    let pgid = match i32::try_from(pid) {
        Ok(pgid) if pgid > 1 && pgid != own_group => pgid,
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("refusing to signal process group {pid}"),
            ))
        }
    };
    if !signal_group(pgid, sys::SIGTERM) {
        return Ok(false);
    }
    let deadline = Instant::now() + grace;
    while Instant::now() < deadline && group_alive(pgid) {
        thread::sleep(Duration::from_millis(10));
    }
    signal_group(pgid, sys::SIGKILL);
    Ok(true)
}

fn forget_group(pgid: i32) {
    groups().retain(|group| group.pgid != pgid);
}

fn spawned_here(pgid: i32) -> bool {
    groups().iter().any(|group| group.pgid == pgid)
}

fn remember_group(pgid: i32) {
    let mut all = groups();
    all.retain(|group| group.pgid != pgid);
    if all.len() >= 4096 {
        // Entries of children that were reaped outside these helpers.
        #[cfg(unix)]
        all.retain(|group| group.tracked || group_alive(group.pgid));
    }
    all.push(SpawnedGroup {
        pgid,
        tracked: false,
    });
}

/// Mark the group led by `pid` as one to kill on a forced exit. Does nothing
/// for a PID that [`spawn_in_group`] did not return in this process.
pub fn track_group(pid: u32) {
    let Ok(pgid) = i32::try_from(pid) else {
        return;
    };
    if let Some(group) = groups().iter_mut().find(|group| group.pgid == pgid) {
        group.tracked = true;
    }
}

/// The leader of the group `pid` has exited and been reaped: end whatever it
/// left behind (SIGTERM, a short grace, SIGKILL), so a background server an
/// agent or a test started does not outlive it and keep its ports or edit its
/// checkout. Does nothing for a PID that [`spawn_in_group`] did not return in
/// this process, or when nothing is left.
pub fn terminate_group_remnants(pid: u32) {
    let Ok(pgid) = i32::try_from(pid) else {
        return;
    };
    if !spawned_here(pgid) {
        return;
    }
    #[cfg(unix)]
    if signal_group(pgid, sys::SIGTERM) {
        let deadline = Instant::now() + REMNANT_GRACE;
        while Instant::now() < deadline && group_alive(pgid) {
            thread::sleep(Duration::from_millis(10));
        }
        signal_group(pgid, sys::SIGKILL);
    }
    forget_group(pgid);
}

/// Kill the whole group led by `pid`, leader included, without its `Child`
/// handle. Does nothing for a PID that [`spawn_in_group`] did not return in
/// this process. The caller still owns reaping the leader.
pub fn kill_spawned_group(pid: u32) {
    let Ok(pgid) = i32::try_from(pid) else {
        return;
    };
    if !spawned_here(pgid) {
        return;
    }
    #[cfg(unix)]
    if signal_group(pgid, sys::SIGTERM) {
        let deadline = Instant::now() + Duration::from_millis(150);
        while Instant::now() < deadline && group_alive(pgid) {
            thread::sleep(Duration::from_millis(10));
        }
        signal_group(pgid, sys::SIGKILL);
    }
    forget_group(pgid);
}

/// Spawn a command in its own Unix process group (`setpgid(0, 0)`) so the
/// entire process tree can be terminated atomically without a `pgrep` fork race.
#[cfg(unix)]
pub fn spawn_in_group(cmd: &mut Command) -> io::Result<Child> {
    use std::os::unix::process::CommandExt;
    // Let std use posix_spawn when the command has no other pre-exec work.
    let child = cmd.process_group(0).spawn()?;
    if let Ok(pgid) = i32::try_from(child.id()) {
        remember_group(pgid);
    }
    Ok(child)
}

#[cfg(not(unix))]
pub fn spawn_in_group(cmd: &mut Command) -> io::Result<Child> {
    cmd.spawn()
}

/// Terminate a child process and its entire process group (SIGTERM -> brief
/// grace -> SIGKILL), then reap the child.
pub fn kill_group(child: &mut Child) -> io::Result<ExitStatus> {
    #[cfg(unix)]
    {
        if let Ok(pgid) = i32::try_from(child.id()) {
            if pgid > 0 {
                // SAFETY: `pgid` is the positive process group ID created via
                // `setpgid(0, 0)` in `spawn_in_group`.
                unsafe {
                    sys::killpg(pgid, sys::SIGTERM);
                }
                let deadline = Instant::now() + Duration::from_millis(150);
                while Instant::now() < deadline {
                    if let Some(status) = child.try_wait()? {
                        // Ensure no lingering descendants remain in the group.
                        unsafe {
                            sys::killpg(pgid, sys::SIGKILL);
                        }
                        forget_group(pgid);
                        return Ok(status);
                    }
                    thread::sleep(Duration::from_millis(10));
                }
                unsafe {
                    sys::killpg(pgid, sys::SIGKILL);
                }
            }
        }
    }
    let _ = child.kill();
    let status = child.wait();
    if let Ok(pgid) = i32::try_from(child.id()) {
        forget_group(pgid);
    }
    status
}

pub fn wait_limited_with_poll(
    child: &mut Child,
    limit: Option<Duration>,
    ctx: &dyn ProcessContext,
    mut poll: impl FnMut(),
) -> io::Result<Option<ExitStatus>> {
    let started = Instant::now();
    track_group(child.id());
    // Fast checks often finish in a few milliseconds. Back off for long
    // builds so idle workers keep their previous polling overhead.
    let mut delay = Duration::from_millis(2);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                terminate_group_remnants(child.id());
                if !ctx.stopped() {
                    poll();
                }
                return Ok(Some(status));
            }
            Ok(None) => {}
            Err(error) => {
                let _ = kill_group(child);
                return Err(error);
            }
        }
        if ctx.stopped() || limit.is_some_and(|limit| started.elapsed() >= limit) {
            kill_group(child)?;
            return Ok(None);
        }
        poll();
        let sleep = limit.map_or(delay, |d| delay.min(d.saturating_sub(started.elapsed())));
        thread::sleep(sleep);
        delay = (delay * 2).min(Duration::from_millis(50));
    }
}

pub fn command(program: &str, directory: &Path) -> Command {
    let mut cmd = Command::new(program);
    cmd.current_dir(directory);
    for key in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_PREFIX",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_NAMESPACE",
    ] {
        cmd.env_remove(key);
    }
    cmd
}

/// The process for a command that executes code a worker may have written:
/// the test gate, `accept:` and final checks and coverage runs. The caller
/// adds the arguments.
///
/// Without a gate wrapper this is `program` itself. With one (`[gate]
/// wrapper` in `swarm.toml` or `--gate-wrapper`), the command line becomes
/// `sh -c '<wrapper> "$@"' swarm-gate-wrapper <program> <arguments...>`: the
/// wrapper is shell text the user wrote, and the command it must run is
/// appended to it as separate, already-quoted arguments. A gate command
/// `make test` therefore runs as `<wrapper> sh -c 'make test'`, which is the
/// shape OS sandboxes such as `srt`, `sandbox-exec -f <profile>` and `bwrap
/// ... --` expect. The wrapper's exit status is the command's.
pub fn gate_command(ctx: &dyn ProcessContext, program: &str, directory: &Path) -> Command {
    gate_command_with_writable(ctx, program, directory, &[])
}

/// Like [`gate_command`], but additionally permits the sandboxed gate child to
/// write to `extra_writable` paths (such as `SWARM_TEST_MANIFEST` or temp dirs
/// inside the coordinator run directory).
pub fn gate_command_with_writable(
    ctx: &dyn ProcessContext,
    program: &str,
    directory: &Path,
    extra_writable: &[&Path],
) -> Command {
    // The command may leave anything in the checkout, `.git` included. The
    // coordinator never reads Git state from there; what the tests see is
    // rewritten before each command.
    crate::worker_git::prepare_gate_checkout(directory);
    if let Some(wrapper) = ctx.gate_wrapper() {
        let mut cmd = command("sh", directory);
        cmd.arg("-c")
            .arg(format!("{wrapper} \"$@\""))
            .arg("swarm-gate-wrapper")
            .arg(program);
        return cmd;
    }
    if let Some(gate_sb) = ctx.gate_sandbox() {
        if gate_sb.config.mode.is_enabled() {
            let req = crate::sandbox::SandboxRequest {
                role: crate::sandbox::SandboxRole::Gate,
                config: gate_sb.config,
                cwd: directory.to_path_buf(),
                source_repo: gate_sb.source_repo,
                coordinator_dir: gate_sb.coordinator_dir,
                objects_dir: gate_sb.objects_dir,
                integration_dir: None,
                worker_workspace: None,
                notes_file: None,
                extra_writable: extra_writable.iter().map(|p| p.to_path_buf()).collect(),
            };
            match crate::sandbox::build_sandboxed_command(&req, program, &[]) {
                Ok(cmd) => return cmd,
                Err(err) => {
                    eprintln!("swarm: gate sandbox setup failed: {err}");
                    let mut fail = command("sh", directory);
                    fail.arg("-c")
                        .arg(format!(
                            "echo {} >&2; exit 126",
                            swarm_core::util::sh_quote(&format!("swarm sandbox error: {err}"))
                        ))
                        .arg("swarm-sandbox-error")
                        .arg(program);
                    return fail;
                }
            }
        }
    }
    command(program, directory)
}

/// [`gate_command`] for a shell command line: `sh -c <script>` in `directory`,
/// started through the gate wrapper when one is set. Every shell command the
/// coordinator runs for a test, check, calibration probe or goal check goes
/// through here; only runners (the user's own command line) do not.
pub fn gate_shell(ctx: &dyn ProcessContext, script: &str, directory: &Path) -> Command {
    let mut cmd = gate_command(ctx, "sh", directory);
    cmd.args(["-c", script]);
    cmd
}

/// Largest wrapper argument that is hashed into the gate cache key.
const WRAPPER_FILE_MAX: u64 = 1024 * 1024;

// The shared word splitter treats '<' as literal. Mark input redirection
// boundaries before it removes the quotes and escapes that distinguish them.
fn wrapper_words(wrapper: &str) -> Vec<String> {
    let mut input = wrapper.to_owned();
    let mut chars = wrapper.char_indices();
    let mut quote = None;
    let mut word_start = true;
    while let Some((i, c)) = chars.next() {
        match (quote, c) {
            (Some(q), _) if c == q => quote = None,
            (Some('\''), _) => continue,
            (_, '\\') => {
                if matches!(chars.next(), Some((_, '\n'))) {
                    continue;
                }
            }
            (Some(_), _) => continue,
            (None, '\'' | '"') => quote = Some(c),
            (None, '#') if word_start => {
                let _ = chars.find(|&(_, c)| c == '\n');
                continue;
            }
            (None, '<') => input.replace_range(i..i + 1, " "),
            _ => {}
        }
        word_start = matches!(c, ' ' | '\t' | '\n' | '<');
    }
    swarm_core::util::split_shell_words(&input)
}

/// What identifies a gate wrapper to the gate cache: its text and the
/// contents of the files it names. The wrapper is part of what a gate
/// executes, so a verdict reached under one sandbox script or profile must
/// not be reused after that file changed, even when the command line that
/// names it did not.
///
/// The wrapper's first word is hashed when it is a regular file (an absolute
/// path, or a path found relative to `repo`), and so is every later word that
/// names a regular file of at most 1 MiB, such as a profile passed with `-f`.
pub fn gate_wrapper_fingerprint(wrapper: &str, repo: &Path) -> String {
    let mut fingerprint = format!("gate-wrapper={wrapper}");
    let words = wrapper_words(wrapper);
    for (index, word) in words.iter().enumerate() {
        let path = Path::new(word);
        let path = if path.is_absolute() {
            path.to_path_buf()
        } else {
            repo.join(path)
        };
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        if !meta.is_file() || (index > 0 && meta.len() > WRAPPER_FILE_MAX) {
            continue;
        }
        if let Ok(bytes) = std::fs::read(&path) {
            fingerprint.push_str(&format!(
                "|{word}@sha256:{}",
                swarm_core::sha256::sha256_hex(&bytes)
            ));
        }
    }
    fingerprint
}

/// A Git process for `repo`.
///
/// When `repo` is a worker checkout, the process is pointed at the
/// coordinator's own Git directory for it (see [`crate::worker_git`]) and
/// never reads the worker's `.git`. Everywhere else the user's own
/// configuration still applies, minus the settings below, which let a
/// repository-local config file start a command as a side effect of reading
/// the index.
pub fn git_command(repo: &Path) -> Command {
    let mut cmd = swarm_workspace::git::git_command(repo);
    cmd.env("GIT_AUTHOR_NAME", "Swarmspace")
        .env("GIT_AUTHOR_EMAIL", "swarmspace@localhost")
        .env("GIT_COMMITTER_NAME", "Swarmspace")
        .env("GIT_COMMITTER_EMAIL", "swarmspace@localhost");
    crate::worker_git::apply_redirect(&mut cmd, repo);
    cmd
}

pub fn checked(cmd: &mut Command, description: &str) -> io::Result<Output> {
    let output = cmd.output()?;
    if output.status.success() {
        Ok(output)
    } else {
        Err(io::Error::other(format!(
            "{description} failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim(),
        )))
    }
}

pub fn git(repo: &Path, args: &[&str]) -> io::Result<String> {
    let command = format!("git {}", args.join(" "));
    let output = checked(git_command(repo).args(args), &command)?;
    let value = String::from_utf8(output.stdout).map_err(io::Error::other)?;
    Ok(value.trim_end_matches('\n').to_owned())
}

/// History queries during inspection or recovery must not fetch missing objects.
pub fn read_git(repo: &Path, args: &[&str]) -> io::Result<String> {
    let out = checked(
        git_command(repo)
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_NO_REPLACE_OBJECTS", "1")
            .args(args),
        "read Git history",
    )?;
    Ok(String::from_utf8(out.stdout)
        .map_err(io::Error::other)?
        .trim_end_matches('\n')
        .to_owned())
}

/// A repo-local executable preference never replaces an explicit path.
pub fn codex_path(repo: &Path) -> Option<String> {
    git(repo, &["config", "--local", "--get", "swarm.codexPath"])
        .ok()
        .filter(|path| Path::new(path).is_absolute())
}

/// Ensure `commit` (which may have been created inside a standalone persistent
/// slot worktree such as `gate/tree` that reads `objects_git` via alternates)
/// is present in `objects_git` before updating refs in or publishing from
/// `objects_git`.
///
/// Fast-paths via `git cat-file -e` when `objects_git` already has the commit
/// (including linked worktrees that share `objects_git`'s object store).
pub fn sync_commit_to_objects(
    objects_git: &Path,
    source_tree: &Path,
    commit: &str,
) -> io::Result<()> {
    if commit.is_empty() {
        return Ok(());
    }
    let present = git_command(objects_git)
        .args(["cat-file", "-e", &format!("{commit}^{{commit}}")])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?
        .success();
    if present {
        return Ok(());
    }
    // A checkout with a coordinator Git directory is known by the path it
    // was created with.
    let source = if crate::worker_git::redirect_for(source_tree).is_some() {
        source_tree.to_path_buf()
    } else {
        std::fs::canonicalize(source_tree).unwrap_or_else(|_| source_tree.to_path_buf())
    };
    git(&source, &["update-ref", "refs/swarm/sync-out", commit])?;
    let fetch_res = checked(
        git_command(objects_git)
            .args([
                "fetch",
                "--no-tags",
                "--no-write-fetch-head",
                "--no-auto-maintenance",
                "--",
            ])
            // Never the checkout itself: test code may have rewritten its
            // `.git`, and `git upload-pack` would run inside it.
            .arg(crate::worker_git::fetch_source(&source))
            .arg("refs/swarm/sync-out"),
        "sync worktree commit into isolated object store",
    );
    let _ = git_command(&source)
        .args(["update-ref", "-d", "refs/swarm/sync-out"])
        .output();
    fetch_res?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Stdio;

    impl ProcessContext for StopState {
        fn stopped(&self) -> bool {
            StopState::stopped(self)
        }
        fn gate_wrapper(&self) -> Option<String> {
            None
        }
        fn gate_sandbox(&self) -> Option<crate::sandbox::GateSandbox> {
            None
        }
    }

    #[test]
    fn the_wrapper_fingerprint_follows_the_files_the_wrapper_names() {
        let dir = std::env::temp_dir().join(format!(
            "swarm-wrapper-fp-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        let repo = dir.join("repo");
        std::fs::create_dir_all(repo.join("tools")).unwrap();
        let script = dir.join("sandbox.sh");
        let profile = repo.join("tools/gate.sb");
        std::fs::write(&script, "#!/bin/sh\nexec \"$@\"\n").unwrap();
        std::fs::write(&profile, "(allow default)\n").unwrap();

        // No file named: the text alone, whatever the repository holds.
        assert_eq!(gate_wrapper_fingerprint("srt", &repo), "gate-wrapper=srt");

        // An absolute script as a later word, and a profile found relative
        // to the repository, are both hashed.
        let wrapper = format!("sh '{}' -f tools/gate.sb", script.display());
        let before = gate_wrapper_fingerprint(&wrapper, &repo);
        assert!(
            before.starts_with(&format!("gate-wrapper={wrapper}|")),
            "{before}"
        );
        assert_eq!(before.matches("@sha256:").count(), 2, "{before}");
        assert_eq!(before, gate_wrapper_fingerprint(&wrapper, &repo));
        std::fs::write(&script, "#!/bin/sh\nexit 7\n").unwrap();
        let script_changed = gate_wrapper_fingerprint(&wrapper, &repo);
        assert_ne!(before, script_changed);
        std::fs::write(&profile, "(deny default)\n").unwrap();
        assert_ne!(script_changed, gate_wrapper_fingerprint(&wrapper, &repo));

        // A nonbreaking space stays in the profile name even without quotes.
        let profile = repo.join("tools/team\u{a0}gate.sb");
        let wrapper = "srt -f tools/team\u{a0}gate.sb";
        std::fs::write(&profile, "(allow default)\n").unwrap();
        let before = gate_wrapper_fingerprint(wrapper, &repo);
        std::fs::write(&profile, "(deny default)\n").unwrap();
        assert_ne!(before, gate_wrapper_fingerprint(wrapper, &repo));

        // The program itself, found relative to the repository.
        std::fs::write(repo.join("tools/wrap"), "one").unwrap();
        let first = gate_wrapper_fingerprint("tools/wrap --strict", &repo);
        let commented = "# sandbox policy\ntools/wrap --strict";
        let before_commented = gate_wrapper_fingerprint(commented, &repo);
        let continued = "tools/\\\nwrap --strict";
        let before_continued = gate_wrapper_fingerprint(continued, &repo);
        std::fs::write(repo.join("tools/wrap"), "two").unwrap();
        assert_ne!(before_commented, gate_wrapper_fingerprint(commented, &repo));
        assert_ne!(before_continued, gate_wrapper_fingerprint(continued, &repo));
        assert_ne!(
            first,
            gate_wrapper_fingerprint("tools/wrap --strict", &repo)
        );

        // Input redirection separates the executable and input even without spaces.
        for wrapper in ["tools/wrap<tools/gate.sb", "tools/wrap <tools/gate.sb"] {
            let before = gate_wrapper_fingerprint(wrapper, &repo);
            assert_eq!(before.matches("@sha256:").count(), 2, "{before}");
            std::fs::write(repo.join("tools/wrap"), wrapper).unwrap();
            assert_ne!(before, gate_wrapper_fingerprint(wrapper, &repo));
        }

        // A later argument over 1 MiB is not read; a directory never is.
        std::fs::write(dir.join("big"), vec![0u8; 1024 * 1024 + 1]).unwrap();
        let big = format!(
            "srt --data '{}' --dir '{}'",
            dir.join("big").display(),
            repo.display()
        );
        assert_eq!(
            gate_wrapper_fingerprint(&big, &repo),
            format!("gate-wrapper={big}")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wrapper_input_redirection_respects_shell_quoting() {
        assert_eq!(
            wrapper_words("# ignored '\n'a<b'<\"c<d\" e\\<f"),
            ["a<b", "c<d", "e<f"]
        );
    }

    #[cfg(unix)]
    #[test]
    fn kill_group_terminates_descendants_without_fork_race() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "sleep 60 & sleep 60 & wait"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut child = spawn_in_group(&mut cmd).unwrap();
        // Give the shell a moment to fork both background sleeps.
        thread::sleep(Duration::from_millis(100));
        let started = Instant::now();
        let status = kill_group(&mut child).unwrap();
        assert!(!status.success());
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[cfg(unix)]
    fn pid_alive(pid: &str) -> bool {
        Command::new("kill")
            .args(["-0", pid])
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    }

    #[cfg(unix)]
    #[test]
    fn a_clean_exit_takes_the_rest_of_the_process_group_with_it() {
        let ctx = StopState::new(false);
        let dir = std::env::temp_dir().join(format!("swarm-remnant-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let pid_file = dir.join("server.pid");
        // A "dev server" left in the background by a command that then exits 0.
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "sleep 300 & echo $! > \"$0\"; exit 0"])
            .arg(&pid_file)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut child = spawn_in_group(&mut cmd).unwrap();
        let status =
            wait_limited_with_poll(&mut child, Some(Duration::from_secs(30)), &ctx, || {}).unwrap();
        assert!(status.is_some_and(|status| status.success()));
        let server = std::fs::read_to_string(&pid_file).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while pid_alive(server.trim()) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        assert!(!pid_alive(server.trim()), "the background server survived");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn only_groups_this_process_spawned_are_ever_signalled() {
        // A process in its own group that these helpers did not spawn.
        use std::os::unix::process::CommandExt;
        let mut stranger = Command::new("sleep")
            .arg("300")
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        track_group(stranger.id());
        terminate_group_remnants(stranger.id());
        kill_spawned_group(stranger.id());
        thread::sleep(Duration::from_millis(100));
        assert!(
            stranger.try_wait().unwrap().is_none(),
            "a foreign group was killed"
        );
        let _ = stranger.kill();
        let _ = stranger.wait();

        // One they did spawn is killed, leader included.
        let mut cmd = Command::new("sleep");
        cmd.arg("300")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut own = spawn_in_group(&mut cmd).unwrap();
        kill_spawned_group(own.id());
        assert!(!own.wait().unwrap().success());
    }

    #[cfg(unix)]
    #[test]
    fn wait_limited_stops_on_context_stop() {
        let ctx = StopState::new(false);
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "sleep 60"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut child = spawn_in_group(&mut cmd).unwrap();
        ctx.request_stop();
        let started = Instant::now();
        let status =
            wait_limited_with_poll(&mut child, Some(Duration::from_secs(30)), &ctx, || {}).unwrap();
        assert!(status.is_none());
        assert!(started.elapsed() < Duration::from_secs(5));
    }
}
