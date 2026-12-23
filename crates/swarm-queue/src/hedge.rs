//! Manual rescue packets and first-winner coordination.

use std::fmt;
use std::fs;
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Mutex;

use crate::intent::extract_diagnostic;
use crate::process::git_command;

/// Generate a rescue patch file at `dst_patch_path` (e.g. `.swarm/rescue.patch`)
/// containing the straggler's `git diff <base>` (plus any untracked non-`.swarm/`
/// files) and its last failing stderr, and return the clean-slate rescue
/// prompt framing for the escalated rescue agent.
pub fn build_rescue_packet(
    worker_dir: &Path,
    base: &str,
    last_stderr: &str,
    dst_patch_path: &Path,
) -> io::Result<String> {
    build_rescue_packet_with_notes(worker_dir, base, last_stderr, None, dst_patch_path)
}

/// Extended variant of [`build_rescue_packet`] that also includes a
/// compressed repair failure digest and any shared `.swarm/notes` lines.
pub fn build_rescue_packet_with_notes(
    worker_dir: &Path,
    base: &str,
    last_stderr: &str,
    notes_path: Option<&Path>,
    dst_patch_path: &Path,
) -> io::Result<String> {
    build_run_rescue_packet(
        worker_dir,
        base,
        last_stderr,
        notes_path,
        dst_patch_path,
        false,
    )
}

pub(crate) fn build_run_rescue_packet(
    worker_dir: &Path,
    base: &str,
    last_stderr: &str,
    notes_path: Option<&Path>,
    dst_patch_path: &Path,
    task_mail_enabled: bool,
) -> io::Result<String> {
    let diff_out = git_command(worker_dir)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args([
            "--no-optional-locks",
            "-c",
            "core.quotePath=false",
            "diff",
            "--no-renames",
            base,
            "--",
            ".",
            ":(top,exclude).swarm/messages",
        ])
        .output()?;
    let tracked_diff = if diff_out.status.success() {
        String::from_utf8_lossy(&diff_out.stdout).into_owned()
    } else {
        String::new()
    };

    let mut untracked_section = String::new();
    let ls_out = git_command(worker_dir)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args([
            "--no-optional-locks",
            "-c",
            "core.quotePath=false",
            "ls-files",
            "--others",
            "--exclude-standard",
        ])
        .output()?;
    if ls_out.status.success() {
        for rel in String::from_utf8_lossy(&ls_out.stdout)
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && *l != ".swarm" && !l.starts_with(".swarm/"))
        {
            // The peer is still running: an untracked "file" may be a
            // symlink to something outside its checkout, or a FIFO.
            let content = crate::worker_git::read_tree_file(worker_dir, rel, UNTRACKED_FILE_MAX)
                .ok()
                .and_then(|bytes| String::from_utf8(bytes).ok());
            if let Some(content) = content {
                untracked_section.push_str(&format!(
                    "diff --git a/{rel} b/{rel}\nnew file\n--- /dev/null\n+++ b/{rel}\n"
                ));
                for line in content.lines() {
                    untracked_section.push('+');
                    untracked_section.push_str(line);
                    untracked_section.push('\n');
                }
            }
        }
    }

    let diagnostic = if last_stderr.trim().is_empty() {
        String::new()
    } else {
        extract_diagnostic(last_stderr, 4000)
    };

    let mut patch_doc = format!("# Swarmspace hedged rescue packet (base: {base})\n\n");
    if !tracked_diff.trim().is_empty() {
        patch_doc.push_str(&tracked_diff);
        if !patch_doc.ends_with('\n') {
            patch_doc.push('\n');
        }
    }
    if !untracked_section.is_empty() {
        if !tracked_diff.trim().is_empty() {
            patch_doc.push('\n');
        }
        patch_doc.push_str(&untracked_section);
    }
    // Output from a messaging worker can include private task mail. Its
    // diagnostics are delivered through the same task's rescue prompt.
    if !task_mail_enabled && !diagnostic.is_empty() {
        patch_doc.push_str("\n# Last failing stderr\n");
        patch_doc.push_str(&diagnostic);
        if !patch_doc.ends_with('\n') {
            patch_doc.push('\n');
        }
    }
    write_rescue_patch(dst_patch_path, &patch_doc)?;

    let mut prompt = format!(
            "Partial attempt from a stuck peer — reuse sound pieces or rewrite cleanly from scratch on current tip.\n\
             \n\
             A non-binding reference patch from the peer's working tree is saved at: {}\n",
            dst_patch_path.display()
        );
    if !diagnostic.is_empty() {
        let compressed = crate::repair_digest::extract_failure_digest(last_stderr, 6, 1500)
            .render_repair_brief(1500);
        if !compressed.trim().is_empty() {
            prompt.push_str("\n# Compressed failure digest\n");
            prompt.push_str(&compressed);
            if !prompt.ends_with('\n') {
                prompt.push('\n');
            }
        }
        prompt.push_str("\n# Peer's last failing output\n");
        prompt.push_str(&diagnostic);
        if !prompt.ends_with('\n') {
            prompt.push('\n');
        }
    }
    if let Some(np) = notes_path {
        if let Ok(raw_notes) = fs::read_to_string(np) {
            let mut lines: Vec<String> = raw_notes
                .lines()
                .filter_map(|line| {
                    let line = line.trim();
                    if line.is_empty() {
                        return None;
                    }
                    let (who, msg) = line.split_once('\t').unwrap_or(("peer", line));
                    let clean = crate::util::clean_note(msg);
                    (!clean.is_empty()).then(|| format!("{who}: {clean}"))
                })
                .collect();
            if lines.len() > 8 {
                lines = lines.split_off(lines.len() - 8);
            }
            if !lines.is_empty() {
                prompt.push_str("\n# Recent shared notes from peers\n");
                prompt.push_str(&crate::util::untrusted_block(&lines));
            }
        }
    }
    Ok(prompt)
}

