//! Live worker intervention controls: kill a worker, ask for a clean-slate
//! rescue, and inspect the diff of a block.
//!
//! Intervention state lives in small marker files under
//! `<run-dir>/coordinator/<agent>/`, so the process requesting it (such as
//! `swarm viz --serve`) does not need to share memory with the process running
//! the swarm. That directory is separate from `<run-dir>/<agent>/`, which the
//! worker itself can write: a worker must not be able to choose which process
//! group gets killed, or to ask for its own rescue.

use std::fs;
use std::io::{self, Read, Write};
use std::path::Path;
#[cfg(not(target_os = "macos"))]
use std::process::Command;
use std::process::Stdio;
use std::time::{Duration, Instant};
use swarm_workspace::nofollow::{append_no_follow, DirHandle};

use crate::json::json_escape;
use crate::process::git_command;
use crate::worker_git::STATE_DIR;

const PID_FILE: &str = "worker.pid";
const KILLED_MARKER: &str = "control-killed";
const RESCUE_MARKER: &str = "control-rescue";

/// True when `agent` is a plain directory name: non-empty ASCII alphanumerics,
/// `-`, and `_` only, so it cannot escape the run directory.
pub fn is_safe_agent_id(agent: &str) -> bool {
    !agent.is_empty()
        && agent != STATE_DIR
        && agent
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// What the process table says about a PID's start time. A kill or a reclaim
/// may treat `Gone` as "not running", but never `Unknown`.
#[derive(Debug, PartialEq, Eq)]
pub enum StartLookup {
    /// The process exists; this is its start token.
    Token(String),
    /// No process has this PID.
    Gone,
    /// The PID may name a live process whose start time cannot be read, so it
    /// cannot be identified.
    Unknown,
}

/// A token that changes when a PID is reused: the process's start time, from
/// `/proc` where it exists and from `ps` elsewhere. `None` if `pid` is not
/// running or its start time cannot be read.
pub fn process_start_token(pid: u32) -> Option<String> {
    match start_lookup(pid) {
        StartLookup::Token(token) => Some(token),
        StartLookup::Gone | StartLookup::Unknown => None,
    }
}

/// [`process_start_token`], keeping "gone" apart from "cannot be read". On
/// macOS that is libproc's answer; elsewhere `/proc` or `ps` answers nothing
/// for a process that is gone, which is taken as gone, as it always was.
pub fn start_lookup(pid: u32) -> StartLookup {
    #[cfg(target_os = "macos")]
    {
        use swarm_workspace::proc_table::{lookup, start_time, Lookup};
        match lookup(pid) {
            Lookup::Gone => StartLookup::Gone,
            Lookup::Unreadable => StartLookup::Unknown,
            // The same text `ps` gives, so a record an older build wrote still matches.
            Lookup::Found(_) => match start_time(pid) {
                Some(started) => StartLookup::Token(format!("lstart:{started}")),
                None => StartLookup::Unknown,
            },
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        match proc_start_token(pid) {
            Some(token) => StartLookup::Token(token),
            None => StartLookup::Gone,
        }
    }
}

/// The start token from `/proc` where it exists, and from `ps` elsewhere.
#[cfg(not(target_os = "macos"))]
fn proc_start_token(pid: u32) -> Option<String> {
    if let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat")) {
        // `pid (comm) state ppid ...`: `comm` may contain spaces and `)`.
        let after = &stat[stat.rfind(')')? + 1..];
        let ticks = after.split_whitespace().nth(19)?;
        return ticks
            .bytes()
            .all(|b| b.is_ascii_digit())
            .then(|| format!("ticks:{ticks}"));
    }
    let output = Command::new("ps")
        .args(["-o", "lstart=", "-p", &pid.to_string()])
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let started: Vec<&str> = std::str::from_utf8(&output.stdout)
        .ok()?
        .split_whitespace()
        .collect();
    (!started.is_empty()).then(|| format!("lstart:{}", started.join(" ")))
}

/// Record the process-group leader PID of the worker owning `agent_dir`,
/// together with its start time so a recycled PID is never mistaken for it.
pub fn write_worker_pid(agent_dir: &Path, pid: u32) -> io::Result<()> {
    let start = process_start_token(pid).unwrap_or_default();
    worker_state(agent_dir, true)?.write_file_at(
        PID_FILE,
        format!("{pid}\t{start}\n").as_bytes(),
        false,
    )
}

fn control_file(dir: &DirHandle, name: &str) -> io::Result<fs::File> {
    use std::os::unix::fs::MetadataExt;
    let file = dir.open_file_at(name)?;
    if file.metadata()?.nlink() != 1 {
        return Err(io::Error::other(format!(
            "unexpected link count for {name}"
        )));
    }
    Ok(file)
}

/// The PID and start token saved by `write_worker_pid`.
fn read_worker_record(dir: &DirHandle) -> Option<(u32, String)> {
    let mut text = String::new();
    control_file(dir, PID_FILE)
        .ok()?
        .read_to_string(&mut text)
        .ok()?;
    let line = text.lines().next()?;
    let (pid, start) = line.split_once('\t').unwrap_or((line, ""));
    let pid: u32 = pid.trim().parse().ok().filter(|pid| *pid > 0)?;
    Some((pid, start.trim().to_owned()))
}

/// The PID saved by `write_worker_pid`, if any.
pub fn read_worker_pid(agent_dir: &Path) -> Option<u32> {
    read_worker_record(&worker_state(agent_dir, false).ok()?).map(|(pid, _)| pid)
}

/// Forget the worker PID, typically once the worker has exited.
pub fn remove_worker_pid(agent_dir: &Path) {
    if let Ok(dir) = worker_state(agent_dir, false) {
        let _ = dir.remove_at(PID_FILE);
    }
}

/// True once `kill_worker` has been called for the worker owning `agent_dir`.
pub fn is_worker_killed(agent_dir: &Path) -> bool {
    worker_state(agent_dir, false)
        .and_then(|dir| control_file(&dir, KILLED_MARKER))
        .is_ok()
}

/// Mark `agent` as killed and terminate its process group if it is running.
///
/// The group is signalled only when the recorded PID still belongs to the
/// process that was recorded: after a coordinator crash the PID file can
/// outlive the worker, and the PID may since have been given to something
/// unrelated.
pub fn kill_worker(run_dir: &Path, agent: &str) -> io::Result<String> {
    let dir = existing_agent_dir(run_dir, agent, true)?;
    // The marker comes first so the runtime sees why the worker exited.
    dir.write_file_at(KILLED_MARKER, b"", false)?;
    let message = match read_worker_record(&dir) {
        Some((pid, recorded)) => match start_lookup(pid) {
            StartLookup::Gone => {
                let _ = dir.remove_at(PID_FILE);
                format!("marked {agent} as killed; process group {pid} was not running")
            }
            // Not known to be gone, and not identifiable: refuse, as the PID
            // might still belong to the worker.
            StartLookup::Unknown => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "refusing to signal process group {pid} for {agent}: its process table \
                         entry cannot be read, so it cannot be identified; {agent} is marked as killed"
                    ),
                ));
            }
            StartLookup::Token(current) if current != recorded => {
                let _ = dir.remove_at(PID_FILE);
                let why = if recorded.is_empty() {
                    "no start time was recorded for it, so it cannot be told apart from \
                     an unrelated process"
                } else {
                    "that PID now belongs to a different process than the worker that \
                     was recorded (the PID was reused)"
                };
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "refusing to signal process group {pid} for {agent}: {why}; \
                         {agent} is marked as killed"
                    ),
                ));
            }
            StartLookup::Token(_) if terminate_process_group(pid)? => {
                let _ = dir.remove_at(PID_FILE);
                format!("killed {agent} (process group {pid})")
            }
            StartLookup::Token(_) => {
                let _ = dir.remove_at(PID_FILE);
                format!("marked {agent} as killed; process group {pid} was not running")
            }
        },
        None => format!("marked {agent} as killed; no worker PID recorded"),
    };
    let _ = append_event(run_dir, "worker_killed", agent, &message);
    Ok(message)
}

