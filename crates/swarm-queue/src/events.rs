//! Append-only structured event stream (`<run-dir>/events.jsonl`) for live
//! visualization and post-run replay.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// Thread-safe, non-fatal append-only JSONL event log for a single swarm run.
#[derive(Clone)]
pub struct EventLog {
    inner: Arc<EventLogInner>,
}

struct EventLogInner {
    started: Instant,
    offset_ms: u64,
    file: Mutex<Option<File>>,
}

impl EventLog {
    /// Open or create `<run_dir>/events.jsonl`. Failures degrade gracefully to a
    /// no-op logger so observability never breaks a run.
    pub fn open(run_dir: &Path) -> Self {
        Self::continuing(run_dir, 0)
    }

    pub(crate) fn continuing(run_dir: &Path, offset_ms: u64) -> Self {
        let _ = fs::create_dir_all(run_dir);
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(run_dir.join("events.jsonl"))
            .ok();
        Self {
            inner: Arc::new(EventLogInner {
                started: Instant::now(),
                offset_ms,
                file: Mutex::new(file),
            }),
        }
    }

    /// Create a no-op logger (useful in tests or helpers without a run dir).
    pub fn noop() -> Self {
        Self {
            inner: Arc::new(EventLogInner {
                started: Instant::now(),
                offset_ms: 0,
                file: Mutex::new(None),
            }),
        }
    }

    fn elapsed_ms(&self) -> u64 {
        self.inner
            .offset_ms
            .saturating_add(self.inner.started.elapsed().as_millis() as u64)
    }

    pub(crate) fn progress(&self, kind: &str, value: crate::json::JsonVal) {
        let t = self.elapsed_ms();
        self.emit_raw(&format!(
            "{{\"t_ms\":{t},\"event\":\"activity\",\"kind\":\"{}\",\"data\":{}}}",
            json_escape(kind),
            value.to_json_string()
        ));
    }

    fn emit_raw(&self, line: &str) {
        let Ok(mut guard) = self.inner.file.lock() else {
            return;
        };
        if let Some(ref mut file) = *guard {
            let _ = writeln!(file, "{line}");
            let _ = file.flush();
        }
    }

    pub fn run_start(&self, branch: &str, base: &str, mode: &str, tasks: &[(String, String)]) {
        let t = self.elapsed_ms();
        let tasks_json: Vec<String> = tasks
            .iter()
            .map(|(agent, summary)| {
                format!(
                    "{{\"agent\":\"{}\",\"summary\":\"{}\"}}",
                    json_escape(agent),
                    json_escape(summary)
                )
            })
            .collect();
        self.emit_raw(&format!(
            "{{\"t_ms\":{t},\"event\":\"run_start\",\"branch\":\"{}\",\"base\":\"{}\",\"mode\":\"{}\",\"tasks\":[{}]}}",
            json_escape(branch),
            json_escape(base),
            json_escape(mode),
            tasks_json.join(",")
        ));
    }

    pub fn worker_phase(&self, agent: &str, phase: &str, detail: &str) {
        let t = self.elapsed_ms();
        self.emit_raw(&format!(
            "{{\"t_ms\":{t},\"event\":\"worker_phase\",\"agent\":\"{}\",\"phase\":\"{}\",\"detail\":\"{}\"}}",
            json_escape(agent),
            json_escape(phase),
            json_escape(detail)
        ));
    }

    pub fn land_attempt(&self, agent: &str, attempt: usize) {
        let t = self.elapsed_ms();
        self.emit_raw(&format!(
            "{{\"t_ms\":{t},\"event\":\"land_attempt\",\"agent\":\"{}\",\"attempt\":{attempt}}}",
            json_escape(agent)
        ));
    }

    pub fn guard_verdict(&self, agent: &str, guard: &str, passed: bool, detail: &str) {
        let t = self.elapsed_ms();
        self.emit_raw(&format!(
            "{{\"t_ms\":{t},\"event\":\"guard_verdict\",\"agent\":\"{}\",\"guard\":\"{}\",\"passed\":{passed},\"detail\":\"{}\"}}",
            json_escape(agent),
            json_escape(guard),
            json_escape(detail)
        ));
    }

