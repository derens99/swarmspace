//! Git defaults shared by build scripts, workspace slots and the queue.
use std::path::Path;
use std::process::Command;

/// Create a Git command with inherited repository overrides and hooks disabled.
/// Queue callers must use the process module to also apply checkout redirects.
pub fn git_command(dir: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.current_dir(dir);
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
    cmd.args([
        "-c",
        "user.name=Swarmspace",
        "-c",
        "user.email=swarmspace@localhost",
        "-c",
        "commit.gpgsign=false",
        "-c",
        "core.hooksPath=/dev/null",
        "-c",
        "core.fsmonitor=false",
        "-c",
        "core.untrackedCache=false",
        "-c",
        "submodule.recurse=false",
        "-c",
        "gc.auto=0",
        "-c",
        "rerere.enabled=false",
    ]);
    cmd
}
