//! Reconstruct activity from the same append-only stream used by Blocks.
//! Spans are matched by ID so overlapping checks never multiply wall time.
use crate::events::EventLog;
use crate::json::{field, obj, string};
use crate::json::{parse_json, JsonVal as J};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use swarm_workspace::nofollow::open_regular_no_follow;

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}
fn num(n: u64) -> J {
    J::Num(n as f64)
}
fn number(v: &J, k: &str) -> u64 {
    v.get(k).and_then(J::as_u64).unwrap_or_default()
}

pub(crate) fn start(log: &EventLog, jobs: usize) {
    log.progress(
        "start",
        obj([("epoch", num(now())), ("jobs", num(jobs as u64))]),
    );
}

pub(crate) fn task(log: &EventLog, index: usize, name: &str, deps: &[usize], done: bool) {
    log.progress(
        "task",
        obj([
            ("agent", string(format!("agent-{}", index + 1))),
            ("name", string(name.chars().take(140).collect::<String>())),
            (
                "deps",
                J::Arr(
                    deps.iter()
                        .map(|d| string(format!("agent-{}", d + 1)))
                        .collect(),
                ),
            ),
            ("done", J::Bool(done)),
        ]),
    );
}

static SEQ: AtomicU64 = AtomicU64::new(1);
pub(crate) struct Span(EventLog, u64);
impl Drop for Span {
    fn drop(&mut self) {
        self.0.progress("end", num(self.1));
    }
}
pub(crate) fn span(log: Option<&EventLog>, kind: &str, agent: &str) -> Option<Span> {
    let log = log?;
    let id = SEQ.fetch_add(1, Ordering::Relaxed);
    log.progress(
        "begin",
        obj([
            ("id", num(id)),
            ("kind", string(kind)),
            ("agent", string(agent)),
        ]),
    );
    Some(Span(log.clone(), id))
}

// Optional Codex JSONL hints. Never persist commands, text, paths or reasoning.
// Read a bounded amount from the original descriptor per poll and drop oversized lines.
pub(crate) struct Watch {
    file: Option<std::fs::File>,
    line: Vec<u8>,
    discard: bool,
    active: BTreeMap<String, &'static str>,
    last: std::time::Instant,
}
impl Watch {
    pub(crate) fn new(path: &Path) -> Self {
        Self {
            file: open_regular_no_follow(path).ok(),
            line: vec![],
            discard: false,
            active: BTreeMap::new(),
            last: std::time::Instant::now(),
        }
    }
    pub(crate) fn poll(&mut self, log: &EventLog, agent: &str, force: bool) {
        if !force && self.last.elapsed().as_millis() < 200 {
            return;
        }
        self.last = std::time::Instant::now();
        let Some(file) = self.file.as_mut() else {
            return;
        };
        let mut bytes = [0; 16384];
        let Ok(n) = file.read(&mut bytes) else { return };
        let mut changed = false;
        for &b in &bytes[..n] {
            if b != b'\n' {
                if self.line.len() < 32768 {
                    self.line.push(b)
                } else {
                    self.discard = true
                }
                continue;
            }
            if self.discard {
                // A long completion might otherwise leave a tool active indefinitely.
                if !self.active.is_empty() {
                    self.active.clear();
                    changed = true;
                }
            } else if let Some(e) = std::str::from_utf8(&self.line)
                .ok()
                .filter(|s| s.starts_with('{'))
                .and_then(|s| parse_json(s).ok())
            {
                changed |= observe(&mut self.active, &e);
            }
            self.line.clear();
            self.discard = false;
        }
        if changed {
            let phase = [
                "worker_tests",
                "coordination",
                "editing",
                "tool",
                "provider_wait",
            ]
            .into_iter()
            .find(|p| self.active.values().any(|v| v == p))
            .unwrap_or("runner");
            log.worker_phase(agent, phase, "");
        }
    }
}

