//! Records the Git commit this binary is built from, for `swarm --version`.
//!
//! Use the workspace Git defaults without queue checkout redirection.
//! This must never fail the build. Without a usable Git
//! repository (no `git`, a gate checkout whose Git directory lies outside the
//! tree, or unexpected output) the commit is empty and the binary reports
//! `commit unknown`.

use std::path::{Path, PathBuf};
use swarm_workspace::git::git_command;

fn main() {
    let manifest_dir = std::env::var_os("CARGO_MANIFEST_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));

    println!("cargo:rerun-if-changed=build.rs");
    if let Some(git_dir) = git_output(&manifest_dir, &["rev-parse", "--absolute-git-dir"]) {
        let git_dir = PathBuf::from(git_dir);
        // Only paths that exist: Cargo reruns the script on every build when
        // a watched path is missing.
        for name in ["HEAD", "logs/HEAD"] {
            let path = git_dir.join(name);
            if path.exists() {
                println!("cargo:rerun-if-changed={}", path.display());
            }
        }
    }

    let commit = git_output(&manifest_dir, &["rev-parse", "--short=12", "HEAD"])
        .filter(|hash| is_short_hash(hash))
        .unwrap_or_default();
    println!("cargo:rustc-env=SWARM_BUILD_COMMIT={commit}");
}

/// Runs `git` in `dir` and returns its trimmed standard output, or `None` when
/// Git cannot be run, exits non-zero or prints something that is not UTF-8.
fn git_output(dir: &Path, args: &[&str]) -> Option<String> {
    let output = git_command(dir).args(args).output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8(output.stdout).ok()?;
    Some(text.trim().to_owned())
}

/// True for exactly 12 lowercase hexadecimal characters.
fn is_short_hash(hash: &str) -> bool {
    hash.len() == 12
        && hash
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
