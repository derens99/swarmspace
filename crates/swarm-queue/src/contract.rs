//! Contract-First and Expand-Contract pre-flight decomposition helpers.
//!
//! Detects cross-task interface hazards among unordered tasks in a
//! [`crate::plan::PlanReport`] (recommending `"expand-contract"` for concurrent
//! signature mutations/renames or `"contract-first"` for shared new APIs), and
//! synthesizes a Wave-0 `contract` stub task that locks public types and
//! signatures before Wave-1 workers implement business logic in parallel.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt::Write as _;
use std::io;
use std::path::Path;

use crate::dag::parse_task_frontmatter;
use crate::json::{parse_json, JsonVal};
use swarm_core::tasks::SlicedTask;
use swarm_core::tasks::TaskAnalysis;

/// Maximum task file bytes read from disk when scanning prompt cues.
const MAX_TASK_PROMPT_BYTES: usize = 256 * 1024;

const CONTRACT_WAVE_HEADING: &str = "# Wave 0: Contract-First Interface & Expand Stubs";

pub(crate) fn worker_contract_prompt(task_prompt: &str) -> &'static str {
    if task_prompt
        .lines()
        .any(|line| line == CONTRACT_WAVE_HEADING)
    {
        "\nUse the existing Wave 0 contract task to define shared interfaces. When consumers need to coordinate on a schema, propose it here and let the dependent workers review it when they start.\n"
    } else {
        ""
    }
}

pub(crate) struct WorkerSchema {
    pub consumers: Vec<String>,
    pub fields: BTreeMap<String, String>,
    pub base_version: u64,
    pub supersedes: Option<u64>,
}

impl WorkerSchema {
    pub fn read(tree: &Path, path: &str) -> io::Result<Self> {
        let result = (|| {
            let bytes = crate::worker_git::read_tree_file(tree, path, 16 * 1024)
                .map_err(|e| e.to_string())?;
            let text = std::str::from_utf8(&bytes).map_err(|e| e.to_string())?;
            let JsonVal::Obj(mut schema) = parse_json(text)? else {
                return Err("expected a JSON object".into());
            };
            let Some(JsonVal::Arr(consumers)) = schema.remove("consumers") else {
                return Err("consumers must be an array of task names or IDs".into());
            };
            if !(1..=16).contains(&consumers.len()) {
                return Err("consumers must contain 1 to 16 tasks".into());
            }
            let consumers = consumers
                .into_iter()
                .map(|value| match value {
                    JsonVal::Str(name) => Ok(name),
                    _ => Err("consumer must be a task name or ID".to_owned()),
                })
                .collect::<Result<_, _>>()?;
            let Some(JsonVal::Obj(fields)) = schema.remove("fields") else {
                return Err("fields must map field names to types".into());
            };
            let fields = fields
                .into_iter()
                .map(|(name, value)| match value {
                    JsonVal::Str(ty) => Ok((name, ty)),
                    _ => Err(format!("field {name:?} must have a string type")),
                })
                .collect::<Result<_, _>>()?;
            let mut version = |key| match schema.remove(key) {
                None => Ok(None),
                Some(JsonVal::Num(n))
                    if n >= 0.0 && n.fract() == 0.0 && n < (1u64 << 53) as f64 =>
                {
                    Ok(Some(n as u64))
                }
                _ => Err(format!("{key} must be a non-negative integer")),
            };
            let base_version = version("base_version")?.unwrap_or(0);
            let supersedes = version("supersedes")?;
            if let Some(key) = schema.keys().next() {
                return Err(format!("unknown schema property {key:?}"));
            }
            Ok(Self {
                consumers,
                fields,
                base_version,
                supersedes,
            })
        })();
        result.map_err(|e| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("contract schema {path:?}: {e}"),
            )
        })
    }
}

/// A cross-task interface hazard between unordered concurrent tasks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InterfaceHazard {
    pub writer_task: String,
    pub reader_tasks: Vec<String>,
    pub symbols: Vec<String>,
    pub strategy: &'static str,
    pub advice: String,
}

