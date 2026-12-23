//! Static pre-flight planner: predicts which tasks are likely to collide
//! before any worker starts, and recommends `swarm run` flags to match.
//!
//! Everything here is a heuristic over task text, a shallow import scan, and
//! git co-change coupling history. Nothing is executed apart from read-only
//! git queries (`git ls-files`, `git log`, `git rev-parse`).

mod checked;
use crate::adaptive::{analyze_static_routing, CouplingReport};
use crate::cochange::CoChangeGraph;
use crate::config::SwarmConfig;
use crate::contract::{detect_interface_hazards_with_ancestors, InterfaceHazard};
use crate::dag::{parse_task_file, TaskDag, TaskMeta};
use crate::json::json_escape;
use crate::RunOptions;
pub(crate) use checked::checked_targets;
pub use checked::group_checked;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Minimum directional co-change confidence `P(neighbor | file)` used to
/// expand predicted conflict cones in `analyze_task`.
const PLAN_COCHANGE_MIN_CONF: f64 = 0.30;
/// Maximum co-change neighbors expanded per mentioned file in `analyze_task`.
const PLAN_COCHANGE_TOP_K: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictRisk {
    Low,
    Medium,
    High,
}

impl ConflictRisk {
    fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }
}

pub use swarm_core::tasks::TaskAnalysis;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConflictClique {
    pub files: Vec<String>,
    /// Files named directly by at least two tasks in this clique.
    pub direct_files: Vec<String>,
    /// Tasks with no dependency ordering between any two of them.
    pub tasks: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanReport {
    pub repo: PathBuf,
    pub tasks: Vec<TaskAnalysis>,
    pub waves: Vec<Vec<String>>,
    pub cliques: Vec<ConflictClique>,
    pub risk: ConflictRisk,
    /// CLI profile to pass, or an empty string when using the repository settings.
    pub recommended_profile: String,
    pub recommended_mode: String,
    pub recommended_gate_lanes: usize,
    pub recommended_flags: Vec<String>,
    pub rationale: Vec<String>,
    /// Cross-task interface hazards detected across unordered concurrent tasks.
    pub interface_hazards: Vec<InterfaceHazard>,
    /// Zero-token static coupling analysis across files mentioned by the tasks.
    pub static_coupling: Option<CouplingReport>,
}

impl PlanReport {
    /// Arguments to pass to `swarm run`, excluding paths, test and runner commands.
    pub fn recommended_run_args(&self) -> Vec<String> {
        let mut args = Vec::new();
        if !self.recommended_profile.is_empty() {
            args.extend(["--profile".to_owned(), self.recommended_profile.clone()]);
        }
        args.extend([
            self.recommended_mode.clone(),
            "--gate-lanes".to_owned(),
            self.recommended_gate_lanes.to_string(),
        ]);
        for flag in &self.recommended_flags {
            if let Some((name, value)) = flag.split_once(' ') {
                args.extend([name.to_owned(), value.to_owned()]);
            } else {
                args.push(flag.clone());
            }
        }
        args
    }

    /// Names of the tasks with no `accept:` command, in task order.
    pub fn tasks_without_accept(&self) -> Vec<&str> {
        self.tasks
            .iter()
            .filter(|t| !t.has_accept)
            .map(|t| t.name.as_str())
            .collect()
    }
}

/// Analyze the task files against the files tracked in `repo`.
///
/// Fails if `git ls-files` fails, a task file cannot be read, two tasks share
/// a name, or `depends_on` names an unknown task or forms a cycle.
pub fn analyze_plan(repo: &Path, task_paths: &[String]) -> io::Result<PlanReport> {
    analyze_plan_inputs(repo, task_paths, |_, path| {
        fs::read_to_string(path)
            .map_err(|e| io::Error::new(e.kind(), format!("cannot read task {path}: {e}")))
    })
}

pub(crate) fn analyze_plan_inputs<T: AsRef<str>>(
    repo: &Path,
    task_paths: &[String],
    read_task: impl Fn(usize, &str) -> io::Result<T>,
) -> io::Result<PlanReport> {
    let tracked = tracked_files(repo)?;
    let cochange = CoChangeGraph::load_or_build(repo).ok();
    let mut tasks = Vec::with_capacity(task_paths.len());
    let mut metas = Vec::with_capacity(task_paths.len());
    let mut prompts = BTreeMap::new();
    let mut bodies = Vec::with_capacity(task_paths.len());
    let mut names = BTreeSet::new();
    for (index, path) in task_paths.iter().enumerate() {
        let text = read_task(index, path)?;
        let (meta, body) = parse_task_file(text.as_ref(), path);
        let task = analyze_task(repo, &tracked, cochange.as_ref(), index, path, &meta, &body);
        if !names.insert(task.name.clone()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("duplicate task name `{}`", task.name),
            ));
        }
        prompts.insert(task.name.clone(), body.clone());
        bodies.push(body);
        tasks.push(task);
        metas.push(meta);
    }
    let dag = TaskDag::from_metas(&metas, task_paths)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    let task_waves = dag.waves();
    let ancestors = collect_ancestors(&dag, &task_waves);
    let waves = task_waves
        .iter()
        .map(|wave| wave.iter().map(|&i| tasks[i].name.clone()).collect())
        .collect();
    let hub_files: BTreeSet<String> = cochange
        .as_ref()
        .map(|graph| graph.hub_files().into_iter().collect())
        .unwrap_or_default();
    let conflicts = find_cliques(&tasks, &ancestors, &hub_files);
    let interface_hazards = detect_interface_hazards_with_ancestors(&tasks, &prompts, &ancestors);
    let mentioned_files: Vec<String> = tasks
        .iter()
        .flat_map(|t| t.mentioned_files.iter().cloned())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let static_coupling = (mentioned_files.len() >= 2).then(|| {
        let combined_goal = bodies.join("\n\n");
        analyze_static_routing(
            repo,
            &combined_goal,
            &mentioned_files,
            tasks.len().max(2),
            !interface_hazards.is_empty(),
            None,
        )
    });
    let coupling_score_pct = static_coupling
        .as_ref()
        .map_or(0, |report| report.coupling_score_pct);
    let cfg = SwarmConfig::load_for_repo(repo).ok().flatten();
    let mem_dir = crate::assist::default_memory_dir(repo, cfg.as_ref());
    let mem_opt = mem_dir.is_dir().then_some(mem_dir.as_path());
    for task in &mut tasks {
        let decision = crate::effort::recommend_effort_for_task(
            &task.mentioned_files,
            coupling_score_pct,
            mem_opt,
            false,
        );
        task.recommended_effort = decision.tier;
        task.effort_reasons = decision.reasons;
    }
    recommend(
        repo,
        &tracked,
        tasks,
        waves,
        conflicts,
        interface_hazards,
        static_coupling,
    )
}

/// Extract the sorted list of tracked repository files mentioned as edit
/// targets in `text`, using the same path matching rules as [`analyze_plan`].
pub(crate) fn mentioned_tracked_files(repo: &Path, text: &str) -> io::Result<Vec<String>> {
    let output = crate::process::checked(
        crate::process::git_command(repo).args(["ls-files", "-z"]),
        "git ls-files",
    )?;
    let tracked: BTreeSet<String> = String::from_utf8_lossy(&output.stdout)
        .split('\0')
        .filter(|p| !p.is_empty())
        .map(str::to_owned)
        .collect();
    let mentions = task_mentions(&tracked, text);
    Ok(mentions
        .changed
        .into_iter()
        .filter(|path| tracked.contains(path))
        .collect())
}

/// Infer initial ownership from the same edit targets shown by `swarm plan`.
pub(crate) fn initial_edit_paths(
    repo: &Path,
    inputs: &[Option<String>],
) -> io::Result<Vec<BTreeSet<String>>> {
    let output = crate::process::checked(
        crate::process::git_command(repo).args(["ls-files", "-z"]),
        "git ls-files for adaptive task ownership",
    )?;
    let tracked = String::from_utf8_lossy(&output.stdout)
        .split('\0')
        .filter(|path| !path.is_empty())
        .map(str::to_owned)
        .collect();
    Ok(inputs
        .iter()
        .map(|input| {
            input.as_deref().map_or_else(BTreeSet::new, |text| {
                let (_, body) = crate::dag::parse_task_frontmatter(text);
                task_mentions(&tracked, &body).changed.into_iter().collect()
            })
        })
        .collect())
}