    #[allow(clippy::too_many_arguments)]
    pub fn block_landed(
        &self,
        agent: &str,
        commit: &str,
        resolution: &str,
        summary: &str,
        files: &[String],
        agent_s: f64,
        test_s: f64,
    ) {
        let t = self.elapsed_ms();
        let files_json: Vec<String> = files
            .iter()
            .map(|f| format!("\"{}\"", json_escape(f)))
            .collect();
        self.emit_raw(&format!(
            "{{\"t_ms\":{t},\"event\":\"block_landed\",\"agent\":\"{}\",\"commit\":\"{}\",\"resolution\":\"{}\",\"summary\":\"{}\",\"files\":[{}],\"agent_s\":{agent_s:.3},\"test_s\":{test_s:.3}}}",
            json_escape(agent),
            json_escape(commit),
            json_escape(resolution),
            json_escape(summary),
            files_json.join(",")
        ));
    }

    pub fn block_rejected(&self, agent: &str, outcome: &str, detail: &str) {
        let t = self.elapsed_ms();
        self.emit_raw(&format!(
            "{{\"t_ms\":{t},\"event\":\"block_rejected\",\"agent\":\"{}\",\"outcome\":\"{}\",\"detail\":\"{}\"}}",
            json_escape(agent),
            json_escape(outcome),
            json_escape(detail)
        ));
    }

    pub fn run_finished(
        &self,
        branch: &str,
        tip: &str,
        landed: usize,
        submitted: usize,
        wall_s: f64,
    ) {
        let t = self.elapsed_ms();
        self.emit_raw(&format!(
            "{{\"t_ms\":{t},\"event\":\"run_finished\",\"branch\":\"{}\",\"tip\":\"{}\",\"landed\":{landed},\"submitted\":{submitted},\"wall_s\":{wall_s:.3}}}",
            json_escape(branch),
            json_escape(tip)
        ));
    }

    #[allow(clippy::too_many_arguments)]
    pub fn governor_update(
        &self,
        regime: &str,
        target_workers: usize,
        target_builds: usize,
        self_check: &str,
        free_disk_gb: f64,
        reason: &str,
    ) {
        let t = self.elapsed_ms();
        self.emit_raw(&format!(
            "{{\"t_ms\":{t},\"event\":\"governor_update\",\"regime\":\"{}\",\"target_workers\":{target_workers},\"target_builds\":{target_builds},\"self_check\":\"{}\",\"free_disk_gb\":{free_disk_gb:.2},\"reason\":\"{}\"}}",
            json_escape(regime),
            json_escape(self_check),
            json_escape(reason)
        ));
    }

    pub fn broker_event(&self, action: &str, priority: &str, worker: &str, detail: &str) {
        let t = self.elapsed_ms();
        self.emit_raw(&format!(
            "{{\"t_ms\":{t},\"event\":\"broker_event\",\"action\":\"{}\",\"priority\":\"{}\",\"worker\":\"{}\",\"detail\":\"{}\"}}",
            json_escape(action),
            json_escape(priority),
            json_escape(worker),
            json_escape(detail)
        ));
    }

    pub fn resource_breaker(&self, reason: &str, free_disk_gb: f64, floor_gb: f64) {
        let t = self.elapsed_ms();
        self.emit_raw(&format!(
            "{{\"t_ms\":{t},\"event\":\"resource_breaker\",\"reason\":\"{}\",\"free_disk_gb\":{free_disk_gb:.2},\"floor_gb\":{floor_gb:.2}}}",
            json_escape(reason)
        ));
    }

    pub fn train_event(&self, train_id: u64, phase: &str, riders: &[String], detail: &str) {
        let t = self.elapsed_ms();
        let riders_json: Vec<String> = riders
            .iter()
            .map(|r| format!("\"{}\"", json_escape(r)))
            .collect();
        self.emit_raw(&format!(
            "{{\"t_ms\":{t},\"event\":\"train_event\",\"train_id\":{train_id},\"phase\":\"{}\",\"riders\":[{}],\"detail\":\"{}\"}}",
            json_escape(phase),
            riders_json.join(","),
            json_escape(detail)
        ));
    }

