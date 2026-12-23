//! The per-user list of runs started from the command line.
//!
//! `swarm mcp` only acts on run directories it knows. Runs it starts itself
//! are in its own data directory; runs started with `swarm run`, `swarm
//! resume`, `swarm goal --execute` or Autopilot are recorded here, in
//! `$SWARM_HOME/runs.tsv` (`~/.swarm/runs.tsv`), so the server can find them
//! while any other directory is still refused.
//!
//! A run is identified by the canonical path of its directory. Each
//! registration rewrites the file while holding an advisory `flock(2)` on
//! `runs.tsv.lock`: the live lines are copied to `runs.tsv.tmp`, which is
//! renamed over `runs.tsv`, so readers see either the old file or the new one.
//! A registration drops lines whose directory no longer exists and keeps one
//! line per path, the newest.

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use swarm_workspace::disk::try_flock_exclusive;

/// Lines kept when the file is read or rewritten: the newest registrations.
const MAX_ENTRIES: usize = 2000;

/// How long a registration waits for another process to release the lock.
const LOCK_WAIT: Duration = Duration::from_secs(60);

/// One registered run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegisteredRun {
    /// Canonical path of the run directory.
    pub run_dir: PathBuf,
    pub repo: String,
    pub branch: String,
    pub pid: u32,
    pub started_unix: u64,
}

/// `$SWARM_HOME/runs.tsv`, or `None` when no home directory is known.
pub fn registry_file() -> Option<PathBuf> {
    let path = crate::config::expand_swarm_path("~/.swarm/runs.tsv");
    path.is_absolute().then_some(path)
}

/// `run_dir` resolved the way the run loop resolves it: the directory itself
/// if it exists, otherwise its resolved parent plus its name.
pub fn canonical_run_dir(run_dir: &Path) -> io::Result<PathBuf> {
    if let Ok(path) = run_dir.canonicalize() {
        return Ok(path);
    }
    let name = run_dir
        .file_name()
        .ok_or_else(|| io::Error::other("run directory needs a name"))?;
    let parent = run_dir
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    Ok(parent.canonicalize()?.join(name))
}