/// Inspect unordered [`TaskAnalysis`] items for cross-task interface hazards:
///
/// 1. A rename / signature-mutation / removal task overlapping symbols
///    mentioned by unordered peer tasks -> recommends `"expand-contract"`.
/// 2. Multiple unordered tasks sharing new API symbols without a dependency
///    path -> recommends `"contract-first"`.
///
/// Reads task prompt text from `task.path` when it exists as a regular file on
/// disk and falls back to `task.name` / `task.path` cues otherwise.
pub fn detect_interface_hazards(tasks: &[TaskAnalysis]) -> Vec<InterfaceHazard> {
    let empty: BTreeMap<String, String> = BTreeMap::new();
    detect_interface_hazards_with_prompts(tasks, &empty)
}

/// Like [`detect_interface_hazards`], using explicit `prompts` keyed by task
/// name when provided (falling back to reading `task.path` on disk).
pub fn detect_interface_hazards_with_prompts(
    tasks: &[TaskAnalysis],
    prompts: &BTreeMap<String, String>,
) -> Vec<InterfaceHazard> {
    detect_interface_hazards_with_ancestors(tasks, prompts, &compute_ancestors(tasks))
}

/// Use the planner's resolved dependencies so all DAG aliases order tasks.
pub(crate) fn detect_interface_hazards_with_ancestors(
    tasks: &[TaskAnalysis],
    prompts: &BTreeMap<String, String>,
    ancestors: &[BTreeSet<usize>],
) -> Vec<InterfaceHazard> {
    if tasks.len() < 2 {
        return Vec::new();
    }

    let profiles: Vec<TaskProfile> = tasks
        .iter()
        .map(|task| build_task_profile(task, prompts.get(&task.name).map(String::as_str)))
        .collect();

    let mut expand_groups: BTreeMap<usize, (BTreeSet<usize>, BTreeSet<String>)> = BTreeMap::new();
    let mut covered_expand: BTreeSet<(usize, usize, String)> = BTreeSet::new();

    // 1. Detect expand-contract hazards (rename / signature mutation / removal
    //    overlapping symbols mentioned by unordered peer tasks).
    for a in 0..tasks.len() {
        for b in (a + 1)..tasks.len() {
            if is_ordered(ancestors, a, b) {
                continue;
            }
            let shared = shared_symbols(&profiles[a], &profiles[b]);
            if shared.is_empty() {
                continue;
            }
            if !profiles[a].has_mutation_cue && !profiles[b].has_mutation_cue {
                continue;
            }

            let (writer, reader) = pick_expand_writer(tasks, &profiles, a, b);
            let entry = expand_groups.entry(writer).or_default();
            entry.0.insert(reader);
            for sym in shared {
                covered_expand.insert((a, b, sym.clone()));
                entry.1.insert(sym);
            }
        }
    }

    let mut hazards: Vec<InterfaceHazard> = Vec::new();
    for (writer, (readers, syms)) in expand_groups {
        let writer_name = tasks[writer].name.clone();
        let reader_tasks: Vec<String> = readers.iter().map(|&i| tasks[i].name.clone()).collect();
        let symbols: Vec<String> = syms.into_iter().collect();
        let sym_list = format_symbol_list(&symbols);
        let peer_list = reader_tasks.join(", ");
        let advice = format!(
            "Expand-contract: keep compatibility aliases/old signatures for {sym_list} in Wave 0 \
             (expand), migrate peer task(s) ({peer_list}) in parallel in Wave 1, and remove the \
             old signatures in a final contraction wave."
        );
        hazards.push(InterfaceHazard {
            writer_task: writer_name,
            reader_tasks,
            symbols,
            strategy: "expand-contract",
            advice,
        });
    }

    // 2. Detect contract-first hazards (shared new symbol/API across unordered
    //    tasks not already covered by expand-contract).
    let mut symbol_participants: BTreeMap<String, BTreeSet<usize>> = BTreeMap::new();
    for a in 0..tasks.len() {
        for b in (a + 1)..tasks.len() {
            if is_ordered(ancestors, a, b) {
                continue;
            }
            let shared = shared_symbols(&profiles[a], &profiles[b]);
            for sym in shared {
                if covered_expand.contains(&(a, b, sym.clone())) {
                    continue;
                }
                let set = symbol_participants.entry(sym).or_default();
                set.insert(a);
                set.insert(b);
            }
        }
    }

    let mut contract_groups: BTreeMap<usize, (BTreeSet<usize>, BTreeSet<String>)> = BTreeMap::new();
    for (sym, participants) in symbol_participants {
        if participants.len() < 2 {
            continue;
        }
        let members: Vec<usize> = participants.into_iter().collect();
        let writer = pick_contract_writer(tasks, &profiles, &members);
        let entry = contract_groups.entry(writer).or_default();
        for &m in &members {
            // A participant can be unordered with another peer but ordered with the writer.
            if m != writer && !is_ordered(ancestors, writer, m) {
                entry.0.insert(m);
            }
        }
        entry.1.insert(sym);
    }

    for (writer, (readers, syms)) in contract_groups {
        if readers.is_empty() || syms.is_empty() {
            continue;
        }
        let writer_name = tasks[writer].name.clone();
        let reader_tasks: Vec<String> = readers.iter().map(|&i| tasks[i].name.clone()).collect();
        let symbols: Vec<String> = syms.into_iter().collect();
        let sym_list = format_symbol_list(&symbols);
        let peer_list = reader_tasks.join(", ");
        let advice = format!(
            "Contract-first: land minimal typed stubs and public signatures for {sym_list} in a \
             Wave-0 contract task (e.g. `--contract-first`), then implement bodies in parallel \
             across {writer_name} and {peer_list} in Wave 1."
        );
        hazards.push(InterfaceHazard {
            writer_task: writer_name,
            reader_tasks,
            symbols,
            strategy: "contract-first",
            advice,
        });
    }

    hazards.sort_by(|x, y| {
        x.strategy
            .cmp(y.strategy)
            .then_with(|| x.writer_task.cmp(&y.writer_task))
            .then_with(|| x.symbols.cmp(&y.symbols))
    });
    hazards
}