fn tracked_files(repo: &Path) -> io::Result<BTreeSet<String>> {
    let output = crate::process::git_command(repo)
        .args(["ls-files", "-z"])
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()?;
    if !output.status.success() {
        return Err(io::Error::other(format!(
            "git ls-files failed in {}: {}",
            repo.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .split('\0')
        .filter(|p| !p.is_empty())
        .map(str::to_owned)
        .collect())
}

fn analyze_task(
    repo: &Path,
    tracked: &BTreeSet<String>,
    cochange: Option<&CoChangeGraph>,
    index: usize,
    path: &str,
    meta: &TaskMeta,
    body: &str,
) -> TaskAnalysis {
    let mentions = task_mentions(tracked, body);
    let files = mentions.changed;
    let referenced = mentions.referenced;

    let mut expanded = BTreeSet::new();
    for file in files.iter().filter(|f| tracked.contains(*f)) {
        expanded.extend(local_imports(repo, tracked, file));
        if let Some(graph) = cochange {
            for neighbor in graph.neighbors(file, PLAN_COCHANGE_MIN_CONF, PLAN_COCHANGE_TOP_K) {
                if tracked.contains(&neighbor.path) {
                    expanded.insert(neighbor.path);
                }
            }
        }
    }
    expanded.retain(|f| {
        !files.contains(f)
            && !referenced.contains(f)
            && !mentions.excluded.iter().any(|path| {
                f == path
                    || f.strip_suffix(path)
                        .is_some_and(|prefix| prefix.ends_with('/'))
            })
    });

    TaskAnalysis {
        index,
        name: meta
            .name
            .clone()
            .unwrap_or_else(|| format!("agent-{}", index + 1)),
        path: path.to_owned(),
        depends_on: meta.depends_on.clone(),
        mentioned_files: files.into_iter().collect(),
        referenced_files: referenced.into_iter().collect(),
        ambiguous_paths: mentions.ambiguous.into_iter().collect(),
        expanded_files: expanded.into_iter().collect(),
        mentioned_symbols: mentions.symbols.into_iter().collect(),
        has_accept: meta.accept.is_some(),
        recommended_effort: crate::effort::EffortTier::Medium,
        effort_reasons: Vec::new(),
    }
}

/// What one task text does to the paths it names.
#[derive(Debug, Default, PartialEq, Eq)]
struct Mentions {
    /// Paths the task edits or creates: these predict overlap.
    changed: BTreeSet<String>,
    /// Paths the task only reads or follows, or is told not to edit.
    referenced: BTreeSet<String>,
    symbols: BTreeSet<String>,
    ambiguous: BTreeSet<String>,
    /// Paths named after `except`, `excluding` or `exclude`. They are dropped.
    excluded: BTreeSet<String>,
}

/// Classify each path in `body` by the clause it sits in. A path that is both
/// changed and referenced counts as changed.
fn task_mentions(tracked: &BTreeSet<String>, body: &str) -> Mentions {
    let (clauses, excluded) = split_clauses(body);
    let mut out = Mentions {
        excluded,
        ..Mentions::default()
    };
    let mut found: Vec<(String, Use)> = Vec::new();
    let mut previous: Option<(usize, Use)> = None;
    for clause in &clauses {
        // A clause with no verb of its own, such as the `README.md` in
        // "Read AGENTS.md and README.md", takes its sentence's previous use.
        let usage = match (clause_use(&clause.words), previous) {
            (Some(usage), _) => usage,
            (None, Some((sentence, usage))) if sentence == clause.sentence => usage,
            _ => Use::Change,
        };
        previous = Some((clause.sentence, usage));
        for token in &clause.bare {
            if let Some(path) = match_tracked(tracked, token, &mut out.ambiguous) {
                found.push((path, usage));
            } else if !out.ambiguous.contains(token) && looks_like_new_file(token) {
                found.push((token.clone(), usage));
            }
        }
        for span in &clause.spans {
            let candidate = clean_path(span);
            if !candidate.is_empty() && candidate.chars().all(is_path_char) {
                if out.excluded.contains(candidate) {
                    continue;
                }
                if let Some(path) = match_tracked(tracked, candidate, &mut out.ambiguous) {
                    found.push((path, usage));
                    continue;
                }
                if out.ambiguous.contains(candidate) {
                    continue;
                }
                // A path that does not exist yet: the task will probably create it.
                if looks_like_new_file(candidate) {
                    found.push((candidate.to_owned(), usage));
                    continue;
                }
            }
            if let Some(symbol) = as_symbol(span) {
                out.symbols.insert(symbol);
            }
        }
    }
    for (path, usage) in found {
        match usage {
            Use::Change => out.changed.insert(path),
            Use::Reference => out.referenced.insert(path),
        };
    }
    out.referenced.retain(|path| !out.changed.contains(path));
    out
}

/// What a clause does to the paths it names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Use {
    /// The task edits or creates the path.
    Change,
    /// The task reads it, or is told not to edit it.
    Reference,
}

/// Words that make a clause edit what it names. Matched lowercased.
const EDIT_WORDS: &[&str] = &[
    "edit",
    "edits",
    "editing",
    "change",
    "changes",
    "changing",
    "modify",
    "modifies",
    "modifying",
    "touch",
    "touches",
    "touching",
    "update",
    "updates",
    "updating",
    "add",
    "adds",
    "adding",
    "create",
    "creates",
    "creating",
    "write",
    "writes",
    "writing",
    "implement",
    "fix",
    "fixes",
    "fixing",
    "rewrite",
    "remove",
    "delete",
    "rename",
    "move",
    "refactor",
    "replace",
    "extend",
    "introduce",
    "patch",
    "document",
    "documents",
    "describe",
    "mention",
    "state",
    "append",
    "insert",
    "include",
    "list",
    "link",
];
/// Words that make a clause only read or follow what it names.
const READ_WORDS: &[&str] = &[
    "read", "reads", "reading", "follow", "follows", "see", "consult", "check", "review", "refer",
    "study", "look",
];
/// Words that turn an edit verb in the same clause into a prohibition.
const NEGATION_WORDS: &[&str] = &["not", "never", "don't", "dont", "without", "avoid"];
/// Words before "not" that make it a description of the present state
/// ("does not list", "is not mentioned") rather than an instruction.
const DESCRIBING_WORDS: &[&str] = &["does", "did", "is", "are", "was", "were", "has", "have"];
/// Words that end a clause, so `and` in "Update A and read B" splits it.
const JOINING_WORDS: &[&str] = &["and", "but", "then", "also"];
/// Words after which the next path is excluded, such as "except mod.rs".
const EXCLUDING_WORDS: &[&str] = &["except", "excluding", "exclude"];

/// The use a clause gives its paths, judged by its verbs. An edit verb that is
/// not negated decides it. Otherwise a negation or a read verb makes the paths
/// references. `None` when the clause has no such verb.
fn clause_use(words: &[String]) -> Option<Use> {
    let mut negated = false;
    let mut forbidden = false;
    let mut read = false;
    let mut previous = "";
    let mut before_previous = "";
    for word in words.iter().map(String::as_str) {
        // "does not mention X" describes the file as it is now; only an
        // instruction ("do not", "must not", "never") can forbid an edit.
        // "a.md and b.md do not list X" also describes: its "do" has a file
        // for a subject.
        let file_subject = before_previous.contains('.') || before_previous.contains('/');
        let describes = word == "not"
            && (DESCRIBING_WORDS.contains(&previous) || (previous == "do" && file_subject));
        before_previous = previous;
        previous = word;
        if describes {
            continue;
        }
        if NEGATION_WORDS.contains(&word) {
            negated = true;
        } else if EDIT_WORDS.contains(&word) {
            if !negated {
                return Some(Use::Change);
            }
            forbidden = true;
        } else if READ_WORDS.contains(&word) {
            read = true;
        }
    }
    // A negation alone says nothing about editing: "README.md does not say
    // which version is needed" describes the file a task is about to change.
    (forbidden || read).then_some(Use::Reference)
}

/// One instruction in task text: its sentence, its lowercased prose words and
/// inline paths in order, its bare path-like tokens and its inline code spans.
#[derive(Debug, Default)]
struct Clause {
    sentence: usize,
    words: Vec<String>,
    bare: Vec<String>,
    spans: Vec<String>,
}

/// Split task text into clauses, returning them with the excluded tokens. A
/// line break ends a sentence, as does `.`, `!` or `?` before whitespace. A
/// clause also ends at `,`, `;` or a joining word. Fenced code lines are
/// split like prose, but their backtick spans are not read.
fn split_clauses(body: &str) -> (Vec<Clause>, BTreeSet<String>) {
    let mut scan = Scan {
        done: Vec::new(),
        current: Clause::default(),
        sentence: 0,
        exclude_next: false,
        excluded: BTreeSet::new(),
    };
    let mut fenced = false;
    for line in body.lines() {
        scan.end_clause(true);
        if line.trim_start().starts_with("```") {
            fenced = !fenced;
            continue;
        }
        let parts: Vec<&str> = line.split('`').collect();
        for (i, part) in parts.iter().enumerate() {
            // Odd parts are code spans, provided a closing backtick follows.
            if i % 2 == 1 && i + 1 < parts.len() && !fenced {
                scan.span(part);
            } else {
                scan.plain(part);
            }
        }
    }
    scan.done.push(scan.current);
    (scan.done, scan.excluded)
}

struct Scan {
    done: Vec<Clause>,
    current: Clause,
    sentence: usize,
    exclude_next: bool,
    excluded: BTreeSet<String>,
}

impl Scan {
    fn end_clause(&mut self, sentence_end: bool) {
        if sentence_end {
            self.sentence += 1;
        }
        let next = Clause {
            sentence: self.sentence,
            ..Clause::default()
        };
        self.done.push(std::mem::replace(&mut self.current, next));
    }

    fn plain(&mut self, text: &str) {
        let chars: Vec<char> = text.chars().collect();
        let mut word = String::new();
        for (i, &c) in chars.iter().enumerate() {
            let sentence_end = matches!(c, '.' | '!' | '?')
                && chars.get(i + 1).is_none_or(|next| next.is_whitespace());
            let clause_end = matches!(c, ',' | ';');
            if sentence_end || clause_end || c.is_whitespace() {
                self.word(&word);
                word.clear();
                if sentence_end || clause_end {
                    self.end_clause(sentence_end);
                }
            } else {
                word.push(c);
            }
        }
        self.word(&word);
    }

    fn word(&mut self, raw: &str) {
        if raw.is_empty() {
            return;
        }
        let lower = raw.to_ascii_lowercase();
        let norm = lower.trim_matches(|c: char| !c.is_alphanumeric() && c != '\'');
        if JOINING_WORDS.contains(&norm) {
            self.end_clause(false);
            return;
        }
        let excluding = std::mem::take(&mut self.exclude_next);
        self.exclude_next = EXCLUDING_WORDS.contains(&norm);
        // Bare words only count when they look like file names.
        for token in raw.split(|c: char| !is_path_char(c)) {
            let token = clean_path(token);
            if token.contains('.') || token.contains('/') {
                if excluding {
                    self.excluded.insert(token.to_owned());
                } else {
                    self.current.bare.push(token.to_owned());
                }
            }
        }
        self.current.words.push(norm.to_owned());
    }

    fn span(&mut self, code: &str) {
        let path = clean_path(code);
        if std::mem::take(&mut self.exclude_next) {
            self.excluded.insert(path.to_owned());
        } else {
            // Keep file subjects before "do not" without treating inline
            // identifiers such as `edit` as prose verbs.
            if path.contains(['.', '/']) && path.chars().all(is_path_char) {
                self.current.words.push(path.to_ascii_lowercase());
            }
            self.current.spans.push(code.to_owned());
        }
    }
}

fn is_path_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '/')
}

