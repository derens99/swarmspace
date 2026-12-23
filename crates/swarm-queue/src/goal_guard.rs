//! Goal constraints shared by dispatch and publication, independent of session orchestration.
use crate::config::SwarmConfig;
use crate::process::{gate_wrapper_fingerprint, git_command, read_git};
use crate::sha256::sha256_hex;
use std::io::{self, Error};
use std::path::{Path, PathBuf};
use std::time::Instant;

pub(crate) fn config_hash(repo: &Path, config: &Option<SwarmConfig>) -> String {
    let wrapper = config
        .as_ref()
        .and_then(|c| c.gate.wrapper.as_deref())
        .map(|w| gate_wrapper_fingerprint(w, repo));
    sha256_hex(format!("{config:?}\n{wrapper:?}").as_bytes())
}

pub(crate) fn digest(path: &Path) -> io::Result<String> {
    Ok(sha256_hex(&swarm_workspace::nofollow::read_file_no_follow(
        path,
    )?))
}

pub(crate) fn target(repo: &Path) -> io::Result<String> {
    let head = read_git(repo, &["rev-parse", "--verify", "HEAD^{commit}"])?;
    let name = read_git(repo, &["symbolic-ref", "-q", "HEAD"]).unwrap_or_default();
    Ok(format!("{name}@{head}"))
}

#[derive(Clone, Debug)]
pub(crate) struct Pins {
    pub(crate) repo: PathBuf,
    pub(crate) target: String,
    pub(crate) policy: PathBuf,
    pub(crate) policy_hash: String,
    pub(crate) config_hash: String,
}

impl Pins {
    pub(crate) fn validate(&self) -> io::Result<()> {
        if target(&self.repo)? != self.target {
            return Err(Error::other(format!(
                "goal target changed from {}",
                self.target
            )));
        }
        self.validate_policy()?;
        if config_hash(&self.repo, &SwarmConfig::load_for_repo(&self.repo)?) != self.config_hash {
            return Err(Error::other(
                "swarm.toml, .swarm/local.toml or gate wrapper changed",
            ));
        }
        Ok(())
    }

    /// The policy decides what the recorded checks mean, so a report needs
    /// it unchanged as much as a dispatch does.
    pub(crate) fn validate_policy(&self) -> io::Result<()> {
        if digest(&self.policy)? != self.policy_hash {
            return Err(Error::other(format!(
                "goal policy changed: {}",
                self.policy.display()
            )));
        }
        Ok(())
    }

    /// What changed around the goal since it was pinned that stops further
    /// dispatch but leaves the recorded evidence as it was: the checked-out
    /// target or the configuration.
    pub(crate) fn moved(&self) -> Option<String> {
        match target(&self.repo) {
            Ok(now) if now == self.target => {}
            Ok(_) => return Some(format!("goal target changed from {}", self.target)),
            Err(e) => return Some(format!("goal target cannot be read: {e}")),
        }
        match SwarmConfig::load_for_repo(&self.repo) {
            Ok(config) if config_hash(&self.repo, &config) == self.config_hash => None,
            Ok(_) => Some("swarm.toml, .swarm/local.toml or gate wrapper changed".to_owned()),
            Err(e) => Some(format!(
                "swarm.toml or .swarm/local.toml cannot be read: {e}"
            )),
        }
    }
}

#[derive(Debug)]
pub(crate) struct Guard {
    pub(crate) pins: Pins,
    pub(crate) branch: String,
    pub base: String,
    pub continuation: bool,
    pub mapped: bool,
    pub paths: Vec<String>,
    pub(crate) owners: Vec<Vec<String>>,
    pub(crate) components: Vec<Vec<Vec<String>>>,
    pub(crate) retries: Vec<Retry>,
    pub deadline: Instant,
}

#[derive(Debug)]
pub(crate) struct Retry {
    pub(crate) saved: Option<(PathBuf, Submission)>,
    pub(crate) hint: String,
}

#[derive(Debug)]
pub(crate) enum Submission {
    Interrupted,
    Failed(String),
}

impl Guard {
    pub fn owned(&self, index: usize) -> io::Result<&[String]> {
        if self.owners.is_empty() {
            return Ok(&[]);
        }
        self.owners
            .get(index)
            .map(Vec::as_slice)
            .ok_or_else(|| Error::other(format!("no file assignment for goal task {}", index + 1)))
    }

    pub fn task_components(&self, index: usize) -> &[Vec<String>] {
        self.components.get(index).map_or(&[], Vec::as_slice)
    }

    pub fn saved_submission(&self, index: usize) -> Option<&(PathBuf, Submission)> {
        self.retries.get(index)?.saved.as_ref()
    }

    pub fn hint(&self, index: usize) -> &str {
        self.retries.get(index).map_or("", |r| r.hint.as_str())
    }

    pub fn validate(&self, repo: &Path, branch: &str, base: &str) -> io::Result<()> {
        if repo != self.pins.repo || self.branch != branch || self.base != base {
            return Err(Error::other(
                "goal repository, branch or starting commit changed",
            ));
        }
        self.before_dispatch()
    }

    pub fn before_dispatch(&self) -> io::Result<()> {
        if Instant::now() >= self.deadline {
            return Err(Error::other(
                "goal time limit expired before worker dispatch",
            ));
        }
        self.before_publication()
    }

    pub fn before_publication(&self) -> io::Result<()> {
        self.pins.validate()?;
        check_branch(
            &self.pins.repo,
            &self.branch,
            self.continuation.then_some(&self.base),
        )
    }
}

pub(crate) fn check_branch(repo: &Path, branch: &str, expected: Option<&String>) -> io::Result<()> {
    let observed = read_git(repo, &["show-ref", "--hash", "--verify", branch]).ok();
    if observed.as_ref() != expected
        || git_command(repo)
            .args(["symbolic-ref", "-q", branch])
            .output()?
            .status
            .success()
        || !crate::publish::parse_worktree_porcelain(
            &read_git(repo, &["worktree", "list", "--porcelain"])?,
            branch,
        )
        .is_empty()
    {
        return Err(Error::other(format!(
            "goal branch {branch} changed or checked out, refusing to continue"
        )));
    }
    Ok(())
}
