//! A live process owns the lease. A surviving file never implies activity.
use std::{fs, io, path::Path};
use swarm_workspace::disk::{slot_is_locked, try_lock_slot, FlockGuard};

pub(crate) fn acquire(root: &Path, phase: &str) -> io::Result<FlockGuard> {
    let dir = root.join(format!(".activity-{phase}"));
    fs::create_dir_all(&dir)?;
    try_lock_slot(&dir)?.ok_or_else(|| io::Error::other("run is already active"))
}

pub(crate) fn finalizing(run: &Path) -> bool {
    slot_is_locked(&run.join(".activity-final")) || slot_is_locked(&run.join(".activity-merge"))
}

/// Resume reserves the run before the queue starts without marking it live.
pub(crate) fn resume_reserved(run: &Path) -> bool {
    slot_is_locked(&run.join(".activity-resume"))
}

fn pilot_live(run: &Path) -> bool {
    run.file_name().is_some_and(|s| s == "run")
        && run
            .parent()
            .is_some_and(|p| slot_is_locked(&p.join(".activity-pilot")))
}

pub(crate) fn live(run: &Path, pid: u32) -> bool {
    if finalizing(run) || slot_is_locked(&run.join(".activity-queue")) || pilot_live(run) {
        return true;
    }
    // Older runs and the interval between an MCP spawn and CLI setup.
    if run.join("summary.json").exists() || run.join(".activity-queue").exists() {
        return false;
    }
    swarm_workspace::runner_group_alive(pid)
        || fs::read_dir(run)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("agent-"))
            .any(|e| {
                crate::control::read_worker_pid(&e.path())
                    .is_some_and(swarm_workspace::runner_group_alive)
            })
}
