//! Task frontmatter and the dependency DAG between tasks.
//!
//! A task file may start with a small YAML-like block:
//!
//! ```text
//! ---
//! name: api
//! depends_on: [schema, auth]
//! model: opus
//! runner: claude -p --allowedTools "Bash Edit"
//! budget_usd: 2.5
//! ---
//! Implement the API.
//! ```
//!
//! Only this subset is understood. Invalid values are ignored. Unknown keys
//! are ignored too, and `swarm run` warns about each one.

use std::collections::VecDeque;
use std::fs;
use std::io;
use std::path::Path;

/// Metadata read from a task file's frontmatter.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TaskMeta {
    pub name: Option<String>,
    pub depends_on: Vec<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub runner: Option<Vec<String>>,
    pub budget_usd: Option<f64>,
    /// Optional test file paths / globs / test IDs intentionally modified or
    /// removed by this task (honored by `ProtectMode::Identity`).
    pub allow_test_changes: Vec<String>,
    /// Optional shell command the queue runs on the candidate after the test
    /// gate. The task only lands when it exits 0.
    pub accept: Option<String>,
    /// Also require acceptance before spending a gate on this candidate.
    pub accept_first: bool,
}

/// Split a task into its metadata and body.
///
/// Without a leading `---` ... `---` block, the metadata is empty and the body
/// is `raw` unchanged.
pub fn parse_task_frontmatter(raw: &str) -> (TaskMeta, String) {
    let unchanged = || (TaskMeta::default(), raw.to_string());
    let mut lines = raw.split_inclusive('\n');
    let Some(first) = lines.next() else {
        return unchanged();
    };
    if first.trim_start_matches('\u{feff}').trim_end() != "---" {
        return unchanged();
    }

    let mut block = Vec::new();
    let mut consumed = first.len();
    for line in lines {
        consumed += line.len();
        if line.trim_end() == "---" {
            return (parse_block(&block), raw[consumed..].to_string());
        }
        block.push(line.trim());
    }
    unchanged()
}

/// The keys a task's frontmatter may set.
pub const FRONTMATTER_KEYS: [&str; 9] = [
    "name",
    "depends_on",
    "model",
    "effort",
    "runner",
    "budget_usd",
    "allow_test_changes",
    "accept",
    "accept_first",
];

/// The keys in a task's frontmatter that are not understood, in the order
/// they appear, each once. They are ignored when the task is read, so a
/// misspelt `accept:` would otherwise drop the task's check without a word.
pub fn unknown_frontmatter_keys(raw: &str) -> Vec<String> {
    let mut lines = raw.lines();
    if lines
        .next()
        .is_none_or(|first| first.trim_start_matches('\u{feff}').trim_end() != "---")
    {
        return Vec::new();
    }
    let mut unknown: Vec<String> = Vec::new();
    for line in lines {
        if line.trim_end() == "---" {
            return unknown;
        }
        let line = line.trim();
        // A list item belongs to the key above it.
        if line.is_empty() || line.starts_with('#') || line.starts_with('-') {
            continue;
        }
        let Some((key, _)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim();
        if !FRONTMATTER_KEYS.contains(&key) && !unknown.iter().any(|seen| seen == key) {
            unknown.push(key.to_owned());
        }
    }
    // No closing `---`: the file has no frontmatter at all.
    Vec::new()
}

/// The warning for a task file whose frontmatter has keys that are ignored.
/// `None` when every key is understood.
pub fn unknown_frontmatter_warning(raw: &str, path: &str) -> Option<String> {
    let unknown = unknown_frontmatter_keys(raw);
    if unknown.is_empty() {
        return None;
    }
    let quoted: Vec<String> = unknown
        .iter()
        .map(|key| match closest_frontmatter_key(key) {
            Some(known) => format!("'{key}' (did you mean '{known}'?)"),
            None => format!("'{key}'"),
        })
        .collect();
    let (noun, verb) = if unknown.len() == 1 {
        ("key", "is")
    } else {
        ("keys", "are")
    };
    Some(format!(
        "task {path}: unknown frontmatter {noun} {} {verb} ignored. Known keys: {}",
        quoted.join(", "),
        FRONTMATTER_KEYS.join(", ")
    ))
}

/// The known key a misspelt one most likely stands for: within two edits.
fn closest_frontmatter_key(key: &str) -> Option<&'static str> {
    let key = key.to_ascii_lowercase().replace('-', "_");
    FRONTMATTER_KEYS
        .iter()
        .map(|known| (edit_distance(&key, known), *known))
        .filter(|(distance, _)| *distance <= 2)
        .min_by_key(|(distance, _)| *distance)
        .map(|(_, known)| known)
}

fn edit_distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut previous = row[0];
        row[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let substitute = previous + usize::from(ca != *cb);
            previous = row[j + 1];
            row[j + 1] = substitute.min(previous + 1).min(row[j] + 1);
        }
    }
    row[b.len()]
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ActiveList {
    None,
    DependsOn,
    AllowTestChanges,
}

fn parse_block(lines: &[&str]) -> TaskMeta {
    let mut meta = TaskMeta::default();
    let mut active_list = ActiveList::None;

    for line in lines {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if active_list != ActiveList::None {
            if let Some(item) = line.strip_prefix('-') {
                match active_list {
                    ActiveList::DependsOn => meta.depends_on.extend(scalar(item)),
                    ActiveList::AllowTestChanges => meta.allow_test_changes.extend(scalar(item)),
                    ActiveList::None => {}
                }
                continue;
            }
        }
        active_list = ActiveList::None;

        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        match key.trim() {
            "name" => meta.name = scalar(value),
            "accept_first" => meta.accept_first = scalar(value).as_deref() == Some("true"),
            "accept" => {
                // The whole value is a shell command: `#` and quotes are kept.
                let value = value.trim();
                // A wrapping quote pair is dropped unless the command uses
                // that quote inside (`"a" && "b"` stays as written).
                let unquoted = ['"', '\'']
                    .iter()
                    .find_map(|&q| {
                        let inner = value.strip_prefix(q)?.strip_suffix(q)?;
                        (!inner.contains(q)).then_some(inner)
                    })
                    .unwrap_or(value);
                meta.accept = (!unquoted.is_empty()).then(|| unquoted.to_owned());
            }
            "model" => meta.model = scalar(value),
            "effort" => {
                meta.effort = scalar(value)
                    .map(|v| v.to_ascii_lowercase())
                    .filter(|v| matches!(v.as_str(), "low" | "medium" | "high" | "xhigh" | "max"));
            }
            "depends_on" => {
                let value = strip_comment(value);
                if value.is_empty() {
                    active_list = ActiveList::DependsOn;
                } else {
                    let inner = value
                        .strip_prefix('[')
                        .and_then(|v| v.strip_suffix(']'))
                        .unwrap_or(value);
                    meta.depends_on.extend(inline_dependencies(inner));
                }
            }
            "allow_test_changes" => {
                let value = strip_comment(value);
                if value.is_empty() {
                    active_list = ActiveList::AllowTestChanges;
                } else {
                    let inner = value
                        .strip_prefix('[')
                        .and_then(|v| v.strip_suffix(']'))
                        .unwrap_or(value);
                    meta.allow_test_changes
                        .extend(inner.split(',').filter_map(scalar));
                }
            }
            "runner" => {
                let words = split_shell_words(value);
                meta.runner = (!words.is_empty()).then_some(words);
            }
            "budget_usd" => {
                meta.budget_usd = scalar(value)
                    .and_then(|v| v.parse::<f64>().ok())
                    .filter(|v| v.is_finite() && *v >= 0.0);
            }
            _ => {}
        }
    }
    meta
}