/// Ask the runtime to start a clean-slate rescue of `agent`, optionally
/// steered by `hint`. A newer request replaces an unconsumed one.
pub fn request_rescue(run_dir: &Path, agent: &str, hint: Option<&str>) -> io::Result<String> {
    let dir = existing_agent_dir(run_dir, agent, true)?;
    let hint = hint.map_or("", str::trim);
    {
        let _lock = rescue_lock(&dir)?;
        dir.write_file_at(RESCUE_MARKER, hint.as_bytes(), false)?;
    }
    let _ = append_event(run_dir, "rescue_requested", agent, hint);
    Ok(if hint.is_empty() {
        format!("rescue requested for {agent}")
    } else {
        format!("rescue requested for {agent} with a steering hint")
    })
}

/// Take a pending rescue request, returning its hint (possibly empty). Each
/// request is returned to exactly one caller.
pub fn consume_rescue_request(agent_dir: &Path) -> Option<String> {
    let dir = worker_state(agent_dir, false).ok()?;
    let _lock = rescue_lock(&dir).ok()?;
    let mut hint = Vec::new();
    control_file(&dir, RESCUE_MARKER)
        .ok()?
        .read_to_end(&mut hint)
        .ok()?;
    dir.remove_at(RESCUE_MARKER).ok()?;
    Some(String::from_utf8_lossy(&hint).into_owned())
}