/// Build a tight, high-precision Wave-0 prompt instructing a worker to land
/// ONLY public types, signatures, trait/protocol stubs, and expand-phase
/// compatibility aliases across `files` without implementing full business
/// logic.
pub fn build_contract_wave_prompt(goal: &str, files: &[String]) -> String {
    let goal = goal.trim();
    let mut clean_files: Vec<&str> = Vec::new();
    let mut seen: BTreeSet<&str> = BTreeSet::new();
    for f in files {
        let trimmed = f.trim();
        if !trimmed.is_empty() && seen.insert(trimmed) {
            clean_files.push(trimmed);
        }
    }

    let mut out = String::new();
    let _ = writeln!(out, "{CONTRACT_WAVE_HEADING}");
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "Land ONLY the shared public contracts required for parallel Wave-1 workers to implement \
         the goal below without interface collisions."
    );
    let _ = writeln!(out);
    let _ = writeln!(out, "## Goal");
    let _ = writeln!(out, "{goal}");
    let _ = writeln!(out);
    let _ = writeln!(out, "## Strict Scope (Wave 0 ONLY)");
    let _ = writeln!(
        out,
        "- Define ONLY public types (structs, enums, classes, interfaces), function/method \
         signatures, trait/protocol declarations, and module exports."
    );
    let _ = writeln!(
        out,
        "- Use minimal stub bodies (`todo!()` in Rust, `fatalError(\"stub\")` in Swift, \
         `raise NotImplementedError` in Python, `throw new Error(\"stub\")` in JS/TS, \
         `panic(\"stub\")` in Go) for newly introduced functions/methods."
    );
    let _ = writeln!(
        out,
        "- When renaming or evolving an existing public symbol, add expand-phase compatibility \
         aliases or forwarding shims so every existing caller continues to compile untouched."
    );
    let _ = writeln!(
        out,
        "- Do NOT implement full business logic, algorithms, or feature bodies — Wave-1 tasks \
         will fill in implementations concurrently against these locked signatures."
    );
    let _ = writeln!(out, "- Do NOT weaken, skip, or delete any existing tests.");
    let _ = writeln!(out);
    let _ = writeln!(out, "Target files:");
    if clean_files.is_empty() {
        let _ = writeln!(
            out,
            "- Restrict edits to the minimal shared interface, type, and export files required \
             by the goal."
        );
    } else {
        for file in &clean_files {
            let _ = writeln!(out, "- {file}");
        }
    }
    let _ = writeln!(out);
    let _ = writeln!(out, "Acceptance criteria:");
    let _ = writeln!(
        out,
        "- All new public types, signatures, trait/protocol stubs, and expand-phase compatibility \
         aliases are present and cleanly exported."
    );
    let _ = writeln!(
        out,
        "- The repository compiles cleanly and all existing tests pass without modification."
    );
    let _ = writeln!(
        out,
        "- No full feature or business logic implementation is included in this commit."
    );
    out
}