fn observe(active: &mut BTreeMap<String, &'static str>, event: &J) -> bool {
    if field(event, "type") == "swarm.activity" {
        match field(event, "phase") {
            "provider_wait" => {
                active.insert("provider".into(), "provider_wait");
            }
            "running" => {
                active.remove("provider");
            }
            _ => return false,
        }
        return true;
    }
    let Some(item) = event.get("item") else {
        return false;
    };
    let id = field(item, "id");
    if id.is_empty() || id.len() > 128 {
        return false;
    }
    let phase = match field(item, "type") {
        "file_change" => "editing",
        "command_execution" => {
            let cmd = field(item, "command");
            if [
                ".swarm/accept",
                ".swarm/check",
                "cargo test",
                "pytest",
                "npm test",
                "scripts/verify.sh",
            ]
            .iter()
            .any(|key| cmd.contains(key))
            {
                "worker_tests"
            } else if cmd.contains(".swarm/") {
                "coordination"
            } else {
                "tool"
            }
        }
        "agent_message" => return field(event, "type") == "item.completed",
        _ => return false,
    };
    match field(event, "type") {
        "item.started" if active.len() < 64 => {
            active.insert(id.to_owned(), phase);
        }
        "item.completed" => {
            active.remove(id);
        }
        _ => return false,
    }
    true
}

