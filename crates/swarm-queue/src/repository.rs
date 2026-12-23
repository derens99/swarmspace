//! Repository checks shared by calibration, planning and execution.
use crate::process::{git_command, read_git};
use crate::worker_git;
use std::path::{Path, PathBuf};
use std::{fs, io};

/// An isolated checkout per check prevents one check's artifacts from satisfying another.
pub(crate) fn in_checkout<T>(
    repo: &Path,
    root: &Path,
    commit: &str,
    work: impl FnOnce(&Path) -> io::Result<T>,
) -> io::Result<T> {
    let tree = root
        .canonicalize()?
        .join(format!("check-{}", std::process::id()));
    fs::create_dir(&tree)?;
    let result =
        worker_git::create_detached_checkout(repo, &tree, commit).and_then(|()| work(&tree));
    let cleanup = worker_git::remove_checkout(&tree);
    let value = result?;
    cleanup?;
    Ok(value)
}

/// Checks that `repo` is inside a Git work tree whose `HEAD` is a commit.
/// Workers start from the committed `HEAD`, so a repository without one
/// cannot be run or calibrated.
pub fn check_repository_has_commit(repo: &Path) -> io::Result<()> {
    let toplevel = git_command(repo)
        .args(["rev-parse", "--show-toplevel"])
        .output()?;
    if !toplevel.status.success() {
        let reason = String::from_utf8_lossy(&toplevel.stderr);
        let reason = reason.lines().next().unwrap_or_default().trim();
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "repository {} is not a Git repository with a working tree ({reason})",
                repo.display()
            ),
        ));
    }
    let head = git_command(repo)
        .args(["rev-parse", "--verify", "--quiet", "HEAD^{commit}"])
        .output()?;
    if !head.status.success() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "repository {} has no commits yet; workers start from the committed HEAD, so make an initial commit first",
                repo.display()
            ),
        ));
    }
    Ok(())
}

/// A relative runner path such as `./agent.sh` names a file where the user
/// ran `swarm`, but a runner is started inside its worker checkout. Returns
/// the absolute path when the file exists in `invoked_from`.
pub(crate) fn absolute_runner_program(program: &str, invoked_from: &Path) -> Option<String> {
    let path = Path::new(program);
    if !program.contains('/') || path.is_absolute() {
        return None;
    }
    let candidate = invoked_from.join(path);
    candidate
        .is_file()
        .then(|| candidate.to_string_lossy().into_owned())
}

pub fn checkout(path: &Path) -> io::Result<(PathBuf, String)> {
    // Ask once so repository discovery and HEAD refer to the same checkout.
    // A directory name can itself contain newlines.
    let output = read_git(
        path,
        &["rev-parse", "--show-toplevel", "--verify", "HEAD^{commit}"],
    )?;
    let (root, commit) = output.rsplit_once('\n').ok_or_else(|| {
        io::Error::other(format!("missing Git root or HEAD for {}", path.display()))
    })?;
    Ok((Path::new(root).canonicalize()?, commit.to_owned()))
}

use crate::process::git;

/// Fail fast if `repo` has uncommitted tracked or untracked changes that would
/// conflict with an automatic merge into the checked-out branch, and return the
/// current `HEAD` commit SHA.
pub fn check_clean_worktree(repo: &Path) -> io::Result<String> {
    let status = git(repo, &["status", "--porcelain"])?;
    let status = without_local_config(repo, &status);
    if !status.trim().is_empty() {
        return Err(io::Error::other(format!(
            "auto-merge requires a clean working tree in {}:\n{}",
            repo.display(),
            status.trim()
        )));
    }
    // Also verify HEAD is on a local branch (not detached).
    git(repo, &["symbolic-ref", "--quiet", "--short", "HEAD"]).map_err(|_| {
        io::Error::other(format!(
            "auto-merge requires {} to be on a local branch (HEAD is detached)",
            repo.display()
        ))
    })?;
    git(repo, &["rev-parse", "HEAD"])
}

/// Removes Swarmspace's own machine-local configuration file
/// (`.swarm/local.toml`, written by `swarm calibrate --local` and meant to
/// stay uncommitted) from `git status --porcelain` output. Anything else
/// that is untracked under `.swarm/` still counts.
fn without_local_config(repo: &Path, status: &str) -> String {
    let local = crate::config::LOCAL_CONFIG_FILE;
    let directory = local.split('/').next().unwrap_or_default();
    let only_local_config = || {
        let root = git(repo, &["rev-parse", "--show-toplevel"])
            .map_or_else(|_| repo.to_path_buf(), PathBuf::from);
        let file = Path::new(local).file_name();
        fs::read_dir(root.join(directory)).is_ok_and(|entries| {
            entries
                .map(|entry| entry.ok().map(|entry| entry.file_name()))
                .all(|name| name.as_deref() == file)
        })
    };
    status
        .lines()
        .filter(|line| {
            let line = line.trim();
            line != format!("?? {local}")
                && !(line == format!("?? {directory}/") && only_local_config())
        })
        .collect::<Vec<_>>()
        .join("\n")
}