/// Identifies which racer (`Primary` vs. `Rescue`) won or should be cancelled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Racer {
    Primary,
    Rescue,
}

impl Racer {
    /// Return the sibling racer.
    pub fn sibling(self) -> Self {
        match self {
            Racer::Primary => Racer::Rescue,
            Racer::Rescue => Racer::Primary,
        }
    }
}

type PidObserver = Box<dyn Fn(Racer, Option<u32>) + Send + Sync>;

/// Lightweight first-to-land atomic coordinator pairing a primary worker with
/// its hedged rescue worker. Whichever racer calls [`HedgeRace::try_claim_win`]
/// first wins atomically and immediately cancels the sibling child PID (or
/// invokes the registered cancellation hook).
pub struct HedgeRace {
    finished: AtomicBool,
    winner: Mutex<Option<Racer>>,
    primary_pid: AtomicU32,
    rescue_pid: AtomicU32,
    pid_observer: Mutex<Option<PidObserver>>,
}

impl Default for HedgeRace {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for HedgeRace {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HedgeRace")
            .field("finished", &self.finished.load(Ordering::Acquire))
            .field("winner", &self.winner())
            .field("primary_pid", &self.primary_pid.load(Ordering::Acquire))
            .field("rescue_pid", &self.rescue_pid.load(Ordering::Acquire))
            .finish()
    }
}

impl HedgeRace {
    /// Create a race coordinator using default OS process-group termination on
    /// sibling PIDs when a winner claims victory.
    pub fn new() -> Self {
        Self {
            finished: AtomicBool::new(false),
            winner: Mutex::new(None),
            primary_pid: AtomicU32::new(0),
            rescue_pid: AtomicU32::new(0),
            pid_observer: Mutex::new(None),
        }
    }

    /// Be told when a racer's runner process starts (`Some(pid)`) and when it
    /// is gone (`None`). The scheduler uses this to record which process
    /// group is working in a persistent slot.
    pub fn set_pid_observer<F>(&self, observer: F)
    where
        F: Fn(Racer, Option<u32>) + Send + Sync + 'static,
    {
        *self
            .pid_observer
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = Some(Box::new(observer));
    }

    fn notify_observer(&self, racer: Racer, pid: Option<u32>) {
        let guard = self
            .pid_observer
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if let Some(observer) = guard.as_ref() {
            observer(racer, pid);
        }
    }

    /// Register the live child PID for `racer`. If the sibling already won the
    /// race before registration completed, `racer` is cancelled immediately.
    ///
    /// From here on the runner's process group is killed if the coordinator
    /// is forced to exit.
    pub fn register_pid(&self, racer: Racer, pid: u32) {
        self.pid_slot(racer).store(pid, Ordering::Release);
        if pid != 0 {
            crate::process::track_group(pid);
            self.notify_observer(racer, Some(pid));
        }
        if self.should_cancel(racer) {
            self.cancel_racer(racer, (pid != 0).then_some(pid));
        }
    }

    /// Clear the stored child PID for `racer` after it exits. Whatever the
    /// runner left running in its process group (a dev server, a watcher) is
    /// terminated, so it cannot keep ports or edit the checkout afterwards.
    pub fn clear_pid(&self, racer: Racer) {
        let pid = self.pid_slot(racer).swap(0, Ordering::AcqRel);
        if pid != 0 {
            crate::process::terminate_group_remnants(pid);
            self.notify_observer(racer, None);
        }
    }

    /// The worker thread of `racer` is done. If it left without clearing its
    /// PID (an error part-way through), its runner may still be running: kill
    /// that process group.
    pub fn finish_racer(&self, racer: Racer) {
        let pid = self.pid_slot(racer).swap(0, Ordering::AcqRel);
        if pid != 0 {
            crate::process::kill_spawned_group(pid);
            self.notify_observer(racer, None);
        }
    }