#[derive(Default)]
struct Task {
    name: String,
    deps: Vec<String>,
    phase: String,
    since: u64,
    last: u64,
    totals: BTreeMap<String, u64>,
}
impl Task {
    fn set(&mut self, phase: &str, t: u64) {
        if self.phase != phase {
            self.phase = phase.to_owned();
            self.since = t
        }
        self.last = t;
    }
    fn finished(&self) -> bool {
        matches!(self.phase.as_str(), "landed" | "rejected" | "carried")
    }
    fn active(&self) -> bool {
        matches!(
            self.phase.as_str(),
            "runner"
                | "editing"
                | "worker_tests"
                | "tool"
                | "coordination"
                | "repair"
                | "provider_wait"
        )
    }
}
#[derive(Default)]
struct Timeline {
    tasks: BTreeMap<String, Task>,
    checks: BTreeMap<u64, (String, String, u64)>,
    totals: BTreeMap<String, u64>,
    tick: u64,
    epoch: u64,
    offset: u64,
    jobs: u64,
    memory: bool,
    paused: bool,
    done: bool,
    finalizing: bool,
    last: u64,
    started: bool,
    runner_ms: u64,
}
fn count(map: &mut BTreeMap<String, u64>, label: &str, ms: u64) {
    if ms != 0 {
        *map.entry(label.to_owned()).or_default() += ms;
    }
}
fn times(map: &BTreeMap<String, u64>) -> J {
    J::Obj(map.iter().map(|(k, v)| (k.clone(), num(*v))).collect())
}
fn test(k: &str) -> bool {
    matches!(
        k,
        "Baseline tests"
            | "Project tests"
            | "Acceptance"
            | "Final check"
            | "Final acceptance"
            | "Combined tests"
            | "Test retry"
    )
}
impl Timeline {
    fn check(&self) -> Option<&(String, String, u64)> {
        self.checks
            .values()
            .find(|(k, _, _)| test(k))
            .or_else(|| self.checks.values().next())
    }
    fn waiting(&self, t: &Task) -> Option<&str> {
        t.deps.iter().find_map(|id| {
            self.tasks
                .get_key_value(id)
                .filter(|(_, x)| !matches!(x.phase.as_str(), "landed" | "carried"))
                .map(|(k, _)| k.as_str())
        })
    }
    fn category(&self, t: &Task, full: bool) -> &'static str {
        match t.phase.as_str() {
            "runner" => "Runner · unclassified",
            "editing" => "Editing",
            "tool" => "Worker tools",
            "repair" => "Repair",
            "coordination" => "Coordination",
            "worker_tests" => "Testing",
            "checkout" | "building" => "Setup",
            "queued" | "land" => "Queue",
            "slot" if self.memory => "Memory limit",
            "slot" if self.paused => "Governor pause",
            "slot" => "Worker slot",
            "provider_wait" => "Provider wait",
            "pending" | "requeued" if !self.started => "Setup",
            "pending" | "requeued" if self.waiting(t).is_some() => "Dependency",
            "pending" | "requeued" if full && self.memory => "Memory limit",
            "pending" | "requeued" if self.paused => "Governor pause",
            "pending" | "requeued" if full => "Worker slot",
            _ => "Unclassified",
        }
    }
    fn slots_full(&self) -> bool {
        self.paused
            || self.jobs > 0
                && self
                    .tasks
                    .values()
                    .filter(|t| t.active() || matches!(t.phase.as_str(), "checkout" | "building"))
                    .count() as u64
                    >= self.jobs
    }
    fn advance(&mut self, t: u64) {
        let dt = t.saturating_sub(self.tick);
        if dt == 0 {
            return;
        }
        self.tick = t;
        if self.done {
            return;
        }
        let full = self.slots_full();
        let check = self.check();
        let mut wall = match check {
            Some((kind, _, _)) if test(kind) => "Testing",
            Some((kind, _, _)) if kind == "Build slot" => "Build slot",
            _ if self.finalizing => "Finalization",
            _ if !self.started => "Setup",
            _ => "Unclassified",
        };
        let order = [
            "Testing",
            "Editing",
            "Worker tools",
            "Coordination",
            "Repair",
            "Runner · unclassified",
            "Build slot",
            "Provider wait",
            "Setup",
            "Queue",
            "Governor pause",
            "Memory limit",
            "Worker slot",
            "Dependency",
            "Finalization",
            "Unclassified",
        ];
        let rank = |x: &str| order.iter().position(|v| *v == x).unwrap_or(order.len());
        let mut agent_ms = 0u64;
        let mut parts = Vec::new();
        for (id, a) in &self.tasks {
            if a.finished() {
                if self.checks.values().any(|(k, who, _)| test(k) && who == id) {
                    parts.push((id.clone(), "Testing"));
                }
                continue;
            }
            let mut kind = self.category(a, full);
            if a.active() {
                agent_ms = agent_ms.saturating_add(dt);
            }
            if self.checks.values().any(|(k, who, _)| {
                test(k)
                    && (who.split(", ").any(|x| x == id)
                        || (who.is_empty() && a.phase == "queued" && self.tasks.len() == 1))
            }) {
                kind = "Testing";
            } else if self
                .checks
                .values()
                .any(|(k, who, _)| k == "Build slot" && who.split(", ").any(|x| x == id))
            {
                kind = "Build slot";
            }
            if rank(kind) < rank(wall) {
                wall = kind;
            }
            parts.push((id.clone(), kind));
        }
        self.runner_ms = self.runner_ms.saturating_add(agent_ms);
        count(&mut self.totals, wall, dt);
        for (id, kind) in parts {
            count(&mut self.tasks.get_mut(&id).unwrap().totals, kind, dt);
        }
    }

    fn event(&mut self, e: &J) {
        let t = number(e, "t_ms").max(self.tick);
        self.advance(t);
        let id = field(e, "agent");
        match field(e, "event") {
            "activity" => {
                let data = e.get("data").unwrap_or(&J::Null);
                match field(e, "kind") {
                    "start" | "final_begin" => {
                        self.epoch = number(data, "epoch");
                        self.offset = t;
                        self.done = false;
                        self.finalizing = field(e, "kind") == "final_begin";
                        if !self.finalizing {
                            self.jobs = number(data, "jobs");
                        }
                    }
                    "task" => {
                        let who = field(data, "agent");
                        let a = self.tasks.entry(who.to_owned()).or_default();
                        a.name = field(data, "name").chars().take(140).collect();
                        a.deps = data
                            .get("deps")
                            .and_then(J::as_arr)
                            .unwrap_or_default()
                            .iter()
                            .filter_map(J::as_str)
                            .map(str::to_owned)
                            .collect();
                        a.set(
                            if data.get("done").and_then(J::as_bool) == Some(true) {
                                "carried"
                            } else {
                                "pending"
                            },
                            t,
                        );
                    }
                    "begin" => {
                        let k = field(data, "kind");
                        if test(k) || k == "Build slot" {
                            self.checks.insert(
                                number(data, "id"),
                                (k.to_owned(), field(data, "agent").to_owned(), t),
                            );
                        }
                    }
                    "end" => {
                        if let Some((_, who, _)) =
                            self.checks.remove(&data.as_u64().unwrap_or_default())
                        {
                            for id in who.split(", ") {
                                if let Some(a) = self.tasks.get_mut(id).filter(|a| !a.finished()) {
                                    a.since = t;
                                    a.last = t;
                                }
                            }
                        }
                    }
                    "final_end" => {
                        self.done = true;
                        self.checks.clear();
                    }
                    _ => return,
                }
            }
            "run_start" => {
                self.started = true;
                for entry in e.get("tasks").and_then(J::as_arr).unwrap_or_default() {
                    let a = self
                        .tasks
                        .entry(field(entry, "agent").to_owned())
                        .or_default();
                    if a.phase.is_empty() {
                        a.set("pending", t);
                    }
                    if a.name.is_empty() || a.name == field(entry, "agent") {
                        a.name = field(entry, "summary").chars().take(100).collect();
                    }
                }
            }
            "worker_phase" | "block_landed" | "block_rejected" | "land_attempt"
                if id.starts_with("agent-") =>
            {
                let phase = match field(e, "event") {
                    "block_landed" => "landed",
                    "block_rejected" => "rejected",
                    "land_attempt" => "land",
                    _ => field(e, "phase"),
                };
                let a = self.tasks.entry(id.into()).or_default();
                if !a.finished() || matches!(phase, "checkout" | "rejected" | "landed" | "repair") {
                    a.set(if phase == "spawned" { "pending" } else { phase }, t);
                }
            }
            "governor_update" => {
                self.jobs = number(e, "target_workers");
                self.paused = self.jobs == 0;
                self.memory = ["ram", "memory", "swap", "memavailable", "oom"]
                    .iter()
                    .any(|s| field(e, "reason").to_ascii_lowercase().contains(s));
                return;
            }
            "run_finished" => {
                self.done = true;
                self.checks.clear();
            }
            "train_event" | "publish_event" | "guard_verdict" => {}
            _ => return,
        }
        self.last = t;
    }

    fn json(&mut self, running: bool, epoch: u64) -> J {
        let live = running && !self.done;
        if live && self.epoch != 0 {
            self.advance(self.offset.saturating_add(epoch.saturating_sub(self.epoch)));
        }
        let elapsed = self.tick;
        let mut landed = 0;
        let mut rows = Vec::new();
        let full = self.slots_full();
        let mut active = 0;
        let mut next_wait = None;
        for (id, a) in &self.tasks {
            let (label, reason, next) = match a.phase.as_str() {
                "carried" | "landed" => {
                    landed += 1;
                    ("Landed", String::new(), "Included in the result")
                }
                "rejected" => ("Rejected", String::new(), "Review the failed submission"),
                _ if !live => ("Stopped", String::new(), "Check the run outcome"),
                "checkout" | "building" => {
                    ("Preparing workspace", String::new(), "Start the runner")
                }
                "editing" => ("Applying edits", String::new(), "Continue worker session"),
                "tool" => ("Running a tool", String::new(), "Return the tool result"),
                "worker_tests" => ("Worker tests", String::new(), "Check the result"),
                "coordination" => ("Coordinating", String::new(), "Return to the task"),
                "repair" => ("Repairing", String::new(), "Recheck the submission"),
                "runner" => (
                    "Runner active",
                    String::new(),
                    "Next tool action or submission",
                ),
                "provider_wait" => (
                    "Waiting",
                    "Provider response (runner reported)".into(),
                    "Receive model output",
                ),
                "slot" => (
                    "Waiting",
                    if self.memory {
                        "Worker slot · memory throttling"
                    } else if self.paused {
                        "Governor pause"
                    } else {
                        "Worker slot"
                    }
                    .into(),
                    "Start checkout",
                ),
                "queued" | "land" => (
                    "Submitted",
                    "Integration queue".into(),
                    "Verify the candidate",
                ),
                "pending" | "requeued" => {
                    if let Some(dep) = self.waiting(a) {
                        let name = &self.tasks[dep].name;
                        (
                            "Blocked",
                            format!("{name} ({dep})"),
                            "Prerequisite must land",
                        )
                    } else {
                        let why = if !self.started {
                            "Baseline and setup"
                        } else if full && self.memory {
                            "Worker slot · memory throttling"
                        } else if self.paused {
                            "Governor pause"
                        } else if full {
                            "Worker slot"
                        } else {
                            "Scheduling"
                        };
                        (
                            "Waiting",
                            why.to_owned(),
                            if a.phase == "requeued" {
                                "Restart from verified work"
                            } else {
                                "Start checkout"
                            },
                        )
                    }
                }
                _ => ("Unknown", String::new(), "Await the next event"),
            };
            if !reason.is_empty() && next_wait.is_none() {
                let task = if a.name.is_empty() { id } else { &a.name };
                next_wait = Some(format!("{task} is waiting for {reason}"));
            }
            if a.active() {
                active += 1;
            }
            let check = self
                .checks
                .values()
                .find(|(_, who, _)| who.split(", ").any(|x| x == id));
            let since = check.map_or(a.since, |v| v.2);
            let quiet = elapsed.saturating_sub(a.last.max(since));
            rows.push(obj([
                ("agent", string(id)),
                ("task", string(&a.name)),
                ("phase", string(check.map_or(label, |v| v.0.as_str()))),
                ("phase_ms", num(elapsed.saturating_sub(since))),
                ("quiet_ms", num(quiet)),
                ("last_ms", num(a.last)),
                ("stale", J::Bool(live && !a.finished() && quiet >= 60000)),
                (
                    "waiting",
                    string(if check.is_some() { "" } else { &reason }),
                ),
                (
                    "next",
                    string(if check.is_some_and(|v| v.0 == "Build slot") {
                        "Acquire a build permit"
                    } else if check.is_some() {
                        "Inspect the test result"
                    } else {
                        next
                    }),
                ),
                ("times", times(&a.totals)),
            ]));
        }
        let (focus, next) = if !live {
            (
                if self.done {
                    "Run recorded"
                } else {
                    "No live coordinator"
                }
                .to_owned(),
                "Review the recorded result",
            )
        } else if let Some((kind, who, _)) = self.check() {
            let label = if who.is_empty() {
                kind.clone()
            } else {
                format!("{kind} · {who}")
            };
            let next = match kind.as_str() {
                "Build slot" => "Wait for a build permit",
                "Baseline tests" => "Check the baseline before integration",
                "Final acceptance" | "Final check" | "Combined tests" => {
                    "Finish verifying the combined result"
                }
                _ => "Integrate on success or inspect the failure",
            };
            (
                if active == 0 && test(kind) && self.started && kind != "Baseline tests" {
                    format!("Verification only · {label}")
                } else {
                    label
                },
                next,
            )
        } else if self.finalizing {
            (
                "Finalizing the combined result".into(),
                "Record the final verdict",
            )
        } else if !self.started {
            ("Preparing the run".into(), "Check the baseline")
        } else if active > 0 {
            (
                format!(
                    "{active} active · {}",
                    next_wait.unwrap_or_else(|| "awaiting worker progress".into())
                ),
                "Check the next submission",
            )
        } else if let Some(wait) = next_wait {
            (wait, "Waiting for the scheduler or queue")
        } else {
            ("Integrating results".into(), "Record the outcome")
        };
        obj([
            ("live", J::Bool(live)),
            ("elapsed_ms", num(elapsed)),
            ("agent_ms", num(self.runner_ms)),
            ("since_progress_ms", num(elapsed.saturating_sub(self.last))),
            ("focus", string(focus)),
            ("next", string(next)),
            ("landed", num(landed)),
            ("tasks", J::Arr(rows)),
            ("wall", times(&self.totals)),
            ("memory_limited", J::Bool(self.memory)),
            ("workers", num(self.jobs)),
            (
                "check_ms",
                self.check()
                    .map_or(J::Null, |v| num(elapsed.saturating_sub(v.2))),
            ),
        ])
    }
}