fn inline_dependencies(value: &str) -> impl Iterator<Item = String> + '_ {
    let mut quote = None;
    let mut at_start = true;
    value
        .split(move |c: char| {
            match quote {
                Some(q) if c == q => quote = None,
                Some(_) => {}
                None if c == ',' => {
                    at_start = true;
                    return true;
                }
                None if at_start && matches!(c, '"' | '\'') => quote = Some(c),
                None => {}
            }
            at_start &= c.is_whitespace();
            false
        })
        .filter_map(scalar)
}

/// Drop a trailing ` # comment` that is not inside quotes.
fn strip_comment(value: &str) -> &str {
    let mut quote = None;
    let mut previous = None;
    for (i, c) in value.char_indices() {
        let starts_token = previous.is_none_or(char::is_whitespace);
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None if c == '#' && starts_token => return value[..i].trim(),
            // A quote only opens at the start of an item, so `don't` is plain text.
            None if (c == '"' || c == '\'')
                && (starts_token || matches!(previous, Some('[' | ','))) =>
            {
                quote = Some(c);
            }
            None => {}
        }
        previous = Some(c);
    }
    value.trim()
}

/// A single value with comments and surrounding quotes removed.
fn scalar(value: &str) -> Option<String> {
    let value = strip_comment(value.trim());
    let unquoted = ['"', '\'']
        .iter()
        .find_map(|&q| value.strip_prefix(q)?.strip_suffix(q))
        .unwrap_or(value);
    (!unquoted.is_empty()).then(|| unquoted.to_string())
}

pub use crate::util::split_shell_words;

fn file_stem(path: &str) -> Option<&str> {
    Path::new(path).file_stem()?.to_str()
}

pub fn parse_task_file(raw: &str, path: &str) -> (TaskMeta, String) {
    let (mut meta, body) = parse_task_frontmatter(raw);
    if meta.name.is_none() {
        meta.name = file_stem(path).map(str::to_string);
    }
    (meta, body)
}

/// Read every task file's metadata. A task without a `name` takes its file stem.
pub fn load_task_metas(task_paths: &[String]) -> io::Result<Vec<TaskMeta>> {
    task_paths.iter().map(|path| load_task_meta(path)).collect()
}

fn load_task_meta(path: &str) -> io::Result<TaskMeta> {
    let raw = fs::read_to_string(path)
        .map_err(|e| io::Error::new(e.kind(), format!("reading task {path}: {e}")))?;
    Ok(parse_task_file(&raw, path).0)
}

/// Dependencies between tasks, identified by their position in the task list.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TaskDag {
    dependencies: Vec<Vec<usize>>,
    dependents: Vec<Vec<usize>>,
}

impl TaskDag {
    /// Resolve every `depends_on` entry and reject cycles.
    ///
    /// `metas` and `task_paths` describe the same tasks in the same order.
    pub fn from_metas(metas: &[TaskMeta], task_paths: &[String]) -> Result<Self, String> {
        Self::from_metas_with_dependencies(metas, task_paths, metas.len(), std::iter::empty())
    }

    pub fn from_metas_with_dependencies(
        metas: &[TaskMeta],
        task_paths: &[String],
        user_task_count: usize,
        resolved_dependencies: impl IntoIterator<Item = (usize, usize)>,
    ) -> Result<Self, String> {
        if metas.len() != task_paths.len() {
            return Err(format!(
                "got {} task metadata entries for {} task paths",
                metas.len(),
                task_paths.len()
            ));
        }
        let label = |idx: usize| {
            metas[idx]
                .name
                .as_deref()
                .or_else(|| file_stem(&task_paths[idx]))
                .map_or_else(|| format!("agent-{}", idx + 1), str::to_string)
        };

        let mut dependencies = vec![Vec::new(); metas.len()];
        let mut dependents = vec![Vec::new(); metas.len()];
        for (idx, meta) in metas.iter().enumerate() {
            // User tasks resolve against the same task list they saw when the
            // run started, before workers could add follow-ups.
            let scope = if idx < user_task_count {
                user_task_count
            } else {
                metas.len()
            };
            for wanted in &meta.depends_on {
                let dep = resolve(wanted, &metas[..scope], &task_paths[..scope])
                    .map_err(|e| format!("task '{}': {e}", label(idx)))?;
                if dep == idx {
                    return Err(format!(
                        "task '{}' depends on itself (via '{wanted}')",
                        label(idx)
                    ));
                }
                if !dependencies[idx].contains(&dep) {
                    dependencies[idx].push(dep);
                    dependents[dep].push(idx);
                }
            }
        }
        for (idx, dep) in resolved_dependencies {
            if idx >= metas.len() || dep >= metas.len() || idx == dep {
                return Err(format!(
                    "invalid saved dependency from agent-{} to agent-{}",
                    idx.saturating_add(1),
                    dep.saturating_add(1)
                ));
            }
            if !dependencies[idx].contains(&dep) {
                dependencies[idx].push(dep);
                dependents[dep].push(idx);
            }
        }
        dependencies
            .iter_mut()
            .for_each(|deps| deps.sort_unstable());

        let dag = Self {
            dependencies,
            dependents,
        };
        if let Some(cycle) = dag.find_cycle() {
            let names: Vec<String> = cycle.into_iter().map(label).collect();
            return Err(format!("dependency cycle: {}", names.join(" -> ")));
        }
        Ok(dag)
    }

    pub fn len(&self) -> usize {
        self.dependencies.len()
    }

    pub fn is_empty(&self) -> bool {
        self.dependencies.is_empty()
    }

    pub fn has_dependencies(&self) -> bool {
        self.dependencies.iter().any(|d| !d.is_empty())
    }

    /// Tasks that `idx` waits for. Empty if `idx` is out of range.
    pub fn dependencies_of(&self, idx: usize) -> &[usize] {
        self.dependencies.get(idx).map_or(&[], Vec::as_slice)
    }