fn clean_path(token: &str) -> &str {
    let token = token.trim().trim_end_matches(['.', '/']);
    token.strip_prefix("./").unwrap_or(token)
}

/// Prefer the exact repo path. A suffix identifies a file only if unique.
fn match_tracked(
    tracked: &BTreeSet<String>,
    token: &str,
    ambiguous: &mut BTreeSet<String>,
) -> Option<String> {
    if token.is_empty() {
        return None;
    }
    if tracked.contains(token) {
        return Some(token.to_owned());
    }
    let suffix = format!("/{token}");
    let mut matches = tracked.iter().filter(|p| p.ends_with(&suffix));
    let first = matches.next()?;
    if matches.next().is_some() {
        ambiguous.insert(token.to_owned());
        return None;
    }
    Some(first.clone())
}

fn looks_like_new_file(path: &str) -> bool {
    const EXTENSIONS: [&str; 16] = [
        "rs", "py", "ts", "tsx", "js", "jsx", "go", "md", "toml", "json", "yaml", "yml", "sh",
        "html", "css", "sql",
    ];
    if path.starts_with('/') || path.split('/').any(|part| part == "..") {
        return false;
    }
    let base = path.rsplit('/').next().unwrap_or(path);
    base.rsplit_once('.')
        .is_some_and(|(stem, ext)| !stem.is_empty() && EXTENSIONS.contains(&ext))
}

/// `foo`, `Foo::bar`, `a.b`, `run()`, `vec!` and `parse(x)` count as symbols.
fn as_symbol(span: &str) -> Option<String> {
    let head = span.trim().split(['(', '<']).next()?.trim_end_matches('!');
    let head = head.trim_end_matches("::");
    let starts_ok = head.chars().next()?.is_alphabetic() || head.starts_with('_');
    let chars_ok = head
        .chars()
        .all(|c| c.is_alphanumeric() || matches!(c, '_' | ':' | '.'));
    (starts_ok && chars_ok).then(|| head.to_owned())
}

fn parent_dir(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(dir, _)| dir)
}

/// Join a relative path onto `dir`; `None` if it climbs out of the repo.
fn join_path(dir: &str, rel: &str) -> Option<String> {
    let mut parts: Vec<&str> = dir.split('/').filter(|p| !p.is_empty()).collect();
    for part in rel.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            other => parts.push(other),
        }
    }
    Some(parts.join("/"))
}

fn first_tracked(tracked: &BTreeSet<String>, candidates: &[String]) -> Option<String> {
    candidates.iter().find(|c| tracked.contains(*c)).cloned()
}

fn local_imports(repo: &Path, tracked: &BTreeSet<String>, file: &str) -> Vec<String> {
    let ext = file.rsplit_once('.').map_or("", |(_, ext)| ext);
    if !matches!(ext, "rs" | "py" | "ts" | "tsx" | "js" | "go") {
        return Vec::new();
    }
    let full = repo.join(file);
    // Tracked symlinks may point outside the repository, so skip them.
    if !fs::symlink_metadata(&full).is_ok_and(|m| m.is_file()) {
        return Vec::new();
    }
    let Ok(bytes) = fs::read(full) else {
        return Vec::new();
    };
    let source = String::from_utf8_lossy(&bytes);
    let mut found = Vec::new();
    let mut in_go_block = false;
    for line in source.lines().map(str::trim) {
        match ext {
            "rs" => rust_imports(tracked, file, line, &mut found),
            "py" => python_imports(tracked, file, line, &mut found),
            "go" => {
                if line.starts_with("import (") {
                    in_go_block = true;
                } else if in_go_block && line.starts_with(')') {
                    in_go_block = false;
                } else if in_go_block || line.starts_with("import ") {
                    go_import(tracked, line, &mut found);
                }
            }
            _ => script_imports(tracked, file, line, &mut found),
        }
    }
    found.retain(|f| f != file);
    found
}

fn rust_imports(tracked: &BTreeSet<String>, file: &str, line: &str, found: &mut Vec<String>) {
    // Drop a leading `pub` or `pub(...)`.
    let line = match line.strip_prefix("pub") {
        Some(rest) if rest.starts_with('(') => {
            rest.split_once(')').map_or(line, |(_, r)| r.trim_start())
        }
        Some(rest) if rest.starts_with(' ') => rest.trim_start(),
        _ => line,
    };
    let module = |dir: &str, name: &str| {
        let base = join_path(dir, name)?;
        first_tracked(tracked, &[format!("{base}.rs"), format!("{base}/mod.rs")])
    };
    if let Some(name) = line
        .strip_prefix("mod ")
        .and_then(|r| r.strip_suffix(';'))
        .map(str::trim)
    {
        let stem = file
            .rsplit('/')
            .next()
            .unwrap_or(file)
            .trim_end_matches(".rs");
        let dir = parent_dir(file);
        let dir = if matches!(stem, "lib" | "main" | "mod") {
            dir.to_owned()
        } else {
            join_path(dir, stem).unwrap_or_default()
        };
        found.extend(module(&dir, name));
    } else if let Some(rest) = line.strip_prefix("use crate::") {
        // The crate root is the innermost `src` directory above the file.
        let parts: Vec<&str> = file.split('/').collect();
        let root = parts
            .iter()
            .rposition(|p| *p == "src")
            .map_or_else(|| parent_dir(file).to_owned(), |i| parts[..=i].join("/"));
        let names: Vec<&str> = match rest.strip_prefix('{') {
            Some(group) => group.split(',').collect(),
            None => vec![rest],
        };
        for name in names {
            let name: String = name
                .trim()
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .collect();
            if !name.is_empty() {
                found.extend(module(&root, &name));
            }
        }
    }
}

fn python_imports(tracked: &BTreeSet<String>, file: &str, line: &str, found: &mut Vec<String>) {
    let mut resolve = |module: &str| {
        let name = module.trim_start_matches('.');
        let dots = module.len() - name.len();
        let rel = name.replace('.', "/");
        let mut dirs = Vec::new();
        if dots > 0 {
            let up = "../".repeat(dots - 1);
            dirs.extend(join_path(parent_dir(file), &up));
        } else {
            dirs.push(parent_dir(file).to_owned());
            dirs.push(String::new());
            dirs.push("src".to_owned());
        }
        for dir in dirs {
            let Some(base) = join_path(&dir, &rel) else {
                continue;
            };
            let candidates = [format!("{base}.py"), join_init(&base)];
            if let Some(hit) = first_tracked(tracked, &candidates) {
                found.push(hit);
                break;
            }
        }
    };
    if let Some((module, names)) = line
        .strip_prefix("from ")
        .and_then(|r| r.split_once(" import "))
    {
        let module = module.trim();
        resolve(module);
        // `from pkg import sub` may name a submodule.
        for name in names.trim_matches(['(', ')']).split(',') {
            if let Some(name) = name.split_whitespace().next() {
                let sep = if module.ends_with('.') { "" } else { "." };
                resolve(&format!("{module}{sep}{name}"));
            }
        }
    } else if let Some(modules) = line.strip_prefix("import ") {
        for module in modules.split(',') {
            if let Some(module) = module.split_whitespace().next() {
                resolve(module);
            }
        }
    }
}

fn join_init(base: &str) -> String {
    if base.is_empty() {
        "__init__.py".to_owned()
    } else {
        format!("{base}/__init__.py")
    }
}

fn script_imports(tracked: &BTreeSet<String>, file: &str, line: &str, found: &mut Vec<String>) {
    for marker in ["from ", "import ", "import(", "require("] {
        for (at, _) in line.match_indices(marker) {
            let rest = line[at + marker.len()..].trim_start();
            let Some(quote) = rest.chars().next().filter(|c| matches!(c, '\'' | '"')) else {
                continue;
            };
            let Some(spec) = rest[1..].split(quote).next() else {
                continue;
            };
            if !spec.starts_with('.') {
                continue;
            }
            let Some(base) = join_path(parent_dir(file), spec) else {
                continue;
            };
            let mut candidates = vec![base.clone()];
            for ext in ["ts", "tsx", "js"] {
                candidates.push(format!("{base}.{ext}"));
            }
            for ext in ["ts", "tsx", "js"] {
                candidates.push(format!("{base}/index.{ext}"));
            }
            found.extend(first_tracked(tracked, &candidates));
        }
    }
}

/// A Go import is local when it ends in a directory of tracked `.go` files.
fn go_import(tracked: &BTreeSet<String>, line: &str, found: &mut Vec<String>) {
    let Some(spec) = line.split('"').nth(1) else {
        return;
    };
    for path in tracked {
        let dir = parent_dir(path);
        if !dir.is_empty()
            && path.ends_with(".go")
            && !path.ends_with("_test.go")
            && spec.ends_with(&format!("/{dir}"))
        {
            found.push(path.clone());
        }
    }
}

/// For each task, collect its transitive dependencies from the earlier waves.
fn collect_ancestors(dag: &TaskDag, waves: &[Vec<usize>]) -> Vec<BTreeSet<usize>> {
    let mut ancestors = vec![BTreeSet::new(); dag.len()];
    for &idx in waves.iter().flatten() {
        ancestors[idx] = dag
            .dependencies_of(idx)
            .iter()
            .flat_map(|&dep| std::iter::once(dep).chain(ancestors[dep].iter().copied()))
            .collect();
    }
    ancestors
}

/// Files two tasks are likely to fight over. A file both merely import does
/// not count: at least one of the two must mention it.
fn shared_files(a: &TaskAnalysis, b: &TaskAnalysis) -> BTreeSet<String> {
    let touches = |t: &TaskAnalysis, f: &String| {
        t.mentioned_files.contains(f) || t.expanded_files.contains(f)
    };
    let from_a = a.mentioned_files.iter().filter(|f| touches(b, f));
    let from_b = b.mentioned_files.iter().filter(|f| touches(a, f));
    from_a.chain(from_b).cloned().collect()
}