fn load(dir: &Path) -> Option<Timeline> {
    let file = open_regular_no_follow(&dir.join("events.jsonl")).ok()?;
    if file.metadata().ok()?.len() > 32 * 1024 * 1024 {
        return None;
    }
    let mut state = Timeline::default();
    let mut reader = BufReader::new(file.take(32 * 1024 * 1024));
    let mut line = String::new();
    while reader.read_line(&mut line).ok()? > 0 {
        if line.ends_with('\n') {
            if let Ok(e) = parse_json(&line) {
                state.event(&e);
            }
        }
        line.clear();
    }
    (state.epoch != 0).then_some(state)
}
pub(crate) fn snapshot(dir: &Path, running: bool) -> J {
    load(dir).map_or(J::Null, |mut state| state.json(running, now()))
}

pub(crate) fn save(dir: &Path) {
    let value = snapshot(dir, false);
    if value != J::Null {
        let _ = swarm_workspace::write_atomic(
            &dir.join("progress.json"),
            value.to_json_string().as_bytes(),
        );
    }
}

pub(crate) struct Final<'a> {
    after_save: fn(&Path),
    dir: &'a Path,
    log: EventLog,
}
impl<'a> Final<'a> {
    pub(crate) fn start(dir: &'a Path, after_save: fn(&Path)) -> Option<Self> {
        let offset = load(dir)?.tick;
        let log = EventLog::continuing(dir, offset);
        log.progress("final_begin", obj([("epoch", num(now()))]));
        Some(Self {
            dir,
            log,
            after_save,
        })
    }
}
impl Drop for Final<'_> {
    fn drop(&mut self) {
        self.log.progress("final_end", J::Null);
        save(self.dir);
        (self.after_save)(self.dir);
    }
}