    /// Tasks that wait for `idx`. Empty if `idx` is out of range.
    pub fn dependents_of(&self, idx: usize) -> &[usize] {
        self.dependents.get(idx).map_or(&[], Vec::as_slice)
    }

    /// Group tasks so that each wave depends only on earlier waves.
    pub fn waves(&self) -> Vec<Vec<usize>> {
        let mut waiting: Vec<usize> = self.dependencies.iter().map(Vec::len).collect();
        let mut wave: Vec<usize> = (0..self.len()).filter(|&i| waiting[i] == 0).collect();
        let mut waves = Vec::new();
        while !wave.is_empty() {
            let mut next = Vec::new();
            for &idx in &wave {
                for &dependent in &self.dependents[idx] {
                    waiting[dependent] -= 1;
                    if waiting[dependent] == 0 {
                        next.push(dependent);
                    }
                }
            }
            next.sort_unstable();
            waves.push(std::mem::replace(&mut wave, next));
        }
        waves
    }

    /// A cycle as a path that starts and ends on the same task, each task
    /// depending on the one after it.
    fn find_cycle(&self) -> Option<Vec<usize>> {
        let mut resolved = vec![false; self.len()];
        for idx in self.waves().into_iter().flatten() {
            resolved[idx] = true;
        }
        // Every unresolved task has an unresolved dependency, so following
        // them must eventually revisit a task.
        let mut current = resolved.iter().position(|&done| !done)?;
        let mut path = Vec::new();
        loop {
            if let Some(start) = path.iter().position(|&i| i == current) {
                path.drain(..start);
                path.push(current);
                return Some(path);
            }
            path.push(current);
            current = *self.dependencies[current].iter().find(|&&d| !resolved[d])?;
        }
    }
}