/// Prepend a Wave-0 `contract` task (generated by [`build_contract_wave_prompt`])
/// and wire every Wave-1 root task to depend on it, avoiding duplicate
/// dependencies and preserving DAG acyclicity.
pub fn wrap_tasks_with_contract_wave(
    goal: &str,
    files: &[String],
    mut tasks: Vec<SlicedTask>,
) -> Vec<SlicedTask> {
    if tasks.is_empty() {
        return Vec::new();
    }

    let existing_names: BTreeSet<String> = tasks.iter().map(|t| t.name.clone()).collect();
    let contract_name = unique_contract_name(&existing_names);

    // Every root task (no dependency on another task in `tasks`) becomes a
    // Wave-1 task gated on the Wave-0 contract task. Downstream tasks that
    // already depend on Wave-1 tasks transitively wait for Wave 0.
    for task in &mut tasks {
        let has_internal_dep = task
            .depends_on
            .iter()
            .any(|dep| existing_names.contains(dep));
        if !has_internal_dep && !task.depends_on.iter().any(|d| d == &contract_name) {
            task.depends_on.push(contract_name.clone());
        }
    }

    let contract_task = SlicedTask {
        name: contract_name,
        depends_on: Vec::new(),
        model: None,
        prompt: build_contract_wave_prompt(goal, files),
    };

    let mut wrapped = Vec::with_capacity(tasks.len() + 1);
    wrapped.push(contract_task);
    wrapped.extend(tasks);
    wrapped
}

fn unique_contract_name(existing: &BTreeSet<String>) -> String {
    if !existing.contains("contract") {
        return "contract".to_owned();
    }
    if !existing.contains("contract-wave-0") {
        return "contract-wave-0".to_owned();
    }
    for n in 1usize.. {
        let candidate = format!("contract-wave-0-{n}");
        if !existing.contains(&candidate) {
            return candidate;
        }
    }
    unreachable!()
}

struct TaskProfile {
    symbols: BTreeSet<String>,
    symbol_tails: BTreeSet<String>,
    has_mutation_cue: bool,
    has_interface_cue: bool,
}

fn build_task_profile(task: &TaskAnalysis, explicit_prompt: Option<&str>) -> TaskProfile {
    let mut text = String::new();
    text.push_str(&task.name);
    text.push(' ');
    text.push_str(&task.path);
    if let Some(prompt) = explicit_prompt {
        text.push('\n');
        text.push_str(prompt);
    } else if let Some(disk_body) = read_task_body_if_present(&task.path) {
        text.push('\n');
        text.push_str(&disk_body);
    }

    let lower = text.to_ascii_lowercase();
    let words: BTreeSet<&str> = lower
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .filter(|w| !w.is_empty())
        .collect();
    let collapsed = lower.split_whitespace().collect::<Vec<_>>().join(" ");

    let has_mutation_cue = MUTATION_WORDS.iter().any(|w| words.contains(w))
        || MUTATION_PHRASES.iter().any(|p| collapsed.contains(p));
    let has_interface_cue = INTERFACE_WORDS.iter().any(|w| words.contains(w))
        || INTERFACE_PHRASES.iter().any(|p| collapsed.contains(p));

    let mut symbols: BTreeSet<String> = BTreeSet::new();
    let mut symbol_tails: BTreeSet<String> = BTreeSet::new();
    for raw in &task.mentioned_symbols {
        let sym = raw.trim();
        if sym.len() < 2 || is_ignored_symbol(sym) {
            continue;
        }
        symbols.insert(sym.to_owned());
        if let Some(tail) = qualified_symbol_tail(sym) {
            symbol_tails.insert(tail.to_owned());
        }
    }

    TaskProfile {
        symbols,
        symbol_tails,
        has_mutation_cue,
        has_interface_cue,
    }
}