    /// Atomically claim victory for `racer`. Returns `true` for the single
    /// winner and immediately cancels the sibling racer; returns `false` if the
    /// sibling already won.
    pub fn try_claim_win(&self, racer: Racer) -> bool {
        if self
            .finished
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return false;
        }
        {
            let mut guard = self
                .winner
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            *guard = Some(racer);
        }

        let loser = racer.sibling();
        let pid = self.pid_slot(loser).load(Ordering::Acquire);
        self.cancel_racer(loser, (pid != 0).then_some(pid));
        true
    }

    /// True once either `Primary` or `Rescue` has won the race.
    pub fn is_finished(&self) -> bool {
        self.finished.load(Ordering::Acquire)
    }

    /// Return the winning [`Racer`], if the race has concluded.
    pub fn winner(&self) -> Option<Racer> {
        *self
            .winner
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    /// True if the race is already won by the sibling of `racer`.
    pub fn should_cancel(&self, racer: Racer) -> bool {
        self.is_finished() && self.winner().is_some_and(|w| w != racer)
    }

    fn pid_slot(&self, racer: Racer) -> &AtomicU32 {
        match racer {
            Racer::Primary => &self.primary_pid,
            Racer::Rescue => &self.rescue_pid,
        }
    }

    fn cancel_racer(&self, _loser: Racer, pid: Option<u32>) {
        if let Some(pid) = pid {
            crate::process::request_group_stop(pid);
        }
    }
}

/// Largest untracked file copied into a rescue patch.
const UNTRACKED_FILE_MAX: u64 = 1024 * 1024;

/// Write the rescue patch. `<checkout>/.swarm/<name>` is written through the
/// checkout (see [`crate::worker_git::TreeRoot`]): an earlier attempt may
/// have used it, and may have left a symlink where `.swarm` should be.
fn write_rescue_patch(path: &Path, contents: &str) -> io::Result<()> {
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty());
    let in_checkout = parent
        .filter(|dir| dir.file_name().is_some_and(|name| name == ".swarm"))
        .and_then(|dir| Some((dir.parent()?, path.file_name()?)));
    if let Some((tree, name)) = in_checkout {
        fs::create_dir_all(tree)?;
        return crate::worker_git::write_tree_file(
            tree,
            Path::new(".swarm").join(name),
            contents.as_bytes(),
            false,
        );
    }
    if let Some(parent) = parent {
        fs::create_dir_all(parent)?;
        crate::worker_git::require_real_dir(parent)?;
    }
    crate::worker_git::write_no_follow(path, contents)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn rescue_packet_with_notes_includes_compressed_digest_and_sanitized_notes() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("swarm-hedge-notes-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let out = crate::process::git_command(&dir)
            .args(["init", "-b", "main"])
            .output()
            .unwrap();
        assert!(out.status.success());
        let _ = crate::process::git(&dir, &["config", "user.name", "Test"]);
        let _ = crate::process::git(&dir, &["config", "user.email", "t@e.com"]);
        fs::write(dir.join("lib.rs"), "pub fn f() -> i32 { 1 }\n").unwrap();
        let _ = crate::process::git(&dir, &["add", "."]);
        let base = {
            let _ = crate::process::git(&dir, &["commit", "-m", "init"]);
            crate::process::git(&dir, &["rev-parse", "HEAD"]).unwrap()
        };
        let notes = dir.join("notes.tsv");
        fs::write(&notes, "agent-1\tUse port 8081\n").unwrap();
        let patch = dir.join("rescue.patch");
        let stderr = "error[E0308]: mismatched types\n  --> src/lib.rs:4:5\n";
        let framing =
            build_rescue_packet_with_notes(&dir, &base, stderr, Some(&notes), &patch).unwrap();
        assert!(
            framing.contains("# Recent shared notes from peers"),
            "{framing}"
        );
        assert!(framing.contains("Use port 8081"), "{framing}");
        assert!(framing.contains("mismatched types"), "{framing}");

        let request = ".swarm/messages/old-attempt/request";
        fs::create_dir_all(dir.join(request).parent().unwrap()).unwrap();
        fs::write(dir.join(request), "private request body\n").unwrap();
        crate::process::git(&dir, &["add", "--", request]).unwrap();
        let stderr = "error: echoed private question\n";
        let framing = build_run_rescue_packet(&dir, &base, stderr, None, &patch, true).unwrap();
        assert!(framing.contains("echoed private question"), "{framing}");
        let saved = fs::read_to_string(&patch).unwrap();
        assert!(!saved.contains(".swarm/messages"), "{saved}");
        assert!(!saved.contains("private request body"), "{saved}");
        assert!(!saved.contains("echoed private question"), "{saved}");
        let _ = fs::remove_dir_all(&dir);
    }
}