    pub fn watermark_event(
        &self,
        action: &str,
        fast_tip: &str,
        verified_watermark: &str,
        unverified: usize,
        detail: &str,
    ) {
        let t = self.elapsed_ms();
        self.emit_raw(&format!(
            "{{\"t_ms\":{t},\"event\":\"watermark_event\",\"action\":\"{}\",\"fast_tip\":\"{}\",\"verified_watermark\":\"{}\",\"unverified\":{unverified},\"detail\":\"{}\"}}",
            json_escape(action),
            json_escape(fast_tip),
            json_escape(verified_watermark),
            json_escape(detail)
        ));
    }

    pub fn publish_event(
        &self,
        policy: &str,
        target: &str,
        outcome: &str,
        tip: &str,
        detail: &str,
    ) {
        let t = self.elapsed_ms();
        self.emit_raw(&format!(
            "{{\"t_ms\":{t},\"event\":\"publish_event\",\"policy\":\"{}\",\"target\":\"{}\",\"outcome\":\"{}\",\"tip\":\"{}\",\"detail\":\"{}\"}}",
            json_escape(policy),
            json_escape(target),
            json_escape(outcome),
            json_escape(tip),
            json_escape(detail)
        ));
    }

    pub fn ssi_hazard(
        &self,
        agent: &str,
        mode: &str,
        reason: &str,
        symbols: &[String],
        peers: &[String],
        summary: &str,
    ) {
        let t = self.elapsed_ms();
        let symbols_json: Vec<String> = symbols
            .iter()
            .map(|s| format!("\"{}\"", json_escape(s)))
            .collect();
        let peers_json: Vec<String> = peers
            .iter()
            .map(|p| format!("\"{}\"", json_escape(p)))
            .collect();
        self.emit_raw(&format!(
            "{{\"t_ms\":{t},\"event\":\"ssi_hazard\",\"agent\":\"{}\",\"mode\":\"{}\",\"reason\":\"{}\",\"symbols\":[{}],\"peers\":[{}],\"summary\":\"{}\"}}",
            json_escape(agent),
            json_escape(mode),
            json_escape(reason),
            symbols_json.join(","),
            peers_json.join(","),
            json_escape(summary)
        ));
    }

    #[allow(clippy::too_many_arguments)]
    pub fn mutation_verdict(
        &self,
        scope: &str,
        mode: &str,
        passed: bool,
        killed: usize,
        survived: usize,
        timed_out: usize,
        uncompiled: usize,
        kill_rate_pct: u8,
    ) {
        let t = self.elapsed_ms();
        self.emit_raw(&format!(
            "{{\"t_ms\":{t},\"event\":\"mutation_verdict\",\"scope\":\"{}\",\"mode\":\"{}\",\"passed\":{passed},\"killed\":{killed},\"survived\":{survived},\"timed_out\":{timed_out},\"uncompiled\":{uncompiled},\"kill_rate_pct\":{kill_rate_pct}}}",
            json_escape(scope),
            json_escape(mode),
        ));
    }

    #[allow(clippy::too_many_arguments)]
    pub fn structural_merge(
        &self,
        agent: &str,
        resolved_hunks: usize,
        append_hunks: usize,
        import_hunks: usize,
        delimited_list_hunks: usize,
        kv_hunks: usize,
        remaining_conflicts: usize,
    ) {
        let t = self.elapsed_ms();
        self.emit_raw(&format!(
            "{{\"t_ms\":{t},\"event\":\"structural_merge\",\"agent\":\"{}\",\"resolved_hunks\":{resolved_hunks},\"append_hunks\":{append_hunks},\"import_hunks\":{import_hunks},\"delimited_list_hunks\":{delimited_list_hunks},\"kv_hunks\":{kv_hunks},\"remaining_conflicts\":{remaining_conflicts}}}",
            json_escape(agent),
        ));
    }
}

pub use crate::json::json_escape;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_escape_handles_quotes_newlines_and_backslashes() {
        assert_eq!(json_escape("a\"b\\c\nd\te"), "a\\\"b\\\\c\\nd\\te");
    }
}