fn read_task_body_if_present(path: &str) -> Option<String> {
    if path.is_empty() {
        return None;
    }
    let bytes = crate::worker_git::read_file_no_follow(Path::new(path)).ok()?;
    let slice = if bytes.len() > MAX_TASK_PROMPT_BYTES {
        &bytes[..MAX_TASK_PROMPT_BYTES]
    } else {
        &bytes[..]
    };
    let text = String::from_utf8_lossy(slice);
    let (_, body) = parse_task_frontmatter(&text);
    Some(body)
}

const MUTATION_WORDS: &[&str] = &[
    "rename",
    "renames",
    "renamed",
    "renaming",
    "refactor",
    "refactors",
    "refactored",
    "refactoring",
    "remove",
    "removes",
    "removed",
    "removing",
    "delete",
    "deletes",
    "deleted",
    "deleting",
    "replace",
    "replaces",
    "replaced",
    "replacing",
    "deprecate",
    "deprecates",
    "deprecated",
    "deprecating",
    "break",
    "breaks",
    "breaking",
    "migrate",
    "migrates",
    "migrating",
    "migration",
];

const MUTATION_PHRASES: &[&str] = &[
    "change signature",
    "change the signature",
    "update signature",
    "update the signature",
    "modify signature",
    "modify the signature",
    "alter signature",
    "change return type",
    "change parameter",
    "add parameter",
    "remove parameter",
    "breaking change",
];

const INTERFACE_WORDS: &[&str] = &[
    "interface",
    "protocol",
    "trait",
    "contract",
    "schema",
    "stub",
    "stubs",
    "api",
    "signature",
    "signatures",
    "define",
    "introduce",
];

const INTERFACE_PHRASES: &[&str] = &[
    "add method",
    "new method",
    "add function",
    "new function",
    "new struct",
    "new trait",
    "new interface",
    "new protocol",
    "new type",
    "public api",
];

fn is_ignored_symbol(sym: &str) -> bool {
    matches!(
        sym,
        "true"
            | "false"
            | "null"
            | "nil"
            | "none"
            | "None"
            | "Some"
            | "Ok"
            | "Err"
            | "self"
            | "Self"
            | "String"
            | "Vec"
            | "Option"
            | "Result"
            | "bool"
            | "usize"
            | "isize"
            | "i32"
            | "i64"
            | "u32"
            | "u64"
            | "str"
    )
}

fn qualified_symbol_tail(sym: &str) -> Option<&str> {
    let tail = sym
        .rsplit_once("::")
        .or_else(|| sym.rsplit_once('.'))
        .map(|(_, t)| t)?;
    if tail.len() < 4
        || matches!(
            tail,
            "new"
                | "run"
                | "get"
                | "set"
                | "from"
                | "into"
                | "default"
                | "clone"
                | "test"
                | "main"
                | "init"
                | "build"
                | "parse"
                | "load"
                | "save"
                | "read"
                | "write"
        )
    {
        return None;
    }
    Some(tail)
}

fn shared_symbols(a: &TaskProfile, b: &TaskProfile) -> BTreeSet<String> {
    let mut shared: BTreeSet<String> = a.symbols.intersection(&b.symbols).cloned().collect();
    for tail in &a.symbol_tails {
        if b.symbols.contains(tail) || b.symbol_tails.contains(tail) {
            shared.insert(tail.clone());
        }
    }
    for tail in &b.symbol_tails {
        if a.symbols.contains(tail) {
            shared.insert(tail.clone());
        }
    }
    shared
}

