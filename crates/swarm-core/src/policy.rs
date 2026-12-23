//! Settings shared by configuration parsing and the queue.
use std::fmt;
use std::str::FromStr;

/// Default maximum mutants evaluated per commit range.
pub const DEFAULT_MUTATION_BUDGET: usize = 8;
/// Default minimum kill rate percentage required in `Enforce` mode.
pub const DEFAULT_MIN_KILL_PCT: u8 = 80;
/// Enforcement policy for diff-targeted mutation auditing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MutationMode {
    #[default]
    Off,
    Report,
    Enforce,
}

impl MutationMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Report => "report",
            Self::Enforce => "enforce",
        }
    }

    pub fn is_enabled(&self) -> bool {
        !matches!(self, Self::Off)
    }
}

impl fmt::Display for MutationMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for MutationMode {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "off" => Ok(Self::Off),
            "report" => Ok(Self::Report),
            "enforce" => Ok(Self::Enforce),
            other => Err(format!(
                "unknown mutation mode '{other}' (expected off, report, or enforce)"
            )),
        }
    }
}

/// Policy governing how `CasPublisher` updates a checked-out target branch.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PublishPolicy {
    /// Safe default: when target is checked out in a single worktree `W`,
    /// fast-forward via `git -C W merge --ff-only` if no git operation is in
    /// progress and the staged index is clean; fall back to
    /// `refs/swarm/staged/<target>` on overlapping dirty files or busy state.
    #[default]
    FfClean,
    /// Never touch any worktree or `refs/heads/<target>`; always CAS-update
    /// `refs/swarm/staged/<target>` (after checking target hasn't diverged).
    StageRef,
    /// Direct-CAS `refs/heads/<target>` only when 0 worktrees have it checked
    /// out; otherwise stage safely to `refs/swarm/staged/<target>`.
    DetachBlocked,
}

impl PublishPolicy {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "ff-clean" | "ff_clean" => Ok(Self::FfClean),
            "stage-ref" | "stage_ref" => Ok(Self::StageRef),
            "detach-blocked" | "detach_blocked" => Ok(Self::DetachBlocked),
            other => Err(format!(
                "invalid publish policy {other:?}: expected ff-clean, stage-ref, or detach-blocked"
            )),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::FfClean => "ff-clean",
            Self::StageRef => "stage-ref",
            Self::DetachBlocked => "detach-blocked",
        }
    }
}