// Serialize replacement with read-and-remove across processes. Lock a stable
// sibling because each request replaces the marker inode.
fn rescue_lock(dir: &DirHandle) -> io::Result<fs::File> {
    const LOCK: &str = ".control-rescue.lock";
    let file = match dir.create_new_at(LOCK) {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => control_file(dir, LOCK)?,
        result => result?,
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    while !swarm_workspace::disk::try_flock_exclusive(&file)? {
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("timed out waiting for {LOCK}"),
            ));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    Ok(file)
}

/// `git show --stat -p` for `commit`, looked up in `repo` and then in the run's
/// isolated object store, which holds blocks that were never published. The
/// result is at most `max_bytes` long.
pub fn read_block_diff(
    repo: &Path,
    run_dir: Option<&Path>,
    commit: &str,
    max_bytes: usize,
) -> io::Result<String> {
    // Hex only: rejects options such as `--output=...` and revision syntax.
    if !(4..=64).contains(&commit.len()) || !commit.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "commit must be a hexadecimal object id (4-64 characters)",
        ));
    }
    let diff = git_show(repo, commit).or_else(|repo_err| {
        match run_dir.map(|dir| dir.join("objects.git")) {
            Some(store) if store.is_dir() => git_show(&store, commit).map_err(|_| repo_err),
            _ => Err(repo_err),
        }
    })?;
    Ok(clip_diff(diff, max_bytes))
}

fn git_show(repo: &Path, commit: &str) -> io::Result<String> {
    let output = git_command(repo)
        // Never run diff drivers configured by the repository.
        .args(["show", "--stat", "-p", "--no-color"])
        .args(["--no-ext-diff", "--no-textconv"])
        .args(["--end-of-options", commit, "--"])
        .stdin(Stdio::null())
        .output()?;
    if !output.status.success() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "cannot show commit {commit}: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ),
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Cut `diff` to at most `max_bytes`, between lines when possible, and say so
/// if there is room for the notice.
fn clip_diff(mut diff: String, max_bytes: usize) -> String {
    const NOTICE: &str = "\n[diff truncated]\n";
    if diff.len() <= max_bytes {
        return diff;
    }
    let notice = if max_bytes > NOTICE.len() { NOTICE } else { "" };
    let mut end = max_bytes - notice.len();
    while !diff.is_char_boundary(end) {
        end -= 1;
    }
    if let Some(newline) = diff[..end].rfind('\n') {
        end = newline;
    }
    diff.truncate(end);
    diff.push_str(notice);
    diff
}

fn worker_state(agent_dir: &Path, create: bool) -> io::Result<DirHandle> {
    let run = agent_dir
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let agent = agent_dir
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    existing_agent_dir(run, agent, create)
}

// The worker directory establishes membership only. Resolve coordinator state
// independently beneath the same pinned run root.
fn existing_agent_dir(run_dir: &Path, agent: &str, create: bool) -> io::Result<DirHandle> {
    if !is_safe_agent_id(agent) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid agent id: {agent}"),
        ));
    }
    let root = DirHandle::open(run_dir)?;
    root.open_dir_at(agent).map_err(|_| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("no such agent in this run: {agent}"),
        )
    })?;
    root.descend(&Path::new(STATE_DIR).join(agent), create)
}

