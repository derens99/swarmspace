//! Recovery records shared by merge and publication.
use crate::process::git;
use std::path::{Path, PathBuf};
use std::{fs, io};
use swarm_workspace::write_atomic;

pub(crate) const ROLLBACK_NAMESPACES: [&str; 2] =
    ["refs/swarm/pre-merge/", "refs/swarm/pre-publish/"];

/// The branch a rollback ref was saved for and the tip the merge produced.
pub(crate) struct RollbackRecord {
    pub(crate) branch: String,
    pub(crate) merged_tip: String,
}

fn rollback_record_path(repo: &Path, rollback_ref: &str) -> io::Result<PathBuf> {
    let raw = git(repo, &["rev-parse", "--git-common-dir"])?;
    let common = if Path::new(&raw).is_absolute() {
        PathBuf::from(raw)
    } else {
        repo.join(raw)
    };
    Ok(common.join("swarm-rollback").join(rollback_ref))
}

/// Remember which branch `rollback_ref` protects and what the merge or
/// publish left it at, in `<git-dir>/swarm-rollback/<ref>`.
pub(crate) fn save_rollback_record(
    repo: &Path,
    rollback_ref: &str,
    branch: &str,
    merged_tip: &str,
) -> io::Result<()> {
    if !ROLLBACK_NAMESPACES
        .iter()
        .any(|prefix| rollback_ref.starts_with(prefix))
        || rollback_ref.contains("..")
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a rollback ref",
        ));
    }
    let path = rollback_record_path(repo, rollback_ref)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    write_atomic(
        &path,
        format!("branch\t{branch}\nmerged_tip\t{merged_tip}\n").as_bytes(),
    )
}

pub(crate) fn load_rollback_record(repo: &Path, rollback_ref: &str) -> Option<RollbackRecord> {
    let raw = fs::read_to_string(rollback_record_path(repo, rollback_ref).ok()?).ok()?;
    let field = |key: &str| {
        raw.lines()
            .find_map(|line| line.strip_prefix(key)?.strip_prefix('\t'))
            .unwrap_or_default()
            .to_owned()
    };
    Some(RollbackRecord {
        branch: field("branch"),
        merged_tip: field("merged_tip"),
    })
}