fn is_core_file(path: &str) -> bool {
    let base = path.rsplit('/').next().unwrap_or(path);
    matches!(
        base,
        "lib.rs"
            | "main.rs"
            | "mod.rs"
            | "Cargo.toml"
            | "package.json"
            | "index.ts"
            | "index.js"
            | "__init__.py"
            | "go.mod"
            | "Package.swift"
            | "Package.resolved"
            | "project.pbxproj"
            | "Podfile"
            | "build.gradle"
            | "build.gradle.kts"
            | "CMakeLists.txt"
    ) || base.ends_with(".pbxproj")
}

/// Returns the cliques, the number of tasks with any overlap, and the number
/// of tasks overlapping on a core file (static core file or data-driven hub).
fn find_cliques(
    tasks: &[TaskAnalysis],
    ancestors: &[BTreeSet<usize>],
    hub_files: &BTreeSet<String>,
) -> (Vec<ConflictClique>, usize, usize) {
    let mut edges = BTreeMap::new();
    for a in 0..tasks.len() {
        for b in a + 1..tasks.len() {
            if ancestors[a].contains(&b) || ancestors[b].contains(&a) {
                continue;
            }
            let shared = shared_files(&tasks[a], &tasks[b]);
            if !shared.is_empty() {
                edges.insert((a, b), shared);
            }
        }
    }
    let linked = |a: usize, b: usize| edges.contains_key(&(a.min(b), a.max(b)));

    // Grow each overlapping pair into a maximal clique. Greedy, so it stays
    // polynomial; every overlapping pair appears in at least one clique.
    let mut members = BTreeSet::new();
    for &(a, b) in edges.keys() {
        let mut clique = vec![a, b];
        for c in 0..tasks.len() {
            if !clique.contains(&c) && clique.iter().all(|&m| linked(m, c)) {
                clique.push(c);
            }
        }
        clique.sort_unstable();
        members.insert(clique);
    }
    let mut cliques: Vec<ConflictClique> = members
        .into_iter()
        .map(|clique| {
            let files: BTreeSet<&String> = edges
                .iter()
                .filter(|((a, b), _)| clique.contains(a) && clique.contains(b))
                .flat_map(|(_, files)| files)
                .collect();
            ConflictClique {
                direct_files: files
                    .iter()
                    .filter(|f| {
                        clique
                            .iter()
                            .filter(|&&i| tasks[i].mentioned_files.contains(f))
                            .nth(1)
                            .is_some()
                    })
                    .map(|f| (*f).clone())
                    .collect(),
                files: files.into_iter().cloned().collect(),
                tasks: clique.iter().map(|&i| tasks[i].name.clone()).collect(),
            }
        })
        .collect();
    cliques.sort_by_key(|c| std::cmp::Reverse(c.tasks.len()));

    let overlapping: BTreeSet<usize> = edges.keys().flat_map(|&(a, b)| [a, b]).collect();
    let core: BTreeSet<usize> = edges
        .iter()
        .filter(|&(&(a, b), files)| {
            files.iter().any(|f| {
                (is_core_file(f) || hub_files.contains(f))
                    && tasks[a].mentioned_files.contains(f)
                    && tasks[b].mentioned_files.contains(f)
            })
        })
        .flat_map(|(&(a, b), _)| [a, b])
        .collect();
    (cliques, overlapping.len(), core.len())
}

fn is_test_file(path: &str) -> bool {
    let base = path.rsplit('/').next().unwrap_or(path);
    let stem = base.split('.').next().unwrap_or(base);
    path.split('/')
        .any(|p| matches!(p, "tests" | "test" | "__tests__"))
        || stem.starts_with("test_")
        || stem.ends_with("_test")
        || base.contains(".test.")
        || base.contains(".spec.")
}

/// The one path to pass to `--protect`: a top-level `tests` directory if there
/// is one, else the directory or file of a test the tasks touch or the repo has.
fn protect_path(tracked: &BTreeSet<String>, tasks: &[TaskAnalysis]) -> Option<String> {
    if tracked.iter().any(|f| f.starts_with("tests/")) {
        return Some("tests".to_owned());
    }
    let touched = tasks
        .iter()
        .flat_map(|t| t.mentioned_files.iter().chain(&t.expanded_files))
        .filter(|f| tracked.contains(*f));
    let file = touched.chain(tracked).find(|f| is_test_file(f))?;
    let parts: Vec<&str> = file.split('/').collect();
    let dir_end = parts[..parts.len() - 1]
        .iter()
        .position(|p| matches!(*p, "tests" | "test" | "__tests__"));
    Some(dir_end.map_or_else(|| file.clone(), |i| parts[..=i].join("/")))
}

fn recommend(
    repo: &Path,
    tracked: &BTreeSet<String>,
    tasks: Vec<TaskAnalysis>,
    waves: Vec<Vec<String>>,
    (cliques, overlapping, core_overlapping): (Vec<ConflictClique>, usize, usize),
    interface_hazards: Vec<InterfaceHazard>,
    static_coupling: Option<CouplingReport>,
) -> io::Result<PlanReport> {
    let largest = cliques.iter().map(|c| c.tasks.len()).max().unwrap_or(0);
    // Strictly more than 40% of all tasks.
    let core_heavy = core_overlapping * 5 > tasks.len() * 2;
    let indirect_only = overlapping > 0 && cliques.iter().all(|c| c.direct_files.is_empty());
    let large_direct = cliques
        .iter()
        .any(|c| c.tasks.len() >= 4 && !c.direct_files.is_empty());
    let risk = if overlapping == 0 {
        ConflictRisk::Low
    } else if large_direct || core_heavy {
        ConflictRisk::High
    } else {
        ConflictRisk::Medium
    };

    let mut rationale = Vec::new();
    if indirect_only {
        rationale.push("Only related files overlap through imports or history. No concurrent tasks name the same file.".to_owned());
    }
    let mut flags = Vec::new();
    let (mut profile, mut lanes) = match risk {
        ConflictRisk::Low => {
            rationale.push("No concurrent tasks overlap.".to_owned());
            ("fast", tasks.len().clamp(1, 4))
        }
        ConflictRisk::Medium => {
            rationale.push(format!(
                "{overlapping} of {} tasks overlap (largest clique: {largest}).",
                tasks.len()
            ));
            ("safe", tasks.len().clamp(1, 2))
        }
        ConflictRisk::High => {
            if large_direct {
                rationale.push(format!("{largest} concurrent tasks overlap each other."));
            }
            if core_heavy {
                rationale.push(format!(
                    "{core_overlapping} of {} tasks (over 40%) overlap on core files.",
                    tasks.len()
                ));
            }
            ("strict", 1)
        }
    };
    let config = SwarmConfig::load_for_repo(repo)?;
    let options = RunOptions {
        exclusive_gate: config.as_ref().is_some_and(|c| c.calibration.exclusive),
        swarm_config: config,
        ..RunOptions::default()
    };
    let mode = if options.effective_train_mode() {
        let engine = if options.effective_fast_test().is_some() {
            "tiered trains"
        } else {
            "trains"
        };
        rationale.push(format!(
            "Repository settings enable {engine} with one gate lane."
        ));
        profile = "";
        lanes = 1;
        "--train"
    } else {
        if risk != ConflictRisk::Low {
            rationale.push(
                "Each worker merges the shared branch before its gate, so colliding landings go one after another."
                    .to_owned(),
            );
        }
        "--land"
    };
    if risk != ConflictRisk::Low {
        if let Some(path) = protect_path(tracked, &tasks) {
            rationale.push(format!("Protect `{path}` so merges cannot weaken tests."));
            flags.push(format!("--protect {path}"));
        }
    }
    if waves.len() > 1 {
        rationale.push(format!(
            "`depends_on` orders the tasks into {} waves.",
            waves.len()
        ));
    }

    Ok(PlanReport {
        repo: repo.to_path_buf(),
        tasks,
        waves,
        cliques,
        risk,
        recommended_profile: profile.to_owned(),
        recommended_mode: mode.to_owned(),
        recommended_gate_lanes: lanes,
        recommended_flags: flags,
        rationale,
        interface_hazards,
        static_coupling,
    })
}

/// Render one argument for a POSIX shell.
fn quote_arg(arg: String) -> String {
    if !arg.is_empty()
        && arg
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "./_-".contains(c))
    {
        arg
    } else {
        format!("'{}'", arg.replace('\'', "'\\''"))
    }
}

fn list_or_none(items: &[String]) -> String {
    if items.is_empty() {
        "(none)".to_owned()
    } else {
        items.join(", ")
    }
}

/// Human-readable summary of a plan.
pub fn format_plan_text(report: &PlanReport) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "Swarm plan for {}", report.repo.display());
    let _ = writeln!(out, "Tasks: {}", report.tasks.len());
    let _ = writeln!(out, "\nWaves:");
    for (i, wave) in report.waves.iter().enumerate() {
        let _ = writeln!(out, "  {}. {}", i + 1, wave.join(", "));
    }
    let _ = writeln!(out, "\nFile map:");
    for task in &report.tasks {
        let _ = writeln!(out, "  {} ({})", task.name, task.path);
        let _ = writeln!(out, "    files:   {}", list_or_none(&task.mentioned_files));
        if !task.referenced_files.is_empty() {
            let _ = writeln!(out, "    not edited: {}", task.referenced_files.join(", "));
        }
        if !task.ambiguous_paths.is_empty() {
            let _ = writeln!(
                out,
                "    ambiguous (use a longer path): {}",
                task.ambiguous_paths.join(", ")
            );
        }
        if !task.expanded_files.is_empty() {
            let _ = writeln!(out, "    related: {}", task.expanded_files.join(", "));
        }
        if !task.mentioned_symbols.is_empty() {
            let _ = writeln!(out, "    symbols: {}", task.mentioned_symbols.join(", "));
        }
        let _ = writeln!(out, "    effort:  {}", task.recommended_effort.as_str());
    }
    let _ = writeln!(out, "\nOverlap cliques:");
    if report.cliques.is_empty() {
        let _ = writeln!(out, "  (none)");
    }
    for clique in &report.cliques {
        let _ = writeln!(
            out,
            "  [{}] on {}",
            clique.tasks.join(", "),
            clique.files.join(", ")
        );
    }
    if !report.interface_hazards.is_empty() {
        let _ = writeln!(out, "\nInterface hazards:");
        for hazard in &report.interface_hazards {
            let _ = writeln!(
                out,
                "  [{}] {} -> {} on {}: {}",
                hazard.strategy,
                hazard.writer_task,
                hazard.reader_tasks.join(", "),
                hazard.symbols.join(", "),
                hazard.advice
            );
        }
    }
    if let Some(coupling) = &report.static_coupling {
        let _ = writeln!(out, "\nStatic coupling:");
        for line in coupling.render().lines() {
            let _ = writeln!(out, "  {line}");
        }
    }
    let _ = writeln!(out, "\nConflict risk: {}", report.risk.as_str());
    for reason in &report.rationale {
        let _ = writeln!(out, "  - {reason}");
    }
    let flags = report
        .recommended_run_args()
        .into_iter()
        .map(quote_arg)
        .collect::<Vec<_>>()
        .join(" ");
    if report.tasks.len() > 1 {
        let _ = writeln!(out, "\nCombined outcome\n  File overlap cannot predict shared behavior. If tasks affect one goal, use --final-check to test it on the combined commit. Include performance limits in the check's exit status.");
    }
    let _ = writeln!(out, "\nSuggested swarm run flags\n  {flags}");
    let without_accept = report.tasks_without_accept();
    if !without_accept.is_empty() {
        let _ = writeln!(out, "\nTasks without an acceptance check");
        for name in &without_accept {
            let _ = writeln!(out, "  {name}");
        }
        let _ = writeln!(out, "  These tasks land on the test gate alone. `accept:` in a task's frontmatter adds a check.");
    }
    out
}