#[cfg(test)]
fn unique_name(stem: &str) -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!("{stem}.{}-{nanos}", std::process::id())
}

/// Append an intervention event, stamped with the latest time already in the
/// log because the run's own clock belongs to another process.
fn append_event(run_dir: &Path, event: &str, agent: &str, detail: &str) -> io::Result<()> {
    let path = run_dir.join("events.jsonl");
    let mut events = String::new();
    if let Ok(mut file) = control_file(&DirHandle::open(run_dir)?, "events.jsonl") {
        file.read_to_string(&mut events)?;
    }
    let t_ms = events
        .lines()
        .rev()
        .find_map(|line| {
            let rest = line.strip_prefix("{\"t_ms\":")?;
            rest.split(',').next()?.parse::<u64>().ok()
        })
        .unwrap_or(0);
    let line = format!(
        "{{\"t_ms\":{t_ms},\"event\":\"{event}\",\"agent\":\"{}\",\"detail\":\"{}\"}}\n",
        json_escape(agent),
        json_escape(detail)
    );
    append_no_follow(&path)?.write_all(line.as_bytes())
}

/// SIGTERM, brief grace, then SIGKILL for the process group led by `pid`.
/// Returns false if no such group is running.
///
/// `crate::process::kill_group` needs the `Child` handle, which only the
/// process that spawned the worker has; this does the same from a bare PID.
#[cfg(unix)]
pub(crate) fn terminate_process_group(pid: u32) -> io::Result<bool> {
    crate::process::terminate_group_by_pid(pid, std::time::Duration::from_millis(150))
}