fn compute_ancestors(tasks: &[TaskAnalysis]) -> Vec<BTreeSet<usize>> {
    let name_to_idx: BTreeMap<&str, usize> = tasks
        .iter()
        .enumerate()
        .map(|(i, t)| (t.name.as_str(), i))
        .collect();

    let mut ancestors = vec![BTreeSet::new(); tasks.len()];
    for (start, (task, anc)) in tasks.iter().zip(ancestors.iter_mut()).enumerate() {
        let mut queue = VecDeque::new();
        for dep in &task.depends_on {
            if let Some(&dep_idx) = name_to_idx.get(dep.as_str()) {
                if dep_idx != start && anc.insert(dep_idx) {
                    queue.push_back(dep_idx);
                }
            }
        }
        while let Some(cur) = queue.pop_front() {
            for dep in &tasks[cur].depends_on {
                if let Some(&dep_idx) = name_to_idx.get(dep.as_str()) {
                    if dep_idx != start && anc.insert(dep_idx) {
                        queue.push_back(dep_idx);
                    }
                }
            }
        }
    }
    ancestors
}

fn is_ordered(ancestors: &[BTreeSet<usize>], a: usize, b: usize) -> bool {
    ancestors[a].contains(&b) || ancestors[b].contains(&a)
}

fn edits_file_read_by_peer(writer: &TaskAnalysis, reader: &TaskAnalysis) -> bool {
    writer
        .mentioned_files
        .iter()
        .any(|f| reader.referenced_files.contains(f) || reader.expanded_files.contains(f))
}

fn pick_expand_writer(
    tasks: &[TaskAnalysis],
    profiles: &[TaskProfile],
    a: usize,
    b: usize,
) -> (usize, usize) {
    match (profiles[a].has_mutation_cue, profiles[b].has_mutation_cue) {
        (true, false) => (a, b),
        (false, true) => (b, a),
        _ => {
            let a_feeds_b = edits_file_read_by_peer(&tasks[a], &tasks[b]);
            let b_feeds_a = edits_file_read_by_peer(&tasks[b], &tasks[a]);
            let b_wins = match (a_feeds_b, b_feeds_a) {
                (true, false) => false,
                (false, true) => true,
                _ => tasks[b].index < tasks[a].index,
            };
            if b_wins {
                (b, a)
            } else {
                (a, b)
            }
        }
    }
}

fn pick_contract_writer(
    tasks: &[TaskAnalysis],
    profiles: &[TaskProfile],
    members: &[usize],
) -> usize {
    *members
        .iter()
        .min_by_key(|&&idx| {
            let no_iface_cue = usize::from(!profiles[idx].has_interface_cue);
            let feeds_peers = members
                .iter()
                .filter(|&&other| {
                    other != idx && edits_file_read_by_peer(&tasks[idx], &tasks[other])
                })
                .count();
            (
                no_iface_cue,
                std::cmp::Reverse(feeds_peers),
                tasks[idx].index,
            )
        })
        .unwrap_or(&members[0])
}

