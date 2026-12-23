//! Revalidate the selected proposal and its exact file scope before publication.
use std::io;
use std::path::{Path, PathBuf};
use std::time::Instant;

use super::policy::{check_inputs, Policy};
use crate::process::read_git;
use crate::repository::check_clean_worktree;
use crate::review::state::ancestor;

pub(super) fn main_tip(repo: &Path) -> io::Result<String> {
    if read_git(repo, &["symbolic-ref", "--quiet", "HEAD"])? != "refs/heads/main" {
        return Err(io::Error::other(
            "autopilot requires a clean checkout on local main",
        ));
    }
    check_clean_worktree(repo)
}

#[derive(Debug)]
pub(crate) struct Guard {
    pub(super) repo: PathBuf,
    pub base: String,
    pub deadline: Instant,
    pub(super) paths: Vec<String>,
    pub(super) policy: Policy,
    pub(super) task_id: String,
    pub(super) id: String,
    pub(super) revision: String,
    pub(super) verified_tip: String,
}

impl Guard {
    fn check(&self) -> io::Result<()> {
        if Instant::now() >= self.deadline {
            return Err(io::Error::other("autopilot time limit reached"));
        }
        check_inputs(&self.repo, &self.policy.inputs)
    }

    // Called immediately before spawning, after potentially expensive baseline tests.
    pub fn before_dispatch(&self) -> io::Result<()> {
        self.check()?;
        let current = self.policy.review(&self.repo)?;
        if current.choices.first().is_none_or(|c| c.id != self.id)
            || main_tip(&self.repo)? != self.base
        {
            return Err(io::Error::other(
                "stale proposal or changed checkout before dispatch",
            ));
        }
        self.check()
    }

    pub fn before_merge(&self, tip: &str, previous: &str) -> io::Result<()> {
        let current = self.policy.review(&self.repo)?;
        if current
            .choices
            .first()
            .is_none_or(|c| c.revision != self.revision)
        {
            return Err(io::Error::other(
                "selection or feedback changed during the run",
            ));
        }
        if tip != self.verified_tip || !ancestor(&self.repo, &self.base, previous) {
            return Err(io::Error::other(
                "verified candidate or main history changed",
            ));
        }
        self.check()
    }

    // Inspect both sides of renames, including modes. No empty changes, deletes,
    // mode changes, symlinks or submodules, even at an approved filename.
    pub fn check_diff(&self, tree: &Path, base: &str, tip: &str) -> io::Result<()> {
        self.check()?;
        check_paths(tree, base, tip, &self.paths)?;
        if let Some(detector) = self.policy.detectors.iter().find(|d| d.id == self.task_id) {
            detector.check_candidate(tree, base, tip)?;
        }
        Ok(())
    }
}

pub(crate) struct CheckedFile {
    pub path: String,
    pub executable: bool,
}

/// Return only the regular files from the exact diff that passed validation.
pub(crate) fn check_paths(
    tree: &Path,
    base: &str,
    tip: &str,
    paths: &[String],
) -> io::Result<Vec<CheckedFile>> {
    let diff = read_git(
        tree,
        &[
            "diff",
            "--raw",
            "--no-ext-diff",
            "--ignore-submodules=none",
            "--no-renames",
            "-z",
            base,
            tip,
            "--",
        ],
    )?;
    if diff.is_empty() {
        return Err(io::Error::other("no improvement: empty diff"));
    }
    let mut files = Vec::new();
    let mut fields = diff.split_terminator('\0');
    while let Some(meta) = fields.next() {
        let path = fields
            .next()
            .ok_or_else(|| io::Error::other("malformed Git diff"))?;
        let mut modes = meta.split_whitespace();
        let old = modes.next().unwrap_or_default().trim_start_matches(':');
        let new = modes.next().unwrap_or_default();
        if !matches!(
            (old, new),
            ("100644" | "000000", "100644") | ("100755", "100755")
        ) || !paths.iter().any(|p| p == path)
        {
            return Err(io::Error::other(format!(
                "out-of-scope file or mode change: {path}"
            )));
        }
        files.push(CheckedFile {
            path: path.to_owned(),
            executable: new == "100755",
        });
    }
    Ok(files)
}