#[cfg(not(unix))]
pub(crate) fn terminate_process_group(_pid: u32) -> io::Result<bool> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "killing a worker by PID is only supported on Unix",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worker_git::ensure_state_dir;
    use std::os::unix::fs::symlink;
    use std::path::PathBuf;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(unique_name(&format!("swarm-control-{tag}")));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn autonomy_controls_reject_symlink_agent() {
        let run = temp_dir("agent-link");
        let outside = temp_dir("outside");
        symlink(&outside, run.join("agent-1")).unwrap();
        assert!(kill_worker(&run, "agent-1").is_err());
        assert!(request_rescue(&run, "agent-1", None).is_err());
        assert!(!run.join(STATE_DIR).exists());
        assert!(!run.join("events.jsonl").exists());
        fs::remove_dir_all(run).unwrap();
        fs::remove_dir_all(outside).unwrap();
    }

    #[test]
    fn autonomy_controls_pin_state_across_directory_swap() {
        let run = temp_dir("swap");
        let agent = run.join("agent-1");
        fs::create_dir(&agent).unwrap();
        let dir = existing_agent_dir(&run, "agent-1", true).unwrap();
        let state = run.join(STATE_DIR).join("agent-1");
        let saved = run.join("saved");
        fs::rename(&state, &saved).unwrap();
        symlink(&agent, &state).unwrap();
        fs::write(agent.join(PID_FILE), "4242").unwrap();
        dir.write_file_at(KILLED_MARKER, b"", false).unwrap();
        assert!(saved.join(KILLED_MARKER).is_file());
        assert!(!agent.join(KILLED_MARKER).exists());
        assert_eq!(read_worker_pid(&agent), None);
        remove_worker_pid(&agent);
        assert!(agent.join(PID_FILE).is_file());
        assert!(kill_worker(&run, "agent-1").is_err());
        assert!(request_rescue(&run, "agent-1", None).is_err());
        fs::remove_dir_all(run).unwrap();
    }

    #[test]
    fn autonomy_controls_never_follow_control_links() {
        let run = temp_dir("links");
        let agent = run.join("agent-1");
        fs::create_dir(&agent).unwrap();
        let state = ensure_state_dir(&agent).unwrap();
        let target = agent.join("target");
        fs::write(&target, "4242").unwrap();
        for name in [PID_FILE, KILLED_MARKER, RESCUE_MARKER] {
            symlink(&target, state.join(name)).unwrap();
        }
        symlink(&target, run.join("events.jsonl")).unwrap();
        assert_eq!(read_worker_pid(&agent), None);
        assert!(!is_worker_killed(&agent));
        assert_eq!(consume_rescue_request(&agent), None);
        assert!(kill_worker(&run, "agent-1")
            .unwrap()
            .contains("no worker PID"));
        assert!(is_worker_killed(&agent));
        request_rescue(&run, "agent-1", Some("new")).unwrap();
        assert_eq!(consume_rescue_request(&agent).as_deref(), Some("new"));
        write_worker_pid(&agent, std::process::id()).unwrap();
        assert_eq!(read_worker_pid(&agent), Some(std::process::id()));
        assert_eq!(fs::read_to_string(target).unwrap(), "4242");
        fs::remove_dir_all(run).unwrap();
    }

    #[test]
    fn agent_ids_are_sanitized() {
        for good in ["agent-1", "a", "Agent_2"] {
            assert!(is_safe_agent_id(good), "{good}");
        }
        for bad in [
            "",
            ".",
            "..",
            "a/b",
            "../a",
            "a b",
            "a\n",
            "a\\b",
            "é",
            "a.b",
            "coordinator",
        ] {
            assert!(!is_safe_agent_id(bad), "{bad:?}");
        }
        let dir = temp_dir("ids");
        let err = kill_worker(&dir, "..").unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        let err = request_rescue(&dir, "agent-9", None).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn pid_and_rescue_round_trip() {
        let run = temp_dir("roundtrip");
        let agent = run.join("agent-1");
        fs::create_dir_all(&agent).unwrap();

        assert_eq!(read_worker_pid(&agent), None);
        write_worker_pid(&agent, 4242).unwrap();
        assert_eq!(read_worker_pid(&agent), Some(4242));
        remove_worker_pid(&agent);
        assert_eq!(read_worker_pid(&agent), None);

        assert_eq!(consume_rescue_request(&agent), None);
        request_rescue(&run, "agent-1", Some("try the other parser")).unwrap();
        assert_eq!(
            consume_rescue_request(&agent).as_deref(),
            Some("try the other parser")
        );
        assert_eq!(consume_rescue_request(&agent), None);
        request_rescue(&run, "agent-1", None).unwrap();
        assert_eq!(consume_rescue_request(&agent).as_deref(), Some(""));
        assert_eq!(fs::read_dir(&agent).unwrap().count(), 0);

        let events = fs::read_to_string(run.join("events.jsonl")).unwrap();
        assert_eq!(events.matches("\"event\":\"rescue_requested\"").count(), 2);
        let _ = fs::remove_dir_all(&run);
    }

    #[cfg(unix)]
    #[test]
    fn kill_worker_terminates_the_recorded_process_group() {
        use std::os::unix::process::ExitStatusExt;
        use std::process::Command;

        let run = temp_dir("kill");
        let agent = run.join("agent-1");
        fs::create_dir_all(&agent).unwrap();
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "sleep 60 & wait"]).stdin(Stdio::null());
        let mut child = crate::process::spawn_in_group(&mut cmd).unwrap();
        write_worker_pid(&agent, child.id()).unwrap();

        assert!(!is_worker_killed(&agent));
        let message = kill_worker(&run, "agent-1").unwrap();
        assert!(message.starts_with("killed agent-1"), "{message}");
        assert!(child.wait().unwrap().signal().is_some());
        assert!(is_worker_killed(&agent));
        assert_eq!(read_worker_pid(&agent), None);
        let events = fs::read_to_string(run.join("events.jsonl")).unwrap();
        assert!(events.contains("\"event\":\"worker_killed\""));

        // Without a PID the marker is still written, and dangerous PIDs are refused.
        assert!(kill_worker(&run, "agent-1")
            .unwrap()
            .contains("no worker PID"));
        write_worker_pid(&agent, 1).unwrap();
        assert!(kill_worker(&run, "agent-1").is_err());
        let _ = fs::remove_dir_all(&run);
    }

    #[cfg(unix)]
    #[test]
    fn kill_worker_refuses_a_recycled_or_worker_written_pid() {
        use std::process::Command;

        let run = temp_dir("pid-identity");
        let agent = run.join("agent-1");
        fs::create_dir_all(&agent).unwrap();
        // A live process group that is NOT the recorded worker.
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "sleep 60"]).stdin(Stdio::null());
        let mut bystander = crate::process::spawn_in_group(&mut cmd).unwrap();
        let pid = bystander.id();

        // A stale record: same PID, start time of some earlier process.
        let state = ensure_state_dir(&agent).unwrap();
        fs::write(
            state.join(PID_FILE),
            format!("{pid}\tlstart:Thu Jan 1 00:00:00 1970\n"),
        )
        .unwrap();
        let err = kill_worker(&run, "agent-1").unwrap_err();
        assert!(err.to_string().contains("refusing to signal"), "{err}");
        assert!(err.to_string().contains("reused"), "{err}");
        assert!(bystander.try_wait().unwrap().is_none(), "bystander died");
        assert!(is_worker_killed(&agent));

        // A record with no identity at all is refused as well.
        fs::write(state.join(PID_FILE), format!("{pid}\n")).unwrap();
        let err = kill_worker(&run, "agent-1").unwrap_err();
        assert!(err.to_string().contains("no start time"), "{err}");
        assert!(bystander.try_wait().unwrap().is_none(), "bystander died");

        // A PID file the worker writes in its own directory is never read.
        fs::write(agent.join(PID_FILE), format!("{pid}\n")).unwrap();
        fs::write(agent.join(KILLED_MARKER), "").unwrap();
        assert_eq!(read_worker_pid(&agent), None);
        assert!(kill_worker(&run, "agent-1")
            .unwrap()
            .contains("no worker PID"));
        assert!(bystander.try_wait().unwrap().is_none(), "bystander died");

        // The genuine record still works.
        write_worker_pid(&agent, pid).unwrap();
        assert!(kill_worker(&run, "agent-1").unwrap().starts_with("killed"));
        let _ = bystander.wait();
        let _ = fs::remove_dir_all(&run);
    }

    #[test]
    fn block_diff_reads_commits_and_rejects_unsafe_revs() {
        let repo = temp_dir("diff");
        let run_git = |args: &[&str]| {
            let out = git_command(&repo).args(args).output().unwrap();
            assert!(out.status.success(), "{args:?}: {out:?}");
            String::from_utf8(out.stdout).unwrap().trim().to_owned()
        };
        run_git(&["init", "--quiet"]);
        fs::write(repo.join("a.txt"), "hello diff é\n".repeat(50)).unwrap();
        run_git(&["add", "--all"]);
        run_git(&["commit", "--quiet", "-m", "add a"]);
        let sha = run_git(&["rev-parse", "HEAD"]);

        let full = read_block_diff(&repo, None, &sha, 1 << 20).unwrap();
        assert!(full.contains("a.txt") && full.contains("+hello diff"));
        for max in [0, 5, 100, 333] {
            let clipped = read_block_diff(&repo, None, &sha, max).unwrap();
            assert!(clipped.len() <= max, "{max}: {}", clipped.len());
        }
        assert!(read_block_diff(&repo, None, &sha, 333)
            .unwrap()
            .ends_with("[diff truncated]\n"));

        for bad in [
            "",
            "abc",
            "HEAD",
            "--output=x",
            "abcd..ef01",
            "abcd^",
            "abcd ef",
        ] {
            let err = read_block_diff(&repo, None, bad, 100).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput, "{bad:?}");
        }
        assert!(read_block_diff(&repo, None, "deadbeef", 100).is_err());

        // A commit missing from `repo` is found in `<run-dir>/objects.git`.
        let run = temp_dir("diff-run");
        let store = run.join("objects.git");
        run_git(&["clone", "--quiet", "--bare", ".", store.to_str().unwrap()]);
        let elsewhere = run.join("no-such-repo");
        let found = read_block_diff(&elsewhere, Some(&run), &sha, 1 << 20).unwrap();
        assert_eq!(found, full);
        let _ = fs::remove_dir_all(&repo);
        let _ = fs::remove_dir_all(&run);
    }
}