fn json_string(raw: &str) -> String {
    format!("\"{}\"", json_escape(raw))
}

fn json_array(items: impl IntoIterator<Item = String>) -> String {
    format!("[{}]", items.into_iter().collect::<Vec<_>>().join(","))
}

fn json_strings(items: &[String]) -> String {
    json_array(items.iter().map(|s| json_string(s)))
}

/// The whole report as a single JSON object.
pub fn format_plan_json(report: &PlanReport) -> String {
    let tasks = json_array(report.tasks.iter().map(|t| {
        format!(
            "{{\"index\":{},\"name\":{},\"path\":{},\"depends_on\":{},\"mentioned_files\":{},\
             \"referenced_files\":{},\"ambiguous_paths\":{},\"expanded_files\":{},\
             \"mentioned_symbols\":{},\"recommended_effort\":{},\"effort_reasons\":{}}}",
            t.index,
            json_string(&t.name),
            json_string(&t.path),
            json_strings(&t.depends_on),
            json_strings(&t.mentioned_files),
            json_strings(&t.referenced_files),
            json_strings(&t.ambiguous_paths),
            json_strings(&t.expanded_files),
            json_strings(&t.mentioned_symbols),
            json_string(t.recommended_effort.as_str()),
            json_strings(&t.effort_reasons),
        )
    }));
    let cliques = json_array(report.cliques.iter().map(|c| {
        format!(
            "{{\"files\":{},\"direct_files\":{},\"tasks\":{}}}",
            json_strings(&c.files),
            json_strings(&c.direct_files),
            json_strings(&c.tasks)
        )
    }));
    let interface_hazards = json_array(report.interface_hazards.iter().map(|h| {
        format!(
            "{{\"writer_task\":{},\"reader_tasks\":{},\"symbols\":{},\"strategy\":{},\"advice\":{}}}",
            json_string(&h.writer_task),
            json_strings(&h.reader_tasks),
            json_strings(&h.symbols),
            json_string(h.strategy),
            json_string(&h.advice),
        )
    }));
    let static_coupling = report
        .static_coupling
        .as_ref()
        .map_or_else(|| "null".to_owned(), CouplingReport::to_json);
    format!(
        "{{\"repo\":{},\"tasks\":{tasks},\"waves\":{},\"cliques\":{cliques},\"risk\":{},\
         \"recommended_profile\":{},\"recommended_mode\":{},\"recommended_gate_lanes\":{},\
         \"recommended_flags\":{},\"recommended_run_args\":{},\"rationale\":{},\
         \"tasks_without_accept\":{},\"interface_hazards\":{interface_hazards},\
         \"static_coupling\":{static_coupling}}}",
        json_string(&report.repo.to_string_lossy()),
        json_array(report.waves.iter().map(|w| json_strings(w))),
        json_string(report.risk.as_str()),
        json_string(&report.recommended_profile),
        json_string(&report.recommended_mode),
        report.recommended_gate_lanes,
        json_strings(&report.recommended_flags),
        json_strings(&report.recommended_run_args()),
        json_strings(&report.rationale),
        json_array(report.tasks_without_accept().into_iter().map(json_string)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct TempRepo(PathBuf);

    impl TempRepo {
        fn new(files: &[(&str, &str)]) -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let root = std::env::temp_dir().join(format!(
                "swarm-plan-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(&root).unwrap();
            let repo = Self(root);
            for (path, body) in files {
                repo.write(path, body);
            }
            for args in [&["init", "-q"][..], &["add", "-A"][..]] {
                let status = crate::process::git_command(&repo.0)
                    .args(args)
                    .env_remove("GIT_DIR")
                    .env_remove("GIT_WORK_TREE")
                    .env_remove("GIT_INDEX_FILE")
                    .status()
                    .unwrap();
                assert!(status.success());
            }
            repo
        }

        fn write(&self, path: &str, body: &str) -> String {
            let full = self.0.join(path);
            fs::create_dir_all(full.parent().unwrap()).unwrap();
            fs::write(&full, body).unwrap();
            full.to_string_lossy().into_owned()
        }

        fn git(&self, args: &[&str], unix_ts: i64) -> String {
            let ts = format!("{unix_ts} +0000");
            let out = crate::process::git_command(&self.0)
                .args([
                    "-c",
                    "user.name=Test",
                    "-c",
                    "user.email=test@localhost",
                    "-c",
                    "commit.gpgsign=false",
                ])
                .env_remove("GIT_DIR")
                .env_remove("GIT_WORK_TREE")
                .env_remove("GIT_INDEX_FILE")
                .env_remove("GIT_COMMON_DIR")
                .env("GIT_AUTHOR_DATE", &ts)
                .env("GIT_COMMITTER_DATE", &ts)
                .args(args)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).trim().to_owned()
        }

        fn commit_files(&self, files: &[(&str, &str)], msg: &str, unix_ts: i64) {
            for (rel, body) in files {
                self.write(rel, body);
                self.git(&["add", rel], unix_ts);
            }
            self.git(&["commit", "--quiet", "-m", msg], unix_ts);
        }

        /// Write task files (untracked) and analyze them.
        fn plan(&self, tasks: &[(&str, &str)]) -> io::Result<PlanReport> {
            let paths: Vec<String> = tasks
                .iter()
                .map(|(name, body)| self.write(&format!("tasks/{name}.md"), body))
                .collect();
            analyze_plan(&self.0, &paths)
        }
    }

    impl Drop for TempRepo {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn disjoint_tasks_are_low_risk_and_fast() {
        let repo = TempRepo::new(&[("src/alpha.rs", ""), ("src/beta.rs", "")]);
        let report = repo
            .plan(&[
                ("a", "Edit src/alpha.rs, add `Alpha::new()`."),
                ("b", "Edit `beta.rs`."),
            ])
            .unwrap();
        assert_eq!(report.risk, ConflictRisk::Low);
        assert_eq!(report.recommended_profile, "fast");
        assert_eq!(report.recommended_mode, "--land");
        assert_eq!(report.recommended_gate_lanes, 2);
        assert!(report.cliques.is_empty());
        assert!(report.recommended_flags.is_empty());
        assert_eq!(report.waves, [["a", "b"]]);
        assert_eq!(report.tasks[0].mentioned_files, ["src/alpha.rs"]);
        assert_eq!(report.tasks[0].mentioned_symbols, ["Alpha::new"]);
        assert_eq!(report.tasks[1].mentioned_files, ["src/beta.rs"]);
    }

    #[test]
    fn ambiguous_paths_and_exclusions_do_not_claim_every_matching_file() {
        let repo = TempRepo::new(&[
            ("archive/a/results.tsv", ""),
            ("archive/b/results.tsv", ""),
            ("src/mod.rs", ""),
            ("src/one.rs", ""),
            ("src/two.rs", ""),
            ("a/types.rs", ""),
            ("b/types.rs", ""),
        ]);
        let report = repo.plan(&[
            ("a", "Keep results.tsv compatible. Edit one.rs (except mod.rs). Do NOT edit `src/two.rs`. Check `types.rs`."),
            ("b", "Edit archive/b/results.tsv, src/mod.rs and src/two.rs."),
        ]).unwrap();
        assert_eq!(report.tasks[0].mentioned_files, ["src/one.rs"]);
        assert_eq!(report.tasks[0].ambiguous_paths, ["results.tsv", "types.rs"]);
        assert_eq!(report.risk, ConflictRisk::Low);
        assert!(format_plan_text(&report).contains("use a longer path"));
        let report = repo
            .plan(&[
                ("a", "Edit b/results.tsv"),
                ("b", "Edit archive/b/results.tsv"),
            ])
            .unwrap();
        assert_eq!(report.cliques[0].direct_files, ["archive/b/results.tsv"]);
    }

    #[test]
    fn inferred_overlap_on_a_core_file_is_not_a_direct_collision() {
        let repo = TempRepo::new(&[
            ("src/alpha.ts", "import { a } from './index';"),
            ("src/index.ts", ""),
        ]);
        let plan = repo
            .plan(&[("a", "Edit src/alpha.ts"), ("b", "Edit src/index.ts")])
            .unwrap();
        assert_eq!(plan.risk, ConflictRisk::Medium);
        assert!(plan.cliques[0].direct_files.is_empty());
        assert!(format_plan_json(&plan).contains("Only related files"));
        let excluded = repo
            .plan(&[
                ("a", "Edit src/alpha.ts except index.ts"),
                ("b", "Edit src/index.ts"),
            ])
            .unwrap();
        assert_eq!(excluded.risk, ConflictRisk::Low);
    }

    #[test]
    fn small_overlap_is_medium_with_protect() {
        let repo = TempRepo::new(&[("src/alpha.rs", ""), ("tests/it.rs", "")]);
        let report = repo
            .plan(&[("a", "Fix src/alpha.rs."), ("b", "Refactor `alpha.rs`.")])
            .unwrap();
        assert_eq!(report.risk, ConflictRisk::Medium);
        assert_eq!(report.recommended_profile, "safe");
        assert_eq!(report.recommended_mode, "--land");
        assert_eq!(report.recommended_flags, ["--protect tests"]);
        assert_eq!(report.cliques.len(), 1);
        assert_eq!(report.cliques[0].tasks, ["a", "b"]);
        assert_eq!(report.cliques[0].files, ["src/alpha.rs"]);
        assert!(format_plan_text(&report).contains("--profile safe --land"));
    }

    #[test]
    fn large_clique_is_high_and_lands_under_strict_protection() {
        let repo = TempRepo::new(&[("src/alpha.rs", "")]);
        let body = "Change src/alpha.rs";
        let report = repo
            .plan(&[("a", body), ("b", body), ("c", body), ("d", body)])
            .unwrap();
        assert_eq!(report.risk, ConflictRisk::High);
        assert_eq!(report.recommended_profile, "strict");
        assert_eq!(report.recommended_mode, "--land");
        assert_eq!(report.recommended_gate_lanes, 1);
        assert_eq!(report.cliques.len(), 1);
        assert_eq!(report.cliques[0].tasks, ["a", "b", "c", "d"]);
    }

    #[test]
    fn train_settings_control_the_executable_recommendation() {
        let repo = TempRepo::new(&[("src/alpha.rs", "")]);
        let body = "Change src/alpha.rs";
        let tasks = [("a", body), ("b", body), ("c", body), ("d", body)];
        repo.write("swarm.toml", "[profile]\ngate_lanes = 4\n");
        for (config, engine) in [
            ("[profile]\nlanding_mode = 'train'\n", "trains"),
            ("[calibration]\nexclusive = true\n", "trains"),
            ("[gate]\nfast_cmd = 'true'\n", "tiered trains"),
        ] {
            repo.write(".swarm/local.toml", config);
            let report = repo.plan(&tasks).unwrap();
            assert_eq!(report.recommended_mode, "--train", "{config}");
            assert!(report.recommended_profile.is_empty());
            assert_eq!(report.recommended_gate_lanes, 1);
            assert_eq!(
                report.recommended_run_args(),
                ["--train", "--gate-lanes", "1"]
            );
            assert!(report
                .rationale
                .iter()
                .any(|r| r.contains(&format!("enable {engine}"))));
        }

        repo.write(".swarm/local.toml", "[gate]\nfast_cmd = '  '\n");
        let report = repo.plan(&tasks).unwrap();
        assert_eq!(report.recommended_mode, "--land");
        assert_eq!(report.recommended_profile, "strict");
    }

    #[test]
    fn overlap_on_core_files_is_high() {
        let repo = TempRepo::new(&[("src/lib.rs", "")]);
        let report = repo
            .plan(&[("a", "Edit src/lib.rs"), ("b", "Edit src/lib.rs")])
            .unwrap();
        assert_eq!(report.risk, ConflictRisk::High);
        assert_eq!(report.recommended_mode, "--land");
    }

    #[test]
    fn swift_xcode_and_build_manifests_are_core_files() {
        for core in [
            "Package.swift",
            "Packages/Core/Package.swift",
            "Package.resolved",
            "App.xcodeproj/project.pbxproj",
            "Custom.pbxproj",
            "Podfile",
            "ios/Podfile",
            "build.gradle",
            "app/build.gradle.kts",
            "CMakeLists.txt",
            "native/CMakeLists.txt",
        ] {
            assert!(is_core_file(core), "expected {core} to be a core file");
        }
        assert!(!is_core_file("Sources/Feature.swift"));

        let repo = TempRepo::new(&[("App.xcodeproj/project.pbxproj", ""), ("Package.swift", "")]);
        let pbx_report = repo
            .plan(&[
                ("a", "Add file to App.xcodeproj/project.pbxproj"),
                (
                    "b",
                    "Update build settings in App.xcodeproj/project.pbxproj",
                ),
            ])
            .unwrap();
        assert_eq!(pbx_report.risk, ConflictRisk::High);
        assert_eq!(pbx_report.recommended_mode, "--land");

        let spm_report = repo
            .plan(&[
                ("a", "Add target in Package.swift"),
                ("b", "Add dependency in Package.swift"),
            ])
            .unwrap();
        assert_eq!(spm_report.risk, ConflictRisk::High);
    }

    #[test]
    fn dependencies_make_waves_and_remove_conflicts() {
        let repo = TempRepo::new(&[("src/alpha.rs", "")]);
        let report = repo
            .plan(&[
                (
                    "c",
                    "---\nname: third\ndepends_on:\n  - second\n---\nsrc/alpha.rs",
                ),
                ("a", "---\nname: first\n---\nsrc/alpha.rs"),
                (
                    "b",
                    "---\nname: \"second\"\ndepends_on: [first]\n---\nsrc/alpha.rs",
                ),
            ])
            .unwrap();
        assert_eq!(report.waves, [["first"], ["second"], ["third"]]);
        // `third` and `first` are ordered transitively.
        assert!(report.cliques.is_empty());
        assert_eq!(report.risk, ConflictRisk::Low);
    }

    #[test]
    fn interface_hazards_respect_filename_stem_dependencies() {
        let repo = TempRepo::new(&[("src/lib.rs", "")]);
        let provider = (
            "api",
            "---\nname: storage\n---\nDefine new interface `StorageClient`.",
        );
        let parallel = repo
            .plan(&[provider, ("consumer", "Use `StorageClient`.")])
            .unwrap();
        assert_eq!(parallel.interface_hazards.len(), 1);
        assert_eq!(parallel.interface_hazards[0].strategy, "contract-first");

        let ordered = repo
            .plan(&[
                provider,
                (
                    "consumer",
                    "---\ndepends_on: [api]\n---\nUse `StorageClient`.",
                ),
            ])
            .unwrap();
        assert_eq!(ordered.waves, [["storage"], ["consumer"]]);
        assert!(ordered.interface_hazards.is_empty());
    }

    #[test]
    fn bad_dependencies_are_rejected() {
        let repo = TempRepo::new(&[("x.rs", "")]);
        let unknown = repo.plan(&[("a", "---\ndepends_on: nobody\n---\n")]);
        assert_eq!(unknown.unwrap_err().kind(), io::ErrorKind::InvalidData);
        let cycle = repo.plan(&[
            ("a", "---\ndepends_on: b\n---\n"),
            ("b", "---\ndepends_on: a\n---\n"),
        ]);
        assert_eq!(cycle.unwrap_err().kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn imports_expand_one_hop_and_create_overlap() {
        let repo = TempRepo::new(&[
            ("src/lib.rs", "pub mod alpha;\nmod beta;\n"),
            ("src/alpha.rs", "use crate::gamma::Thing;\n"),
            ("src/beta.rs", ""),
            ("src/gamma.rs", ""),
            ("py/app.py", "from helpers import x\nfrom . import util\n"),
            ("py/helpers.py", ""),
            ("py/util.py", ""),
            ("web/main.ts", "import { a } from './dep';\n"),
            ("web/dep.ts", ""),
            ("cmd/run.go", "import (\n\t\"example.com/m/pkg/db\"\n)\n"),
            ("pkg/db/db.go", ""),
        ]);
        let report = repo
            .plan(&[
                ("a", "src/alpha.rs"),
                ("b", "src/gamma.rs"),
                ("c", "src/lib.rs py/app.py web/main.ts cmd/run.go"),
            ])
            .unwrap();
        assert_eq!(report.tasks[0].expanded_files, ["src/gamma.rs"]);
        assert_eq!(
            report.tasks[2].expanded_files,
            [
                "pkg/db/db.go",
                "py/helpers.py",
                "py/util.py",
                "src/alpha.rs",
                "src/beta.rs",
                "web/dep.ts"
            ]
        );
        assert!(report.cliques.iter().any(|c| c.tasks == ["a", "b"]));
    }

    #[test]
    fn new_files_named_in_plain_text_can_collide() {
        let repo = TempRepo::new(&[("x.rs", "")]);
        let report = repo
            .plan(&[
                ("a", "Create src/math.py."),
                ("b", "Edit src/math.py and add tests."),
            ])
            .unwrap();
        assert_eq!(report.cliques[0].files, ["src/math.py"]);
    }

    #[test]
    fn new_files_named_in_backticks_can_collide() {
        let repo = TempRepo::new(&[("x.rs", "")]);
        let body = "Create `src/new.rs`.";
        let report = repo.plan(&[("a", body), ("b", body)]).unwrap();
        assert_eq!(report.cliques[0].files, ["src/new.rs"]);
    }

    fn paths(items: &[&str]) -> BTreeSet<String> {
        items.iter().map(|p| (*p).to_owned()).collect()
    }

    #[test]
    fn read_only_and_forbidden_mentions_are_references_not_changes() {
        let tracked = paths(&["AGENTS.md", "CHANGELOG.md", "README.md", "src/lib.rs"]);
        // (task text, paths it changes, paths it only references)
        let cases: [(&str, &[&str], &[&str]); 15] = [
            // A negation with no edit verb is not a prohibition.
            (
                "README.md does not tell users which Git version is needed.",
                &["README.md"],
                &[],
            ),
            // "does not <edit verb>" describes the file, it does not forbid.
            (
                "README.md does not mention the tool; add it there.",
                &["README.md"],
                &[],
            ),
            ("You must not update CHANGELOG.md.", &[], &["CHANGELOG.md"]),
            (
                "AGENTS.md and README.md do not list the tool; add it.",
                &["AGENTS.md", "README.md"],
                &[],
            ),
            (
                "AGENTS.md and `README.md` do not list the tool; add it.",
                &["AGENTS.md", "README.md"],
                &[],
            ),
            (
                "Edit AGENTS.md and do not edit `README.md`.",
                &["AGENTS.md"],
                &["README.md"],
            ),
            (
                "Document the minimum version near the top of README.md.",
                &["README.md"],
                &[],
            ),
            (
                "Never touch CHANGELOG.md without asking.",
                &[],
                &["CHANGELOG.md"],
            ),
            ("Read AGENTS.md first and follow it.", &[], &["AGENTS.md"]),
            ("Do not edit CHANGELOG.md.", &[], &["CHANGELOG.md"]),
            (
                "Update AGENTS.md and read README.md",
                &["AGENTS.md"],
                &["README.md"],
            ),
            (
                "Read AGENTS.md first. Edit AGENTS.md too.",
                &["AGENTS.md"],
                &[],
            ),
            (
                "Do not edit `CHANGELOG.md`, but update src/lib.rs.",
                &["src/lib.rs"],
                &["CHANGELOG.md"],
            ),
            ("Avoid editing src/lib.rs.", &[], &["src/lib.rs"]),
            ("Edit src/lib.rs.", &["src/lib.rs"], &[]),
        ];
        for (body, changed, referenced) in cases {
            let mentions = task_mentions(&tracked, body);
            assert_eq!(mentions.changed, paths(changed), "changed in {body:?}");
            assert_eq!(
                mentions.referenced,
                paths(referenced),
                "referenced in {body:?}"
            );
        }
    }

    #[test]
    fn shared_read_only_file_is_not_an_overlap() {
        let repo = TempRepo::new(&[
            ("AGENTS.md", "rules\n"),
            ("src/alpha.rs", ""),
            ("src/beta.rs", ""),
        ]);
        let report = repo
            .plan(&[
                (
                    "a",
                    "Read AGENTS.md first and follow it. Edit src/alpha.rs.",
                ),
                ("b", "Read AGENTS.md first and follow it. Edit src/beta.rs."),
            ])
            .unwrap();
        assert!(report.cliques.is_empty());
        assert_eq!(report.risk, ConflictRisk::Low);
        assert_eq!(report.tasks[0].referenced_files, ["AGENTS.md"]);
        assert!(report.tasks[0].mentioned_files == ["src/alpha.rs"]);
        assert!(format_plan_text(&report).contains("not edited: AGENTS.md"));
    }

    /// Consume one JSON value, returning the rest of the input.
    fn skip_json(s: &str) -> Option<&str> {
        let s = s.trim_start();
        let first = s.chars().next()?;
        match first {
            '"' => {
                let mut chars = s[1..].char_indices();
                while let Some((i, c)) = chars.next() {
                    match c {
                        '"' => return Some(&s[i + 2..]),
                        '\\' => {
                            chars.next()?;
                        }
                        c if (c as u32) < 0x20 => return None,
                        _ => {}
                    }
                }
                None
            }
            '{' | '[' => {
                let close = if first == '{' { '}' } else { ']' };
                let mut rest = s[1..].trim_start();
                if let Some(after) = rest.strip_prefix(close) {
                    return Some(after);
                }
                loop {
                    if first == '{' {
                        rest = skip_json(rest)?.trim_start().strip_prefix(':')?;
                    }
                    rest = skip_json(rest)?.trim_start();
                    if let Some(after) = rest.strip_prefix(close) {
                        return Some(after);
                    }
                    rest = rest.strip_prefix(',')?;
                }
            }
            't' => s.strip_prefix("true"),
            'f' => s.strip_prefix("false"),
            'n' => s.strip_prefix("null"),
            c if c.is_ascii_digit() => Some(s.trim_start_matches(|c: char| c.is_ascii_digit())),
            _ => None,
        }
    }

    #[test]
    fn json_output_is_valid_and_escaped() {
        let repo = TempRepo::new(&[("src/alpha.rs", "")]);
        let body = "---\nname: say\\\"hi\n---\nsrc/alpha.rs";
        let report = repo.plan(&[("a", body), ("b", "src/alpha.rs")]).unwrap();
        let json = format_plan_json(&report);
        assert_eq!(skip_json(&json), Some(""), "{json}");
        assert!(json.contains("\"risk\":\"medium\""));
        assert!(json.contains(&json_escape(&report.tasks[0].name)));

        let empty = analyze_plan(&repo.0, &[]).unwrap();
        assert_eq!(skip_json(&format_plan_json(&empty)), Some(""));
    }

    #[test]
    fn swift_repo_cochange_expands_cones_and_detects_cliques_without_import_parser() {
        let repo = TempRepo::new(&[]);
        let base_ts = 1_750_000_000i64;

        // 4 coupled commits touching SalaryCap.swift + ContractEngine.swift + project.pbxproj.
        for i in 0..4 {
            repo.commit_files(
                &[
                    (
                        "Sources/SalaryCap.swift",
                        &format!("import Foundation\nlet cap = {i}\n"),
                    ),
                    (
                        "Sources/ContractEngine.swift",
                        &format!("import Foundation\nlet contract = {i}\n"),
                    ),
                    (
                        "App.xcodeproj/project.pbxproj",
                        &format!("// pbxproj rev {i}\n"),
                    ),
                ],
                &format!("salary cap + contract {i}"),
                base_ts + i * 3600,
            );
        }

        // 4 unrelated commits touching Unrelated.swift + project.pbxproj:
        // project.pbxproj must NOT transitively couple Unrelated.swift to SalaryCap.swift.
        for i in 0..4 {
            repo.commit_files(
                &[
                    (
                        "Sources/Unrelated.swift",
                        &format!("import Foundation\nlet u = {i}\n"),
                    ),
                    (
                        "App.xcodeproj/project.pbxproj",
                        &format!("// pbxproj unrelated {i}\n"),
                    ),
                ],
                &format!("unrelated {i}"),
                base_ts + 100_000 + i * 3600,
            );
        }

        // Confirm static local_imports returns empty for Swift files.
        let tracked = tracked_files(&repo.0).unwrap();
        assert!(local_imports(&repo.0, &tracked, "Sources/SalaryCap.swift").is_empty());

        let report = repo
            .plan(&[
                ("cap", "Update Sources/SalaryCap.swift cap calculation."),
                ("contract", "Update Sources/ContractEngine.swift valuation."),
                ("ui", "Polish Sources/Unrelated.swift spacing."),
            ])
            .unwrap();

        // Co-change expanded SalaryCap <-> ContractEngine despite zero Swift import parser.
        assert_eq!(
            report.tasks[0].expanded_files,
            ["Sources/ContractEngine.swift"]
        );
        assert_eq!(report.tasks[1].expanded_files, ["Sources/SalaryCap.swift"]);
        assert!(report.tasks[2].expanded_files.is_empty());

        // cap & contract form a conflict clique; ui remains disjoint.
        assert_eq!(report.cliques.len(), 1);
        assert_eq!(report.cliques[0].tasks, ["cap", "contract"]);
        assert_eq!(
            report.cliques[0].files,
            ["Sources/ContractEngine.swift", "Sources/SalaryCap.swift"]
        );
        assert_eq!(report.risk, ConflictRisk::Medium);
        assert_eq!(report.recommended_mode, "--land");

        // Co-change cache lives under .git/swarm/ and never dirties git status.
        let status = repo.git(&["status", "--porcelain", "--untracked-files=no"], base_ts);
        assert!(status.is_empty(), "unexpected dirty status: {status}");
    }

    #[test]
    fn swift_cochange_respects_confidence_threshold_and_tracked_filter() {
        let repo = TempRepo::new(&[]);
        let base_ts = 1_750_000_000i64;

        // 3 commits touching Anchor.swift + WeakNeighbor.swift + Deleted.swift.
        for i in 0..3 {
            repo.commit_files(
                &[
                    ("Sources/Anchor.swift", &format!("let a = {i}\n")),
                    ("Sources/WeakNeighbor.swift", &format!("let w = {i}\n")),
                    ("Sources/Deleted.swift", &format!("let d = {i}\n")),
                ],
                &format!("joint {i}"),
                base_ts + i * 3600,
            );
        }
        // 8 solo commits on Anchor.swift drop P(WeakNeighbor | Anchor) below 0.30
        // (~3/sqrt(2) / (11 + 1) ~= 0.18 < 0.30) while P(Anchor | WeakNeighbor) >= 0.30.
        for i in 0..8 {
            repo.commit_files(
                &[("Sources/Anchor.swift", &format!("let a_solo = {i}\n"))],
                &format!("anchor solo {i}"),
                base_ts + 50_000 + i * 3600,
            );
        }
        // Unrelated commits to keep lift >= 1.5 (3-file commits damp pairs by 1/sqrt(2)).
        for i in 0..16 {
            repo.commit_files(
                &[("Sources/Other.swift", &format!("let o = {i}\n"))],
                &format!("other {i}"),
                base_ts + 100_000 + i * 3600,
            );
        }
        // Delete Sources/Deleted.swift so it is no longer tracked.
        repo.git(
            &["rm", "--quiet", "Sources/Deleted.swift"],
            base_ts + 200_000,
        );
        repo.git(
            &["commit", "--quiet", "-m", "remove deleted"],
            base_ts + 200_000,
        );

        // Sanity-check that the Anchor -> WeakNeighbor edge exists in the graph
        // with confidence below PLAN_COCHANGE_MIN_CONF (0.30).
        let graph = CoChangeGraph::load_or_build(&repo.0).unwrap();
        let raw_anchor_neighbors = graph.neighbors("Sources/Anchor.swift", 0.0, 8);
        assert!(
            raw_anchor_neighbors
                .iter()
                .any(|n| n.path == "Sources/WeakNeighbor.swift"
                    && n.confidence < PLAN_COCHANGE_MIN_CONF),
            "expected Anchor -> WeakNeighbor edge below 0.30: {raw_anchor_neighbors:?}"
        );

        let report = repo
            .plan(&[
                ("anchor", "Edit Sources/Anchor.swift"),
                ("weak", "Edit Sources/WeakNeighbor.swift"),
            ])
            .unwrap();

        // Low-confidence neighbor and deleted file must not expand from Anchor.swift.
        assert!(
            !report.tasks[0]
                .expanded_files
                .contains(&"Sources/WeakNeighbor.swift".to_owned()),
            "expected weak neighbor below 0.30 to be excluded: {:?}",
            report.tasks[0].expanded_files
        );
        assert!(
            !report.tasks[0]
                .expanded_files
                .contains(&"Sources/Deleted.swift".to_owned()),
            "expected deleted file to be excluded: {:?}",
            report.tasks[0].expanded_files
        );
        // Reverse direction WeakNeighbor -> Anchor has high confidence (>= 0.30).
        assert!(
            report.tasks[1]
                .expanded_files
                .contains(&"Sources/Anchor.swift".to_owned()),
            "expected WeakNeighbor to expand to Anchor: {:?}",
            report.tasks[1].expanded_files
        );
        assert!(
            !report.tasks[1]
                .expanded_files
                .contains(&"Sources/Deleted.swift".to_owned()),
            "expected deleted file to be excluded from WeakNeighbor: {:?}",
            report.tasks[1].expanded_files
        );
    }

    #[test]
    fn data_driven_cochange_hub_elevates_overlap_to_high_risk() {
        let repo = TempRepo::new(&[]);
        let base_ts = 1_750_000_000i64;
        let mut ts = base_ts;

        // Verify Sources/AppState.swift is NOT a static core file.
        assert!(!is_core_file("Sources/AppState.swift"));

        // Make Sources/AppState.swift a data-driven hub:
        // 11 satellites * 3 commits = 33 commits (> 5% of total, > 10 coupled neighbors).
        for sat in 0..11 {
            let sat_path = format!("Sources/Feature{sat:02}.swift");
            for rev in 0..3 {
                ts += 3600;
                repo.commit_files(
                    &[
                        ("Sources/AppState.swift", &format!("// state {sat}-{rev}\n")),
                        (&sat_path, &format!("// feat {sat}-{rev}\n")),
                    ],
                    &format!("hub {sat}-{rev}"),
                    ts,
                );
            }
        }
        // Add 25 unrelated commits so total_commits = 58 and lift(AppState, FeatureXX) >= 1.5.
        for i in 0..25 {
            ts += 3600;
            repo.commit_files(
                &[("Sources/Background.swift", &format!("let bg = {i}\n"))],
                &format!("background {i}"),
                ts,
            );
        }

        let graph = CoChangeGraph::load_or_build(&repo.0).unwrap();
        assert!(
            graph
                .hub_files()
                .contains(&"Sources/AppState.swift".to_owned()),
            "expected Sources/AppState.swift in hub_files(), got {:?}",
            graph.hub_files()
        );

        // Two concurrent tasks overlapping on the data-driven hub must be elevated to High risk
        // (same as a static core file), rather than Medium.
        let report = repo
            .plan(&[
                ("a", "Update Sources/AppState.swift for roster."),
                ("b", "Update Sources/AppState.swift for trades."),
            ])
            .unwrap();
        assert_eq!(report.risk, ConflictRisk::High);
        assert_eq!(report.recommended_profile, "strict");
        assert_eq!(report.recommended_mode, "--land");
        assert!(
            report
                .rationale
                .iter()
                .any(|r| r.contains("overlap on core files")),
            "expected core-file overlap rationale: {:?}",
            report.rationale
        );
    }

    #[test]
    fn analyze_plan_is_non_fatal_on_tiny_single_commit_repo() {
        let repo = TempRepo::new(&[]);
        repo.commit_files(
            &[
                ("Sources/One.swift", "let x = 1\n"),
                ("Sources/Two.swift", "let y = 2\n"),
            ],
            "initial commit",
            1_750_000_000,
        );
        let report = repo
            .plan(&[
                ("a", "Edit Sources/One.swift"),
                ("b", "Edit Sources/Two.swift"),
            ])
            .unwrap();
        assert_eq!(report.risk, ConflictRisk::Low);
        assert!(report.tasks[0].expanded_files.is_empty());
        assert!(report.tasks[1].expanded_files.is_empty());
    }

    #[test]
    fn without_accept_lists_tasks_missing_a_check_in_task_order() {
        let repo = TempRepo::new(&[
            ("src/alpha.rs", ""),
            ("src/beta.rs", ""),
            ("src/gamma.rs", ""),
        ]);
        let report = repo
            .plan(&[
                (
                    "a",
                    "---\nname: gated\naccept: test -f src/alpha.rs\n---\nEdit src/alpha.rs.",
                ),
                ("b", "---\nname: bare\n---\nEdit src/beta.rs."),
                ("c", "---\nname: empty\naccept:\n---\nEdit src/gamma.rs."),
            ])
            .unwrap();
        assert_eq!(report.tasks_without_accept(), ["bare", "empty"]);
        let text = format_plan_text(&report);
        assert!(
            text.contains("\nTasks without an acceptance check\n  bare\n  empty\n"),
            "{text}"
        );
        assert!(
            text.contains("`accept:` in a task's frontmatter adds a check."),
            "{text}"
        );
        let json = format_plan_json(&report);
        assert!(
            json.contains("\"tasks_without_accept\":[\"bare\",\"empty\"]"),
            "{json}"
        );
    }

    #[test]
    fn without_accept_is_silent_when_every_task_has_a_check() {
        let repo = TempRepo::new(&[("src/alpha.rs", ""), ("src/beta.rs", "")]);
        let report = repo
            .plan(&[
                (
                    "a",
                    "---\nname: alpha\naccept: test -f src/alpha.rs\n---\nEdit src/alpha.rs.",
                ),
                (
                    "b",
                    "---\nname: beta\naccept: test -f src/beta.rs\n---\nEdit src/beta.rs.",
                ),
            ])
            .unwrap();
        assert!(report.tasks_without_accept().is_empty());
        assert!(!format_plan_text(&report).contains("Tasks without an acceptance check"));
        assert!(format_plan_json(&report).contains("\"tasks_without_accept\":[]"));
    }

    #[test]
    fn without_accept_json_escapes_task_names() {
        let repo = TempRepo::new(&[("src/alpha.rs", "")]);
        let report = repo
            .plan(&[("a", "---\nname: say \"hi\"\n---\nEdit src/alpha.rs.")])
            .unwrap();
        assert_eq!(report.tasks[0].name, "say \"hi\"");
        let json = format_plan_json(&report);
        assert!(
            json.contains(r#""tasks_without_accept":["say \"hi\""]"#),
            "{json}"
        );
        assert!(format_plan_text(&report).contains("\n  say \"hi\"\n"));
    }

    #[test]
    fn plan_report_surfaces_interface_hazards_and_static_coupling_in_text_and_json() {
        let repo = TempRepo::new(&[
            ("src/types.rs", "pub struct Invoice { pub total: u64 }\n"),
            (
                "src/service.rs",
                "use crate::types::Invoice;\npub fn bill(i: &Invoice) -> u64 { i.total }\n",
            ),
        ]);
        let report = repo
            .plan(&[
                (
                    "rename",
                    "---\nname: rename\n---\nRename `Invoice` in `src/types.rs` to add currency.",
                ),
                (
                    "caller",
                    "---\nname: caller\n---\nUpdate `bill` in `src/service.rs` to read `Invoice`.",
                ),
            ])
            .unwrap();
        assert!(!report.interface_hazards.is_empty());
        assert_eq!(report.interface_hazards[0].strategy, "expand-contract");
        let coupling = report
            .static_coupling
            .as_ref()
            .expect("expected static coupling report for 2 files");
        assert!(!coupling.edges.is_empty());

        let text = format_plan_text(&report);
        assert!(text.contains("Interface hazards:"), "{text}");
        assert!(text.contains("[expand-contract]"), "{text}");
        assert!(text.contains("Static coupling:"), "{text}");

        let json = format_plan_json(&report);
        assert_eq!(skip_json(&json), Some(""), "{json}");
        let parsed = crate::json::parse_json(&json).expect("valid JSON");
        assert!(
            !parsed
                .get("interface_hazards")
                .and_then(crate::json::JsonVal::as_arr)
                .unwrap()
                .is_empty(),
            "{json}"
        );
        assert!(
            parsed
                .get("static_coupling")
                .and_then(|v| v.get("decision"))
                .is_some(),
            "{json}"
        );
    }

    #[test]
    fn plan_report_static_coupling_marks_independent_files_parallel() {
        let repo = TempRepo::new(&[
            ("src/alpha.rs", "pub fn alpha() -> u32 { 1 }\n"),
            ("src/beta.rs", "pub fn beta() -> u32 { 2 }\n"),
        ]);
        let report = repo
            .plan(&[
                ("a", "---\nname: alpha\n---\nEdit `src/alpha.rs`."),
                ("b", "---\nname: beta\n---\nEdit `src/beta.rs`."),
            ])
            .unwrap();
        assert!(report.interface_hazards.is_empty());
        let coupling = report
            .static_coupling
            .as_ref()
            .expect("expected static coupling report");
        assert!(
            matches!(
                coupling.decision,
                crate::adaptive::StaticRouting::StaticParallel { .. }
            ),
            "expected StaticParallel, got {:?}",
            coupling.decision
        );
        let json = format_plan_json(&report);
        assert_eq!(skip_json(&json), Some(""), "{json}");
        assert!(json.contains("\"interface_hazards\":[]"), "{json}");
        assert!(json.contains("\"kind\":\"static_parallel\""), "{json}");
        assert!(json.contains("\"recommended_effort\":\"medium\""), "{json}");
        let text = format_plan_text(&report);
        assert!(text.contains("effort:  medium"), "{text}");
    }

    #[test]
    fn plan_report_assigns_low_effort_to_docs_only_tasks() {
        let repo = TempRepo::new(&[("README.md", "# Demo\n"), ("src/lib.rs", "pub fn x() {}\n")]);
        let report = repo
            .plan(&[("docs", "---\nname: docs\n---\nUpdate `README.md`.")])
            .unwrap();
        assert_eq!(
            report.tasks[0].recommended_effort,
            crate::effort::EffortTier::Low
        );
        let text = format_plan_text(&report);
        assert!(text.contains("effort:  low"), "{text}");
        let json = format_plan_json(&report);
        assert!(json.contains("\"recommended_effort\":\"low\""), "{json}");
    }
}