/// Find the task a `depends_on` entry refers to.
fn resolve(wanted: &str, metas: &[TaskMeta], task_paths: &[String]) -> Result<usize, String> {
    let unique = |matches: Vec<usize>| match matches[..] {
        [] => Ok(None),
        [only] => Ok(Some(only)),
        _ => Err(format!(
            "ambiguous dependency '{wanted}': matches {} tasks",
            matches.len()
        )),
    };
    let by_name = (0..metas.len())
        .filter(|&i| metas[i].name.as_deref() == Some(wanted))
        .collect();
    if let Some(idx) = unique(by_name)? {
        return Ok(idx);
    }
    let by_stem = (0..task_paths.len())
        .filter(|&i| file_stem(&task_paths[i]) == Some(wanted))
        .collect();
    if let Some(idx) = unique(by_stem)? {
        return Ok(idx);
    }
    // Covers both `agent-<n>` and a bare `<n>`.
    wanted
        .strip_prefix("agent-")
        .unwrap_or(wanted)
        .parse::<usize>()
        .ok()
        .filter(|n| (1..=metas.len()).contains(n))
        .map(|n| n - 1)
        .ok_or_else(|| format!("unknown dependency '{wanted}'"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TaskState {
    Pending,
    Running,
    Landed,
    Failed,
    BlockedByFailure,
    /// A reserved slot for a task a worker may add while the run is going.
    Dormant,
}

/// Tracks which tasks can start as others land or fail.
///
/// The `mark_*` methods panic if the index is out of range.
#[derive(Clone, Debug)]
pub struct DagScheduler {
    dag: TaskDag,
    states: Vec<TaskState>,
}

impl DagScheduler {
    pub fn new(dag: TaskDag) -> Self {
        let states = vec![TaskState::Pending; dag.len()];
        Self { dag, states }
    }

    /// Reserve a slot for a task that does not exist yet. It is never ready
    /// and never keeps the run alive until `activate` gives it a task.
    pub fn add_dormant(&mut self) -> usize {
        self.dag.dependencies.push(Vec::new());
        self.dag.dependents.push(Vec::new());
        self.states.push(TaskState::Dormant);
        self.states.len() - 1
    }

    pub fn graph(&self) -> &TaskDag {
        &self.dag
    }

    pub fn is_dormant(&self, idx: usize) -> bool {
        self.states.get(idx) == Some(&TaskState::Dormant)
    }

    pub fn is_landed(&self, idx: usize) -> bool {
        self.states.get(idx) == Some(&TaskState::Landed)
    }

    pub fn is_failed(&self, idx: usize) -> bool {
        matches!(
            self.states.get(idx),
            Some(TaskState::Failed | TaskState::BlockedByFailure)
        )
    }

    /// True if `idx` waits, directly or through other tasks, for `target`.
    pub fn depends_transitively(&self, idx: usize, target: usize) -> bool {
        self.any_prerequisite_or_self(idx, |task| task == target)
    }

    fn any_prerequisite_or_self(&self, idx: usize, matches: impl Fn(usize) -> bool) -> bool {
        let mut seen = vec![false; self.states.len()];
        let mut stack = vec![idx];
        while let Some(current) = stack.pop() {
            if matches(current) {
                return true;
            }
            if std::mem::replace(&mut seen[current], true) {
                continue;
            }
            stack.extend(self.dag.dependencies_of(current).iter().copied());
        }
        false
    }

    fn validate_link(&self, idx: usize, dep: usize) -> Result<(), String> {
        if dep >= self.states.len() || idx >= self.states.len() {
            return Err("unknown task".to_owned());
        }
        if dep == idx || self.depends_transitively(dep, idx) {
            return Err("that would make a dependency cycle".to_owned());
        }
        if self.is_dormant(dep) {
            return Err("that task does not exist yet".to_owned());
        }
        if self.is_failed(dep) {
            return Err("that task already failed".to_owned());
        }
        // A rollback leaves running and landed descendants in their current states.
        if self.any_prerequisite_or_self(dep, |task| self.is_failed(task)) {
            return Err("a prerequisite of that task already failed".to_owned());
        }
        Ok(())
    }

    fn link(&mut self, idx: usize, dep: usize) {
        if !self.dag.dependencies[idx].contains(&dep) {
            self.dag.dependencies[idx].push(dep);
            self.dag.dependencies[idx].sort_unstable();
            self.dag.dependents[dep].push(idx);
        }
    }

    /// Turn a dormant slot into a pending task that waits for `deps`.
    pub fn activate(&mut self, idx: usize, deps: &[usize]) -> Result<(), String> {
        if !self.is_dormant(idx) {
            return Err("slot is not free".to_owned());
        }
        for &dep in deps {
            self.validate_link(idx, dep)?;
        }
        for &dep in deps {
            self.link(idx, dep);
        }
        self.states[idx] = TaskState::Pending;
        Ok(())
    }

    pub fn is_running(&self, idx: usize) -> bool {
        self.states.get(idx) == Some(&TaskState::Running)
    }

    /// Put a running task back in the queue, optionally behind `dep`.
    pub fn requeue(&mut self, idx: usize, dep: Option<usize>) -> Result<(), String> {
        if self.states.get(idx) != Some(&TaskState::Running) {
            return Err("task is not running".to_owned());
        }
        // A prerequisite may have been rolled back while this task was running.
        for &existing in self.dag.dependencies_of(idx) {
            if self.is_failed(existing) {
                return Err(format!("dependency task {} already failed", existing + 1));
            }
        }
        // A landed dependency can still have a failed ancestor.
        if self.any_prerequisite_or_self(idx, |task| self.is_failed(task)) {
            return Err(format!("a prerequisite of task {} already failed", idx + 1));
        }
        if let Some(dep) = dep {
            self.validate_link(idx, dep)?;
            self.link(idx, dep);
        }
        self.states[idx] = TaskState::Pending;
        Ok(())
    }

    /// Pending tasks whose dependencies have all landed, in ascending order.
    pub fn ready_tasks(&self) -> Vec<usize> {
        (0..self.states.len())
            .filter(|&i| {
                self.states[i] == TaskState::Pending
                    && self
                        .dag
                        .dependencies_of(i)
                        .iter()
                        .all(|&d| self.states[d] == TaskState::Landed)
            })
            .collect()
    }

    pub fn mark_running(&mut self, idx: usize) {
        self.states[idx] = TaskState::Running;
    }

    pub fn mark_landed(&mut self, idx: usize) {
        self.states[idx] = TaskState::Landed;
    }

    /// Fail `idx` and block every pending task downstream of it. Returns the
    /// newly blocked tasks in ascending order.
    pub fn mark_failed(&mut self, idx: usize) -> Vec<usize> {
        self.states[idx] = TaskState::Failed;
        let mut seen = vec![false; self.states.len()];
        let mut blocked = Vec::new();
        let mut queue = VecDeque::from([idx]);
        while let Some(current) = queue.pop_front() {
            for &dependent in self.dag.dependents_of(current) {
                if std::mem::replace(&mut seen[dependent], true) {
                    continue;
                }
                // A running or landed task can still have pending descendants.
                queue.push_back(dependent);
                if self.states[dependent] == TaskState::Pending {
                    self.states[dependent] = TaskState::BlockedByFailure;
                    blocked.push(dependent);
                }
            }
        }
        blocked.sort_unstable();
        blocked
    }

    /// The tasks downstream of `idx` that already started or landed, in
    /// ascending order. When `idx` is failed after it had landed (its work
    /// was removed again), these were built on work that is gone, and
    /// [`Self::mark_failed`] does not block them.
    pub fn started_dependents(&self, idx: usize) -> Vec<usize> {
        let mut seen = vec![false; self.states.len()];
        let mut started = Vec::new();
        let mut queue = VecDeque::from([idx]);
        while let Some(current) = queue.pop_front() {
            for &dependent in self.dag.dependents_of(current) {
                if std::mem::replace(&mut seen[dependent], true) {
                    continue;
                }
                if matches!(
                    self.states[dependent],
                    TaskState::Running | TaskState::Landed
                ) {
                    started.push(dependent);
                }
                queue.push_back(dependent);
            }
        }
        started.sort_unstable();
        started
    }

    /// True once no task is pending or running.
    pub fn is_finished(&self) -> bool {
        !self
            .states
            .iter()
            .any(|s| matches!(s, TaskState::Pending | TaskState::Running))
    }

    pub fn blocked_indices(&self) -> Vec<usize> {
        (0..self.states.len())
            .filter(|&i| self.states[i] == TaskState::BlockedByFailure)
            .collect()
    }
}

/// The command to run a task with. A task's `runner` replaces the default;
/// otherwise its `model` and `effort` are applied to the default.
pub fn apply_task_runner_override(default_runner: &[String], meta: &TaskMeta) -> Vec<String> {
    if let Some(runner) = meta.runner.as_ref().filter(|r| !r.is_empty()) {
        return runner.clone();
    }
    let mut runner = default_runner.to_vec();
    if let Some(model) = &meta.model {
        let codex = is_codex_exec(&runner);
        let end = runner
            .iter()
            .position(|arg| codex && arg == "--")
            .unwrap_or(runner.len());
        let options = &mut runner[..end];
        if let Some(flag) = options
            .iter()
            .position(|a| a == "--model" || (codex && a == "-m"))
        {
            match options.get_mut(flag + 1) {
                Some(value) => value.clone_from(model),
                None => runner.insert(end, model.clone()),
            }
        } else if let Some(arg) = options.iter_mut().find(|a| a.starts_with("--model=")) {
            *arg = format!("--model={model}");
        } else if runner.iter().any(|a| {
            matches!(
                Path::new(a).file_name().and_then(|n| n.to_str()),
                Some("claude" | "codex")
            )
        }) {
            let at = if end == runner.len() && runner.last().is_some_and(|a| a == "-") {
                end - 1
            } else {
                end
            };
            runner.splice(at..at, ["--model".to_string(), model.clone()]);
        }
    }
    if let Some(effort) = &meta.effort {
        apply_effort_override(&mut runner, effort);
    }
    runner
}

/// Apply a reasoning `effort` level to `runner` when it is Claude Code or Codex.
pub fn apply_effort_override(runner: &mut Vec<String>, effort: &str) {
    if let Some(flag) = runner.iter().position(|a| a == "--effort") {
        match runner.get_mut(flag + 1) {
            Some(value) => value.replace_range(.., effort),
            None => runner.push(effort.to_owned()),
        }
        return;
    }
    if let Some(arg) = runner.iter_mut().find(|a| a.starts_with("--effort=")) {
        *arg = format!("--effort={effort}");
        return;
    }
    if let Some(arg) = runner.iter_mut().rev().find(|a| codex_effort(a).is_some()) {
        // Preserve any attached -c or --config= prefix.
        let value = arg.rfind('=').expect("matched effort assignment") + 1;
        arg.replace_range(value.., &format!("\"{effort}\""));
        return;
    }
    if runner
        .iter()
        .any(|a| Path::new(a).file_name().and_then(|n| n.to_str()) == Some("claude"))
    {
        let end = runner.len();
        let at = if runner.last().is_some_and(|a| a == "-") {
            end - 1
        } else {
            end
        };
        runner.splice(at..at, ["--effort".to_string(), effort.to_owned()]);
    } else if is_codex_exec(runner) {
        let at = runner
            .iter()
            .position(|arg| arg == "--")
            .unwrap_or_else(|| {
                runner.len() - usize::from(runner.last().is_some_and(|arg| arg == "-"))
            });
        runner.splice(
            at..at,
            [
                "-c".to_string(),
                format!("model_reasoning_effort=\"{effort}\""),
            ],
        );
    }
}

fn is_codex_exec(runner: &[String]) -> bool {
    runner
        .first()
        .and_then(|program| Path::new(program).file_name())
        .is_some_and(|name| name == "codex")
        && runner
            .iter()
            .take_while(|arg| *arg != "--")
            .any(|arg| arg == "exec")
}

// Support both separate and attached -c/--config arguments.
fn codex_effort(arg: &str) -> Option<&str> {
    arg.strip_prefix("--config=")
        .or_else(|| arg.strip_prefix("-c"))
        .unwrap_or(arg)
        .trim_start()
        .strip_prefix("model_reasoning_effort")?
        .trim_start()
        .strip_prefix('=')
        .map(str::trim)
}

pub fn needs_codex_effort(runner: &[String]) -> bool {
    is_codex_exec(runner)
        && !runner.iter().any(|arg| {
            arg == "--effort" || arg.starts_with("--effort=") || codex_effort(arg).is_some()
        })
}

pub fn apply_planned_codex_effort(runner: &mut Vec<String>, effort: &str) -> bool {
    if !needs_codex_effort(runner) {
        return false;
    }
    apply_effort_override(runner, effort);
    true
}

fn effort_rank(raw: &str) -> Option<u8> {
    match raw.trim_matches(['"', '\'']).to_ascii_lowercase().as_str() {
        "low" => Some(0),
        "medium" => Some(1),
        "high" => Some(2),
        "xhigh" => Some(3),
        "max" => Some(4),
        _ => None,
    }
}

fn recommended_effort_rank(tier: crate::effort::EffortTier) -> u8 {
    match tier {
        crate::effort::EffortTier::Low => 0,
        crate::effort::EffortTier::Medium => 1,
        crate::effort::EffortTier::High => 2,
    }
}

/// Upgrade `runner`'s reasoning effort to `recommended` on retries without ever downgrading.
pub fn escalate_effort_on_retry(runner: &mut Vec<String>, recommended: crate::effort::EffortTier) {
    let current = runner.iter().enumerate().rev().find_map(|(i, arg)| {
        if arg == "--effort" {
            runner.get(i + 1).map(String::as_str)
        } else {
            arg.strip_prefix("--effort=").or_else(|| codex_effort(arg))
        }
    });
    let Some(current_rank) = current.and_then(effort_rank) else {
        return;
    };
    if current_rank < recommended_effort_rank(recommended) {
        apply_effort_override(runner, recommended.as_str());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    fn meta(name: &str, deps: &[&str]) -> TaskMeta {
        TaskMeta {
            name: Some(name.to_string()),
            depends_on: strings(deps),
            ..TaskMeta::default()
        }
    }

    fn build(metas: &[TaskMeta]) -> Result<TaskDag, String> {
        let paths: Vec<String> = (0..metas.len())
            .map(|i| format!("tasks/file{i}.md"))
            .collect();
        TaskDag::from_metas(metas, &paths)
    }

    fn diamond() -> TaskDag {
        build(&[
            meta("a", &[]),
            meta("b", &["a"]),
            meta("c", &["a"]),
            meta("d", &["b", "c"]),
        ])
        .unwrap()
    }

    #[test]
    fn a_misspelt_frontmatter_key_is_named_in_a_warning() {
        let raw = "---\nname: x\nacept: true\ndepends_on:\n  - a: b\n# note: no\nacept: again\npriority: 3\n---\nDo it.\n";
        assert_eq!(unknown_frontmatter_keys(raw), ["acept", "priority"]);
        let warning = unknown_frontmatter_warning(raw, "tasks/badfm.md").unwrap();
        assert!(
            warning.starts_with(
                "task tasks/badfm.md: unknown frontmatter keys 'acept' (did you mean 'accept'?), 'priority' are ignored."
            ),
            "{warning}"
        );
        assert!(warning.contains("allow_test_changes"), "{warning}");
        let one = unknown_frontmatter_warning("---\nDepends-On: a\n---\n", "t.md").unwrap();
        assert!(
            one.contains("key 'Depends-On' (did you mean 'depends_on'?) is ignored"),
            "{one}"
        );
        // Every known key, a body with colons, and a file without a closed
        // block are all quiet.
        let known = "---\nname: a\ndepends_on: [b]\nmodel: m\nrunner: r\nbudget_usd: 1\nallow_test_changes: [t]\naccept: true\n---\nnote: body\n";
        assert_eq!(unknown_frontmatter_warning(known, "t.md"), None);
        assert_eq!(unknown_frontmatter_warning("todo: write\n", "t.md"), None);
        assert_eq!(
            unknown_frontmatter_warning("---\ntodo: write\n", "t.md"),
            None
        );
    }

    #[test]
    fn parses_every_field() {
        let raw = r#"---
name: "api"
depends_on: [schema, 'auth']
model: opus # big
runner: claude -p --allowedTools "Bash Edit" 'a b'
budget_usd: 2.5
---
Do it.
---
More.
"#;
        let (meta, body) = parse_task_frontmatter(raw);
        assert_eq!(meta.name.as_deref(), Some("api"));
        assert_eq!(meta.depends_on, ["schema", "auth"]);
        assert_eq!(meta.model.as_deref(), Some("opus"));
        assert_eq!(
            meta.runner.unwrap(),
            ["claude", "-p", "--allowedTools", "Bash Edit", "a b"]
        );
        assert_eq!(meta.budget_usd, Some(2.5));
        assert_eq!(body, "Do it.\n---\nMore.\n");
    }

    #[test]
    fn parses_dependency_formats() {
        for block in [
            "depends_on: [a, b]",
            "depends_on: a, b",
            "depends_on: [\"a\",\"b\"] # both",
            "depends_on:\n  - a\n  - 'b' # second",
            "depends_on:\n- a\n\n# note\n- b",
        ] {
            let (meta, _) = parse_task_frontmatter(&format!("---\n{block}\nmodel: m\n---\n"));
            assert_eq!(meta.depends_on, ["a", "b"], "{block}");
            assert_eq!(meta.model.as_deref(), Some("m"), "{block}");
        }
        let (meta, _) = parse_task_frontmatter("---\ndepends_on: []\n---\n");
        assert!(meta.depends_on.is_empty());
    }

    #[test]
    fn inline_dependencies_keep_commas_inside_quoted_names() {
        let raw = r#"---
depends_on: [first, "one, two", 'three, four', don't, last] # comment
---
"#;
        let (meta, _) = parse_task_frontmatter(raw);
        assert_eq!(
            meta.depends_on,
            ["first", "one, two", "three, four", "don't", "last"]
        );
    }

    #[test]
    fn handles_crlf_and_invalid_values() {
        let (meta, body) =
            parse_task_frontmatter("---\r\nname: x\r\nbudget_usd: lots\r\n---\r\nbody");
        assert_eq!(meta.name.as_deref(), Some("x"));
        assert_eq!(meta.budget_usd, None);
        assert_eq!(body, "body");
    }

    #[test]
    fn leaves_text_without_frontmatter_unchanged() {
        for raw in [
            "",
            "Just a task.\n",
            "\n---\nname: x\n---\n",
            "---\nname: x\n",
        ] {
            assert_eq!(
                parse_task_frontmatter(raw),
                (TaskMeta::default(), raw.to_string())
            );
        }
    }

    #[test]
    fn splits_shell_words() {
        assert_eq!(
            split_shell_words(r#"a 'b c' "d \"e\" \n" f\ g h'i'"j" '' # tail"#),
            ["a", "b c", r#"d "e" \n"#, "f g", "hij", ""]
        );
    }

    #[test]
    fn loads_metas_with_stem_fallback() {
        let dir = std::env::temp_dir().join(format!("swarm-dag-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let plain = dir.join("plain.md");
        let named = dir.join("other.md");
        fs::write(&plain, "no frontmatter").unwrap();
        fs::write(&named, "---\nname: chosen\n---\n").unwrap();
        let paths = [plain, named].map(|p| p.to_str().unwrap().to_string());

        let metas = load_task_metas(&paths).unwrap();
        let missing = load_task_metas(&[format!("{}/absent.md", dir.display())]);
        fs::remove_dir_all(&dir).unwrap();

        assert_eq!(metas[0].name.as_deref(), Some("plain"));
        assert_eq!(metas[1].name.as_deref(), Some("chosen"));
        assert_eq!(missing.unwrap_err().kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn resolves_name_stem_agent_and_index() {
        for wanted in ["first", "file0", "agent-1", "1"] {
            let dag = build(&[meta("first", &[]), meta("second", &[wanted])]).unwrap();
            assert_eq!(dag.dependencies_of(1), [0], "{wanted}");
            assert_eq!(dag.dependents_of(0), [1], "{wanted}");
            assert!(dag.has_dependencies());
        }
    }

    #[test]
    fn name_takes_precedence_over_stem_and_index() {
        let dag = build(&[meta("x", &[]), meta("file0", &[]), meta("y", &["file0"])]).unwrap();
        assert_eq!(dag.dependencies_of(2), [1]);
        let dag = build(&[meta("x", &[]), meta("1", &[]), meta("y", &["1"])]).unwrap();
        assert_eq!(dag.dependencies_of(2), [1]);
    }

    #[test]
    fn rejects_bad_dependencies() {
        for wanted in ["nope", "0", "3", "agent-3"] {
            let err = build(&[meta("a", &[]), meta("b", &[wanted])]).unwrap_err();
            assert!(err.contains("unknown dependency"), "{err}");
        }
        let err = build(&[meta("a", &["a"])]).unwrap_err();
        assert!(err.contains("depends on itself"), "{err}");
        let err = build(&[meta("a", &[]), meta("a", &[]), meta("b", &["a"])]).unwrap_err();
        assert!(err.contains("ambiguous"), "{err}");
        assert!(TaskDag::from_metas(&[meta("a", &[])], &[]).is_err());
    }

    #[test]
    fn names_the_cycle() {
        let err = build(&[
            meta("root", &[]),
            meta("downstream", &["a"]),
            meta("a", &["root", "b"]),
            meta("b", &["c"]),
            meta("c", &["a"]),
        ])
        .unwrap_err();
        assert_eq!(err, "dependency cycle: a -> b -> c -> a");
    }

    #[test]
    fn groups_a_diamond_into_waves() {
        let dag = diamond();
        assert_eq!(dag.len(), 4);
        assert_eq!(dag.waves(), [vec![0], vec![1, 2], vec![3]]);
        let empty = build(&[]).unwrap();
        assert!(empty.is_empty() && !empty.has_dependencies());
        assert!(empty.waves().is_empty());
        assert!(DagScheduler::new(empty).is_finished());
    }

    #[test]
    fn schedules_as_dependencies_land() {
        let mut s = DagScheduler::new(diamond());
        assert_eq!(s.ready_tasks(), [0]);
        s.mark_running(0);
        assert!(s.ready_tasks().is_empty());
        s.mark_landed(0);
        assert_eq!(s.ready_tasks(), [1, 2]);
        s.mark_landed(1);
        assert_eq!(s.ready_tasks(), [2]);
        s.mark_landed(2);
        assert_eq!(s.ready_tasks(), [3]);
        assert!(!s.is_finished());
        s.mark_landed(3);
        assert!(s.is_finished());
        assert!(s.blocked_indices().is_empty());
    }

    #[test]
    fn failure_blocks_everything_downstream_once() {
        let dag = build(&[
            meta("a", &[]),
            meta("b", &["a"]),
            meta("c", &["b"]),
            meta("d", &["a"]),
            meta("e", &[]),
            meta("f", &["c", "e"]),
        ])
        .unwrap();
        let mut s = DagScheduler::new(dag);
        s.mark_running(0);
        assert_eq!(s.mark_failed(0), [1, 2, 3, 5]);
        assert_eq!(s.blocked_indices(), [1, 2, 3, 5]);
        assert_eq!(s.ready_tasks(), [4]);
        assert!(!s.is_finished());
        assert!(s.mark_failed(4).is_empty());
        assert!(s.is_finished());
    }

    #[test]
    fn allow_test_changes_parses_inline_and_block_lists() {
        let inline = "---\nname: cleanup\nallow_test_changes: [ios/Packages/SampleApp/Tests/OldCameraTests.swift, \"*LegacyTests*\"]\n---\nRemove legacy camera.\n";
        let (meta, body) = parse_task_frontmatter(inline);
        assert_eq!(meta.name.as_deref(), Some("cleanup"));
        assert_eq!(
            meta.allow_test_changes,
            vec![
                "ios/Packages/SampleApp/Tests/OldCameraTests.swift",
                "*LegacyTests*"
            ]
        );
        assert_eq!(body, "Remove legacy camera.\n");

        let block = "---\nname: rework\nallow_test_changes:\n  - Tests/OldSuite.swift\n  - OldSuite::testRemoved()\n---\nRework controls.\n";
        let (meta2, _) = parse_task_frontmatter(block);
        assert_eq!(
            meta2.allow_test_changes,
            vec!["Tests/OldSuite.swift", "OldSuite::testRemoved()"]
        );
    }

    #[test]
    fn accept_frontmatter_keeps_the_command_verbatim() {
        let (meta, body) = parse_task_frontmatter(
            "---\nname: api\naccept: python3 -m pytest tests/test_api.py -k \"get # not a comment\"\n---\nBuild it.\n",
        );
        assert_eq!(
            meta.accept.as_deref(),
            Some("python3 -m pytest tests/test_api.py -k \"get # not a comment\"")
        );
        assert_eq!(body, "Build it.\n");
        let (quoted, _) = parse_task_frontmatter("---\naccept: 'test -f \"a b.txt\"'\n---\nx\n");
        assert_eq!(quoted.accept.as_deref(), Some("test -f \"a b.txt\""));
        let (none, _) = parse_task_frontmatter("---\naccept:\n---\nx\n");
        assert_eq!(none.accept, None);
    }

    #[test]
    fn dormant_slots_stay_out_of_the_way_until_activated() {
        let dag = build(&[meta("a", &[]), meta("b", &["a"])]).unwrap();
        let mut scheduler = DagScheduler::new(dag);
        let slot = scheduler.add_dormant();
        assert_eq!(slot, 2);
        assert!(scheduler.is_dormant(slot));
        assert_eq!(scheduler.ready_tasks(), vec![0]);
        scheduler.mark_running(0);
        scheduler.mark_landed(0);
        scheduler.mark_running(1);
        scheduler.mark_landed(1);
        assert!(
            scheduler.is_finished(),
            "a dormant slot does not hold the run open"
        );

        // A spawned task waits for the tasks it names.
        assert!(
            scheduler.activate(slot, &[slot]).is_err(),
            "self-dependency"
        );
        scheduler.activate(slot, &[1]).unwrap();
        assert!(!scheduler.is_finished());
        assert_eq!(scheduler.ready_tasks(), vec![slot]);
        assert!(scheduler.activate(slot, &[]).is_err(), "already active");
    }

    #[test]
    fn requeue_puts_a_running_task_behind_another_and_rejects_cycles() {
        let dag = build(&[meta("a", &[]), meta("b", &[]), meta("c", &["b"])]).unwrap();
        let mut scheduler = DagScheduler::new(dag);
        for idx in scheduler.ready_tasks() {
            scheduler.mark_running(idx);
        }
        // `b` cannot wait for `c`, which already waits for `b`.
        assert!(scheduler.requeue(1, Some(2)).is_err());
        // `a` is not waiting on anything yet: `b` may wait for it.
        scheduler.requeue(1, Some(0)).unwrap();
        assert!(scheduler.ready_tasks().is_empty());
        assert!(
            scheduler.requeue(1, Some(0)).is_err(),
            "not running any more"
        );
        scheduler.mark_landed(0);
        assert_eq!(scheduler.ready_tasks(), vec![1]);
        scheduler.mark_running(1);
        scheduler.mark_landed(1);
        assert_eq!(scheduler.ready_tasks(), vec![2]);

        // Waiting for a task that failed is refused.
        let dag = build(&[meta("x", &[]), meta("y", &[])]).unwrap();
        let mut scheduler = DagScheduler::new(dag);
        scheduler.mark_running(0);
        scheduler.mark_running(1);
        scheduler.mark_failed(0);
        assert!(scheduler.requeue(1, Some(0)).is_err());
    }

    #[test]
    fn requeue_rejects_a_rolled_back_prerequisite_without_changing_the_graph() {
        let dag = build(&[meta("a", &[]), meta("b", &["a"]), meta("c", &[])]).unwrap();
        let mut scheduler = DagScheduler::new(dag);
        scheduler.mark_running(0);
        scheduler.mark_landed(0);
        scheduler.mark_running(1);
        scheduler.mark_running(2);
        assert!(scheduler.mark_failed(0).is_empty());

        for dep in [Some(2), None] {
            assert!(scheduler.requeue(1, dep).is_err());
            assert!(scheduler.is_running(1));
            assert_eq!(scheduler.graph().dependencies_of(1), &[0]);
            assert!(scheduler.graph().dependents_of(2).is_empty());
        }
    }

    #[test]
    fn requeue_rejects_a_rolled_back_ancestor_through_a_landed_parent() {
        let dag = build(&[
            meta("base", &[]),
            meta("parent", &["base"]),
            meta("child", &["parent"]),
        ])
        .unwrap();
        let mut scheduler = DagScheduler::new(dag);
        for idx in [0, 1] {
            scheduler.mark_running(idx);
            scheduler.mark_landed(idx);
        }
        scheduler.mark_running(2);
        scheduler.mark_failed(0);

        assert!(scheduler.is_landed(1));
        assert!(scheduler.requeue(2, None).is_err());
        assert!(scheduler.is_running(2));
        assert!(scheduler.ready_tasks().is_empty());
    }

    #[test]
    fn activation_rejects_a_rolled_back_ancestor_even_after_the_parent_lands() {
        let dag = build(&[meta("base", &[]), meta("parent", &["base"])]).unwrap();
        let mut scheduler = DagScheduler::new(dag);
        let slot = scheduler.add_dormant();
        scheduler.mark_running(0);
        scheduler.mark_landed(0);
        scheduler.mark_running(1);
        scheduler.mark_failed(0);

        assert!(scheduler.activate(slot, &[1]).is_err());
        assert!(scheduler.is_dormant(slot));
        scheduler.mark_landed(1);
        assert!(scheduler.ready_tasks().is_empty());
        assert!(scheduler.activate(slot, &[1]).is_err());
        assert!(scheduler.is_dormant(slot));
        assert!(scheduler.graph().dependencies_of(slot).is_empty());
        assert!(scheduler.graph().dependents_of(1).is_empty());
    }

    #[test]
    fn rollback_blocks_pending_descendants_through_a_running_task() {
        let dag = build(&[meta("a", &[]), meta("b", &["a"]), meta("c", &["b"])]).unwrap();
        let mut scheduler = DagScheduler::new(dag);
        scheduler.mark_running(0);
        scheduler.mark_landed(0);
        scheduler.mark_running(1);

        assert_eq!(scheduler.mark_failed(0), vec![2]);
        assert!(scheduler.is_running(1));
        scheduler.mark_landed(1);
        assert!(scheduler.ready_tasks().is_empty());
        assert!(scheduler.is_finished());
    }

    #[test]
    fn failing_a_task_that_had_landed_blocks_the_dependents_that_have_not_started() {
        // a <- b, a <- c, (a, b) <- d, c <- e
        let dag = build(&[
            meta("a", &[]),
            meta("b", &["a"]),
            meta("c", &["a"]),
            meta("d", &["a", "b"]),
            meta("e", &["c"]),
        ])
        .unwrap();
        let mut scheduler = DagScheduler::new(dag);
        scheduler.mark_running(0);
        scheduler.mark_landed(0);
        // `b` started from the tip that held `a`; `c`, `d` and `e` wait.
        scheduler.mark_running(1);
        assert_eq!(scheduler.ready_tasks(), vec![2]);

        // `a` is taken off the branch again.
        assert_eq!(scheduler.started_dependents(0), vec![1]);
        assert_eq!(scheduler.mark_failed(0), vec![2, 3, 4]);
        assert!(scheduler.is_failed(0) && !scheduler.is_landed(0));
        assert!(scheduler.ready_tasks().is_empty());
        // The running dependent is left to finish; nothing new starts after it.
        scheduler.mark_landed(1);
        assert!(scheduler.ready_tasks().is_empty());
        assert_eq!(scheduler.started_dependents(0), vec![1]);
        assert!(scheduler.is_finished());
    }

    #[test]
    fn runner_replaces_default() {
        let m = TaskMeta {
            runner: Some(strings(&["my", "tool"])),
            model: Some("opus".into()),
            ..TaskMeta::default()
        };
        assert_eq!(
            apply_task_runner_override(&strings(&["claude"]), &m),
            ["my", "tool"]
        );
    }

    #[test]
    fn model_is_applied_to_default_runner() {
        let m = TaskMeta {
            model: Some("new".into()),
            runner: Some(Vec::new()),
            ..TaskMeta::default()
        };
        let cases: &[(&[&str], &[&str])] = &[
            (
                &["claude", "--model", "old", "-p"],
                &["claude", "--model", "new", "-p"],
            ),
            (&["claude", "--model"], &["claude", "--model", "new"]),
            (&["x", "--model=old"], &["x", "--model=new"]),
            (&["claude", "-p"], &["claude", "-p", "--model", "new"]),
            (
                &["codex", "-a", "never", "exec", "-m", "old", "-"],
                &["codex", "-a", "never", "exec", "-m", "new", "-"],
            ),
            (&["python", "-m", "tool"], &["python", "-m", "tool"]),
            (
                &["/usr/bin/codex", "exec", "-"],
                &["/usr/bin/codex", "exec", "--model", "new", "-"],
            ),
            (
                &["codex", "exec", "--", "-"],
                &["codex", "exec", "--model", "new", "--", "-"],
            ),
            (
                &["codex", "exec", "--", "--model=prompt"],
                &["codex", "exec", "--model", "new", "--", "--model=prompt"],
            ),
            (&["other", "-"], &["other", "-"]),
        ];
        for (input, expected) in cases {
            assert_eq!(apply_task_runner_override(&strings(input), &m), *expected);
        }
        assert_eq!(
            apply_task_runner_override(&strings(&["claude"]), &TaskMeta::default()),
            ["claude"]
        );
    }

    #[test]
    fn effort_override_parses_frontmatter_and_rejects_invalid_values() {
        let (low_meta, _) = parse_task_frontmatter("---\neffort: LOW\n---\nTask\n");
        assert_eq!(low_meta.effort.as_deref(), Some("low"));
        let (xhigh_meta, _) = parse_task_frontmatter("---\neffort: xhigh\n---\nTask\n");
        assert_eq!(xhigh_meta.effort.as_deref(), Some("xhigh"));
        let (bad_meta, _) = parse_task_frontmatter("---\neffort: turbo\n---\nTask\n");
        assert_eq!(bad_meta.effort, None);
        assert!(unknown_frontmatter_keys("---\neffort: high\n---\nTask\n").is_empty());
    }

    #[test]
    fn effort_override_applies_to_claude_codex_and_ignores_custom_runners() {
        let meta = TaskMeta {
            effort: Some("high".into()),
            ..TaskMeta::default()
        };
        let cases: &[(&[&str], &[&str])] = &[
            (
                &["claude", "--effort", "medium", "-p"],
                &["claude", "--effort", "high", "-p"],
            ),
            (&["claude", "--effort"], &["claude", "--effort", "high"]),
            (
                &["claude", "--effort=low", "-p"],
                &["claude", "--effort=high", "-p"],
            ),
            (
                &["claude", "-p", "-"],
                &["claude", "-p", "--effort", "high", "-"],
            ),
            (
                &["/usr/local/bin/claude", "-p"],
                &["/usr/local/bin/claude", "-p", "--effort", "high"],
            ),
            (
                &[
                    "codex",
                    "exec",
                    "-c",
                    "model_reasoning_effort=\"medium\"",
                    "-",
                ],
                &[
                    "codex",
                    "exec",
                    "-c",
                    "model_reasoning_effort=\"high\"",
                    "-",
                ],
            ),
            (&["custom-runner", "-"], &["custom-runner", "-"]),
        ];
        for (input, expected) in cases {
            assert_eq!(
                apply_task_runner_override(&strings(input), &meta),
                *expected
            );
        }
    }

    #[test]
    fn effort_override_respects_the_last_codex_setting_on_retry() {
        let mut runner = strings(&[
            "codex",
            "exec",
            "-c",
            "model_reasoning_effort=low",
            "--config=model_reasoning_effort=high",
            "-",
        ]);
        let original = runner.clone();
        escalate_effort_on_retry(&mut runner, crate::effort::EffortTier::Medium);
        assert_eq!(runner, original);
        apply_effort_override(&mut runner, "low");
        assert_eq!(runner[4], r#"--config=model_reasoning_effort="low""#);
        assert!(!needs_codex_effort(&strings(&["wrapper", "codex", "exec"])));
        assert!(!needs_codex_effort(&strings(&[
            "codex",
            "exec",
            "-cmodel_reasoning_effort=high"
        ])));
    }

    #[test]
    fn effort_override_escalates_on_retry_without_downgrading() {
        let mut low_claude = strings(&["claude", "--effort", "low", "-p"]);
        escalate_effort_on_retry(&mut low_claude, crate::effort::EffortTier::High);
        assert_eq!(low_claude, ["claude", "--effort", "high", "-p"]);

        let mut med_codex = strings(&[
            "codex",
            "exec",
            "-c",
            "model_reasoning_effort=\"medium\"",
            "-",
        ]);
        escalate_effort_on_retry(&mut med_codex, crate::effort::EffortTier::High);
        assert_eq!(
            med_codex,
            [
                "codex",
                "exec",
                "-c",
                "model_reasoning_effort=\"high\"",
                "-"
            ]
        );

        let mut high_claude = strings(&["claude", "--effort=high", "-p"]);
        escalate_effort_on_retry(&mut high_claude, crate::effort::EffortTier::Medium);
        assert_eq!(high_claude, ["claude", "--effort=high", "-p"]);

        let mut max_claude = strings(&["claude", "--effort", "max", "-p"]);
        escalate_effort_on_retry(&mut max_claude, crate::effort::EffortTier::High);
        assert_eq!(max_claude, ["claude", "--effort", "max", "-p"]);
    }
}