fn field(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

/// Record that this process runs (or resumes) the run in `run_dir`.
pub fn register(run_dir: &Path, repo: &Path, branch: &str) -> io::Result<()> {
    let Some(file) = registry_file() else {
        return Ok(());
    };
    register_in(&file, run_dir, repo, branch)
}

pub(crate) fn register_in(
    file: &Path,
    run_dir: &Path,
    repo: &Path,
    branch: &str,
) -> io::Result<()> {
    let run_dir = canonical_run_dir(run_dir)?;
    let (Some(run_text), Some(repo_text)) = (run_dir.to_str(), repo.to_str()) else {
        return Err(io::Error::other("run and repository paths must be UTF-8"));
    };
    if run_text.chars().any(char::is_control) {
        return Err(io::Error::other(
            "run directory path contains a control character",
        ));
    }
    if let Some(parent) = file.parent() {
        fs::create_dir_all(parent)?;
    }
    let started = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let line = format!(
        "{run_text}\t{}\t{}\t{}\t{started}\n",
        field(repo_text),
        field(branch),
        std::process::id()
    );
    // The new line is kept even if its directory does not exist yet: a run
    // may be registered under its future path.
    let _lock = RegistryLock::acquire(file)?;
    let raw = match fs::read(file) {
        Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(error),
    };
    write_replacing(file, &pruned(&raw, &run_dir, &line))
}

/// The registry text after registering `line` for `run_dir`: the lines of
/// `raw` whose directories still exist, one per path (the newest wins), then
/// `line`. Malformed lines are dropped.
fn pruned(raw: &str, run_dir: &Path, line: &str) -> String {
    let mut seen: HashSet<PathBuf> = HashSet::from([run_dir.to_path_buf()]);
    let mut kept: Vec<&str> = Vec::new();
    for text in raw.lines().rev() {
        if kept.len() + 1 >= MAX_ENTRIES {
            break;
        }
        if let Some(run) = live_run(text) {
            if seen.insert(run.run_dir) {
                kept.push(text);
            }
        }
    }
    let mut out = String::new();
    for text in kept.iter().rev() {
        out.push_str(text);
        out.push('\n');
    }
    out.push_str(line);
    out
}

/// Writes `text` to a temporary file beside `file`, then renames it over
/// `file`. The caller holds the registry lock.
fn write_replacing(file: &Path, text: &str) -> io::Result<()> {
    let mut tmp_name = file.as_os_str().to_owned();
    tmp_name.push(".tmp");
    let tmp = PathBuf::from(tmp_name);
    fs::write(&tmp, text)?;
    fs::rename(&tmp, file)
}

/// Exclusive right to rewrite the registry: an advisory `flock(2)` on an open
/// descriptor of `runs.tsv.lock`. The kernel releases it when the descriptor
/// closes or the holder dies, and the lock file is never removed, so a lock
/// file left behind by a crash blocks nothing.
struct RegistryLock {
    /// Held open only so the lock lasts; dropping it releases the lock.
    _file: File,
}

impl RegistryLock {
    fn acquire(file: &Path) -> io::Result<Self> {
        let mut name = file.as_os_str().to_owned();
        name.push(".lock");
        let path = PathBuf::from(name);
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(|error| {
                io::Error::new(
                    error.kind(),
                    format!("cannot open run registry lock {}: {error}", path.display()),
                )
            })?;
        let deadline = Instant::now() + LOCK_WAIT;
        while !try_flock_exclusive(&lock)? {
            if Instant::now() >= deadline {
                return Err(io::Error::other(format!(
                    "run registry is locked by another swarm process: {} stayed locked for {} seconds",
                    path.display(),
                    LOCK_WAIT.as_secs()
                )));
            }
            thread::sleep(Duration::from_millis(5));
        }
        Ok(Self { _file: lock })
    }
}

/// Every registered run whose directory still exists, newest first.
pub fn registered() -> Vec<RegisteredRun> {
    registry_file().map_or_else(Vec::new, |file| registered_in(&file))
}

pub(crate) fn registered_in(file: &Path) -> Vec<RegisteredRun> {
    let Ok(raw) = fs::read_to_string(file) else {
        return Vec::new();
    };
    let mut runs: Vec<RegisteredRun> = Vec::new();
    for run in raw.lines().rev().take(MAX_ENTRIES).filter_map(live_run) {
        // Keyed by canonical path: the newest line for a path wins.
        if !runs.iter().any(|seen| seen.run_dir == run.run_dir) {
            runs.push(run);
        }
    }
    runs
}

/// The run a registry line names, if the line is well formed and its
/// directory still exists under the canonical path it was written with.
fn live_run(text: &str) -> Option<RegisteredRun> {
    let cols: Vec<&str> = text.split('\t').collect();
    let [run_dir, repo, branch, pid, started] = cols[..] else {
        return None;
    };
    let path = PathBuf::from(run_dir);
    // A line is only honoured while it still names exactly the directory it
    // was written for.
    if !path.is_absolute() || !path.canonicalize().is_ok_and(|real| real == path) || !path.is_dir()
    {
        return None;
    }
    Some(RegisteredRun {
        run_dir: path,
        repo: repo.to_owned(),
        branch: branch.to_owned(),
        pid: pid.parse().unwrap_or(0),
        started_unix: started.parse().unwrap_or(0),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh, canonical directory under the system temporary directory.
    fn scratch(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "swarm-run-registry-{name}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        fs::create_dir_all(&root).unwrap();
        root.canonicalize().unwrap()
    }

    #[test]
    fn registrations_are_keyed_by_canonical_path_and_survive_concurrent_appends() {
        let root = scratch("concurrent");
        let file = root.join("home/runs.tsv");
        let runs: Vec<PathBuf> = (0..8).map(|i| root.join(format!("run-{i}"))).collect();
        for run in &runs {
            fs::create_dir(run).unwrap();
        }
        std::thread::scope(|scope| {
            for run in &runs {
                let file = &file;
                scope.spawn(move || {
                    for _ in 0..25 {
                        register_in(file, run, Path::new("/repo"), "integration/x").unwrap();
                    }
                });
            }
        });
        // Every registration was kept until it was superseded, so no run is
        // lost; each registration prunes the file to one line per run.
        let raw = fs::read_to_string(&file).unwrap();
        assert_eq!(raw.lines().count(), 8);
        assert!(raw.lines().all(|line| line.split('\t').count() == 5));
        let listed = registered_in(&file);
        assert_eq!(listed.len(), 8, "{listed:?}");

        // A path spelled through `..` or a symlink is stored resolved.
        #[cfg(unix)]
        {
            let link = root.join("link");
            std::os::unix::fs::symlink(&runs[0], &link).unwrap();
            register_in(&file, &link, Path::new("/repo"), "b\tad\nbranch").unwrap();
            let listed = registered_in(&file);
            assert_eq!(listed.len(), 8);
            assert_eq!(listed[0].run_dir, runs[0]);
            assert_eq!(listed[0].branch, "b ad branch");
        }
        // A directory that is gone is no longer listed.
        fs::remove_dir(&runs[7]).unwrap();
        assert_eq!(registered_in(&file).len(), 7);
        // A run that does not exist yet is registered under its future path.
        register_in(&file, &root.join("later"), Path::new("/repo"), "b").unwrap();
        assert_eq!(registered_in(&file).len(), 7);
        fs::create_dir(root.join("later")).unwrap();
        assert_eq!(registered_in(&file).len(), 8);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn registration_prunes_lines_whose_run_directory_is_gone() {
        let root = scratch("prune");
        let file = root.join("home/runs.tsv");
        let kept = root.join("kept");
        let gone = root.join("gone");
        let fresh = root.join("fresh");
        for dir in [&kept, &gone, &fresh] {
            fs::create_dir_all(dir).unwrap();
        }
        register_in(&file, &kept, Path::new("/repo"), "a").unwrap();
        register_in(&file, &gone, Path::new("/repo"), "b").unwrap();
        fs::remove_dir(&gone).unwrap();
        register_in(&file, &fresh, Path::new("/repo"), "c").unwrap();

        let raw = fs::read_to_string(&file).unwrap();
        let paths: Vec<&str> = raw
            .lines()
            .map(|line| line.split('\t').next().unwrap())
            .collect();
        assert_eq!(paths, [kept.to_str().unwrap(), fresh.to_str().unwrap()]);
        // Lookups still list the live runs, newest first.
        let listed: Vec<PathBuf> = registered_in(&file)
            .into_iter()
            .map(|r| r.run_dir)
            .collect();
        assert_eq!(listed, [fresh.clone(), kept.clone()]);
        // The rewrite leaves no temporary file behind. The lock file stays:
        // removing it would let two processes lock different files.
        assert!(!root.join("home/runs.tsv.tmp").exists());
        assert!(root.join("home/runs.tsv.lock").exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn registration_collapses_duplicate_lines_keeping_the_newest() {
        let root = scratch("collapse");
        let file = root.join("runs.tsv");
        let a = root.join("a");
        let b = root.join("b");
        fs::create_dir_all(&a).unwrap();
        fs::create_dir_all(&b).unwrap();
        register_in(&file, &a, Path::new("/repo"), "first").unwrap();
        register_in(&file, &b, Path::new("/repo"), "other").unwrap();
        register_in(&file, &a, Path::new("/repo"), "second").unwrap();

        let raw = fs::read_to_string(&file).unwrap();
        assert_eq!(raw.lines().count(), 2, "{raw}");
        let runs = registered_in(&file);
        let paths: Vec<PathBuf> = runs.iter().map(|r| r.run_dir.clone()).collect();
        assert_eq!(paths, [a.clone(), b.clone()]);
        assert_eq!(runs[0].branch, "second");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn registration_is_not_blocked_by_a_lock_file_left_by_a_dead_process() {
        let root = scratch("dead-lock");
        let file = root.join("runs.tsv");
        let run = root.join("run");
        fs::create_dir(&run).unwrap();
        // An old lock file that nobody holds: what a crashed process leaves.
        let lock = root.join("runs.tsv.lock");
        fs::write(&lock, b"").unwrap();
        OpenOptions::new()
            .write(true)
            .open(&lock)
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(3600))
            .unwrap();

        let started = Instant::now();
        register_in(&file, &run, Path::new("/repo"), "b").unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "registration waited on a lock file nobody holds"
        );
        assert_eq!(registered_in(&file).len(), 1);
        // The lock file is never deleted, not even when its holder is gone.
        assert!(lock.exists());
        let _ = fs::remove_dir_all(&root);
    }
}