pub(crate) fn final_span(check: &Option<Final<'_>>, kind: &str, agent: &str) -> Option<Span> {
    span(check.as_ref().map(|c| &c.log), kind, agent)
}

pub(crate) struct Repair<'a>(&'a EventLog, &'a str);
impl<'a> Repair<'a> {
    pub(crate) fn new(log: Option<&'a EventLog>, workspace: &'a Path) -> Option<Self> {
        let id = workspace.file_name()?.to_str()?;
        let log = log?;
        log.worker_phase(id, "repair", "");
        Some(Self(log, id))
    }
}
impl Drop for Repair<'_> {
    fn drop(&mut self) {
        self.0.worker_phase(self.1, "queued", "");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run() -> Timeline {
        let mut state = Timeline::default();
        state.event(
            &parse_json(r#"{"event":"activity","kind":"start","data":{"epoch":1000,"jobs":2}}"#)
                .unwrap(),
        );
        state.event(&parse_json(r#"{"event":"run_start","tasks":[{"agent":"agent-1","summary":"one"},{"agent":"agent-2","summary":"two"}]}"#).unwrap());
        state
    }

    fn phase(state: &mut Timeline, t: u64, id: &str, name: &str) {
        state.event(&obj([
            ("t_ms", num(t)),
            ("event", string("worker_phase")),
            ("agent", string(id)),
            ("phase", string(name)),
        ]));
    }

    #[test]
    fn overlapping_gates_never_multiply_wall_time_or_charge_queue_twice() {
        let mut s = run();
        phase(&mut s, 0, "agent-1", "runner");
        phase(&mut s, 20, "agent-2", "editing");
        phase(&mut s, 100, "agent-1", "queued");
        s.event(&parse_json(r#"{"t_ms":110,"event":"activity","kind":"begin","data":{"id":1,"agent":"agent-1","kind":"Project tests"}}"#).unwrap());
        s.event(&parse_json(r#"{"t_ms":120,"event":"activity","kind":"begin","data":{"id":2,"agent":"agent-2","kind":"Acceptance"}}"#).unwrap());
        s.event(&parse_json(r#"{"t_ms":140,"event":"activity","kind":"end","data":1}"#).unwrap());
        s.event(&parse_json(r#"{"t_ms":160,"event":"activity","kind":"end","data":2}"#).unwrap());
        phase(&mut s, 165, "agent-2", "queued");
        let p = s.json(true, 1180);
        assert_eq!(number(&p, "agent_ms"), 245);
        assert_eq!(s.totals["Testing"], 50);
        assert_eq!(s.totals.values().sum::<u64>(), 180);
        assert_eq!(s.tasks["agent-1"].totals["Queue"], 50);
        assert_eq!(s.tasks["agent-1"].totals["Testing"], 30);
    }

    #[test]
    fn memory_limits_are_not_progress_and_stale_agents_stay_visible() {
        let mut s = run();
        phase(&mut s, 5, "agent-1", "runner");
        phase(&mut s, 10, "agent-2", "slot");
        s.event(&parse_json(r#"{"t_ms":11,"event":"governor_update","target_workers":1,"reason":"compressed RAM"}"#).unwrap());
        let p = s.json(true, 71000);
        let rows = p.get("tasks").unwrap().as_arr().unwrap();
        assert_eq!(rows[0].get("stale"), Some(&J::Bool(true)));
        assert_eq!(number(&p, "since_progress_ms"), 69990);
        assert!(field(&rows[1], "waiting").contains("memory"));
        assert_eq!(s.tasks["agent-2"].totals["Memory limit"], 69989);
    }

    #[test]
    fn paused_governor_and_build_permit_waits_are_separate_from_a_retry() {
        let mut s = run();
        phase(&mut s, 1, "agent-1", "queued");
        s.event(&parse_json(r#"{"t_ms":2,"event":"governor_update","target_workers":0,"reason":"Linux MemAvailable"}"#).unwrap());
        s.event(&parse_json(r#"{"t_ms":3,"event":"activity","kind":"begin","data":{"id":1,"agent":"agent-1","kind":"Build slot"}}"#).unwrap());
        s.event(&parse_json(r#"{"t_ms":10,"event":"activity","kind":"end","data":1}"#).unwrap());
        s.event(&parse_json(r#"{"t_ms":10,"event":"activity","kind":"begin","data":{"id":2,"agent":"agent-1","kind":"Test retry"}}"#).unwrap());
        let p = s.json(true, 1020);
        assert!(field(&p, "focus").contains("Test retry"));
        assert_eq!(s.tasks["agent-1"].totals["Build slot"], 7);
        assert_eq!(s.tasks["agent-1"].totals["Testing"], 10);
        assert_eq!(s.tasks["agent-2"].totals["Memory limit"], 18);
    }

    #[test]
    fn terminal_times_freeze_and_later_verification_excludes_the_idle_gap() {
        let mut s = run();
        s.event(&parse_json(r#"{"t_ms":10,"event":"run_finished"}"#).unwrap());
        s.event(
            &parse_json(
                r#"{"t_ms":10,"event":"activity","kind":"final_begin","data":{"epoch":900000}}"#,
            )
            .unwrap(),
        );
        s.event(&parse_json(r#"{"t_ms":20,"event":"activity","kind":"begin","data":{"id":3,"agent":"","kind":"Final check"}}"#).unwrap());
        let p = s.json(true, 900100);
        assert!(field(&p, "focus").contains("Verification only"));
        assert_eq!(number(&p, "check_ms"), 90);
        s.event(&parse_json(r#"{"t_ms":111,"event":"activity","kind":"final_end"}"#).unwrap());
        assert_eq!(number(&s.json(true, 9999999), "elapsed_ms"), 111);
        assert_eq!(s.totals.values().sum::<u64>(), 111);
    }

    #[test]
    fn runner_hints_allow_only_known_categories() {
        let mut active = BTreeMap::new();
        let mut observe_line = |line: &str| observe(&mut active, &parse_json(line).unwrap());
        assert!(!observe_line(
            r#"{"type":"item.started","item":{"id":"x","type":"reasoning","text":"private"}}"#
        ));
        assert!(!observe_line(
            r#"{"type":"swarm.activity","phase":"landed"}"#
        ));
        assert!(observe_line(
            r#"{"type":"swarm.activity","phase":"provider_wait"}"#
        ));
        assert!(observe_line(
            r#"{"type":"swarm.activity","phase":"running"}"#
        ));
        assert!(observe_line(
            r#"{"type":"item.started","item":{"id":"x","type":"command_execution","command":"cargo test secret"}}"#
        ));
        assert_eq!(
            active.values().copied().collect::<Vec<_>>(),
            ["worker_tests"]
        );
    }
}