fn format_symbol_list(symbols: &[String]) -> String {
    symbols
        .iter()
        .map(|s| format!("`{s}`"))
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dag::{TaskDag, TaskMeta};
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn make_task(
        index: usize,
        name: &str,
        path: &str,
        depends_on: &[&str],
        mentioned_files: &[&str],
        mentioned_symbols: &[&str],
    ) -> TaskAnalysis {
        TaskAnalysis {
            index,
            name: name.to_owned(),
            path: path.to_owned(),
            depends_on: depends_on.iter().map(|s| (*s).to_owned()).collect(),
            mentioned_files: mentioned_files.iter().map(|s| (*s).to_owned()).collect(),
            referenced_files: Vec::new(),
            ambiguous_paths: Vec::new(),
            expanded_files: Vec::new(),
            mentioned_symbols: mentioned_symbols.iter().map(|s| (*s).to_owned()).collect(),
            has_accept: false,
            recommended_effort: crate::effort::EffortTier::Medium,
            effort_reasons: Vec::new(),
        }
    }

    #[test]
    fn detects_expand_contract_hazard_from_task_prompt_on_disk() {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "swarm-contract-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let t1_path = dir.join("01-pricing.md");
        let t2_path = dir.join("02-checkout.md");
        fs::write(
            &t1_path,
            "---\nname: pricing\n---\nRename `calc_discount` and change signature to accept tier.\n",
        )
        .unwrap();
        fs::write(
            &t2_path,
            "---\nname: checkout\n---\nCall `calc_discount` from `src/checkout.rs`.\n",
        )
        .unwrap();

        let tasks = vec![
            make_task(
                0,
                "pricing",
                t1_path.to_str().unwrap(),
                &[],
                &["src/pricing.rs"],
                &["calc_discount"],
            ),
            make_task(
                1,
                "checkout",
                t2_path.to_str().unwrap(),
                &[],
                &["src/checkout.rs"],
                &["calc_discount"],
            ),
        ];

        let hazards = detect_interface_hazards(&tasks);
        assert_eq!(hazards.len(), 1);
        assert_eq!(hazards[0].strategy, "expand-contract");
        assert_eq!(hazards[0].writer_task, "pricing");
        assert_eq!(hazards[0].reader_tasks, vec!["checkout".to_owned()]);
        assert_eq!(hazards[0].symbols, vec!["calc_discount".to_owned()]);
        assert!(
            hazards[0].advice.contains("Wave 0"),
            "{}",
            hazards[0].advice
        );

        // Once ordered with `depends_on: [pricing]`, no hazard fires.
        let ordered = vec![
            tasks[0].clone(),
            TaskAnalysis {
                depends_on: vec!["pricing".to_owned()],
                ..tasks[1].clone()
            },
        ];
        assert!(detect_interface_hazards(&ordered).is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn detects_contract_first_hazard_for_shared_new_api_across_unordered_tasks() {
        let mut prompts = BTreeMap::new();
        prompts.insert(
            "billing-api".to_owned(),
            "Define new interface `BillingClient` and add method `charge_invoice`.".to_owned(),
        );
        prompts.insert(
            "checkout-ui".to_owned(),
            "Wire checkout screen to `BillingClient` and `charge_invoice`.".to_owned(),
        );
        prompts.insert(
            "webhook-worker".to_owned(),
            "Reconcile payment events through `BillingClient`.".to_owned(),
        );

        let tasks = vec![
            make_task(
                0,
                "billing-api",
                "missing-1.md",
                &[],
                &["src/billing.rs"],
                &["BillingClient", "charge_invoice"],
            ),
            make_task(
                1,
                "checkout-ui",
                "missing-2.md",
                &[],
                &["src/checkout.rs"],
                &["BillingClient", "charge_invoice"],
            ),
            make_task(
                2,
                "webhook-worker",
                "missing-3.md",
                &[],
                &["src/webhook.rs"],
                &["BillingClient"],
            ),
        ];

        let hazards = detect_interface_hazards_with_prompts(&tasks, &prompts);
        assert_eq!(hazards.len(), 1);
        assert_eq!(hazards[0].strategy, "contract-first");
        assert_eq!(hazards[0].writer_task, "billing-api");
        assert_eq!(
            hazards[0].reader_tasks,
            vec!["checkout-ui".to_owned(), "webhook-worker".to_owned()]
        );
        assert_eq!(
            hazards[0].symbols,
            vec!["BillingClient".to_owned(), "charge_invoice".to_owned()]
        );
        assert!(
            hazards[0].advice.contains("Wave-0"),
            "{}",
            hazards[0].advice
        );

        // Both tasks still share BillingClient with the independent webhook worker.
        let mut tasks = tasks;
        tasks[1].depends_on.push("billing-api".to_owned());
        let hazards = detect_interface_hazards_with_prompts(&tasks, &prompts);
        assert_eq!(hazards.len(), 1);
        assert_eq!(hazards[0].writer_task, "billing-api");
        assert_eq!(hazards[0].reader_tasks, ["webhook-worker"]);
        assert_eq!(hazards[0].symbols, ["BillingClient"]);
        assert!(!hazards[0].advice.contains("checkout-ui"));
    }

    #[test]
    fn wraps_tasks_with_contract_wave_preserving_dag_acyclicity_and_waves() {
        let input = vec![
            SlicedTask {
                name: "alpha".to_owned(),
                depends_on: Vec::new(),
                model: None,
                prompt: "Implement alpha".to_owned(),
            },
            SlicedTask {
                name: "beta".to_owned(),
                depends_on: Vec::new(),
                model: None,
                prompt: "Implement beta".to_owned(),
            },
            SlicedTask {
                name: "integration".to_owned(),
                depends_on: vec!["alpha".to_owned(), "beta".to_owned()],
                model: None,
                prompt: "Wire alpha and beta".to_owned(),
            },
        ];

        let files = vec!["src/types.rs".to_owned(), "src/lib.rs".to_owned()];
        let wrapped = wrap_tasks_with_contract_wave("Add billing engine", &files, input);
        assert_eq!(wrapped.len(), 4);
        assert_eq!(wrapped[0].name, "contract");
        assert!(wrapped[0].depends_on.is_empty());
        assert!(wrapped[0].prompt.contains("todo!()"));
        assert!(wrapped[0].prompt.contains("fatalError(\"stub\")"));
        assert!(wrapped[0].prompt.contains("raise NotImplementedError"));
        assert!(wrapped[0].prompt.contains("- src/types.rs"));
        assert!(wrapped[0].prompt.contains("- src/lib.rs"));

        assert_eq!(wrapped[1].depends_on, vec!["contract".to_owned()]);
        assert_eq!(wrapped[2].depends_on, vec!["contract".to_owned()]);
        // Wave-2 task already depends on Wave-1 tasks, so no redundant edge is added.
        assert_eq!(
            wrapped[3].depends_on,
            vec!["alpha".to_owned(), "beta".to_owned()]
        );

        // Verify the resulting DAG is acyclic and produces exact 3 waves.
        let metas: Vec<TaskMeta> = wrapped
            .iter()
            .map(|t| TaskMeta {
                name: Some(t.name.clone()),
                depends_on: t.depends_on.clone(),
                ..TaskMeta::default()
            })
            .collect();
        let paths: Vec<String> = wrapped.iter().map(|t| format!("{}.md", t.name)).collect();
        let dag = TaskDag::from_metas(&metas, &paths).expect("wrapped DAG must be acyclic");
        let wave_names: Vec<Vec<&str>> = dag
            .waves()
            .iter()
            .map(|w| w.iter().map(|&i| wrapped[i].name.as_str()).collect())
            .collect();
        assert_eq!(
            wave_names,
            vec![vec!["contract"], vec!["alpha", "beta"], vec!["integration"],]
        );
    }

    #[test]
    fn wrap_tasks_avoids_name_collision_when_contract_task_exists() {
        let input = vec![
            SlicedTask {
                name: "contract".to_owned(),
                depends_on: Vec::new(),
                model: None,
                prompt: "Existing contract logic".to_owned(),
            },
            SlicedTask {
                name: "worker".to_owned(),
                depends_on: vec!["contract".to_owned()],
                model: None,
                prompt: "Worker".to_owned(),
            },
        ];

        let wrapped = wrap_tasks_with_contract_wave("Goal", &[], input);
        assert_eq!(wrapped.len(), 3);
        assert_eq!(wrapped[0].name, "contract-wave-0");
        assert!(wrapped[0].depends_on.is_empty());
        assert_eq!(wrapped[1].name, "contract");
        assert_eq!(wrapped[1].depends_on, vec!["contract-wave-0".to_owned()]);
        assert_eq!(wrapped[2].depends_on, vec!["contract".to_owned()]);

        let metas: Vec<TaskMeta> = wrapped
            .iter()
            .map(|t| TaskMeta {
                name: Some(t.name.clone()),
                depends_on: t.depends_on.clone(),
                ..TaskMeta::default()
            })
            .collect();
        let paths: Vec<String> = wrapped.iter().map(|t| format!("{}.md", t.name)).collect();
        let dag = TaskDag::from_metas(&metas, &paths).expect("must remain acyclic");
        assert_eq!(dag.waves().len(), 3);
    }
}
