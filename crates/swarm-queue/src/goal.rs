//! Goal-to-swarm slicer: ask a planner LLM to cut one goal into task files,
//! then check the result with the task DAG and the static planner.
//!
//! The planner's output is untrusted. Only `name`, `depends_on`, `model` and
//! the prompt body are kept, so it cannot choose a `runner`, budget or
//! `accept` command. Goal checks come from the trusted local policy.

pub mod modules;
pub mod policy;
pub(crate) mod routing;
pub(crate) mod suggestions;
pub use suggestions::{draft_policy, retrieve_module_candidates, suggest_paths};

use crate::dag::{self, TaskDag};
use crate::json::json_escape;
use crate::json::{parse_json, JsonVal};
use crate::plan::{self, PlanReport};
use crate::process::{self, RunContext};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const MAX_LISTED_FILES: usize = 200;
const MAX_LISTED_ENTRIES: usize = 40;
const MANIFESTS: [&str; 3] = ["Cargo.toml", "package.json", "pyproject.toml"];

pub use swarm_core::tasks::SlicedTask;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoalPlan {
    pub goal: String,
    pub repo: PathBuf,
    pub out_dir: PathBuf,
    pub tasks: Vec<SlicedTask>,
    pub task_files: Vec<String>,
    pub plan_report: PlanReport,
}

/// Extra v0.3 routing and decomposition options for [`slice_goal_with_options`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GoalSliceOptions<'a> {
    /// Optional model override applied to every generated task.
    pub model: Option<&'a str>,
    /// Use zero-token static structural routing when the goal names multiple
    /// tracked files, skipping the LLM planner call.
    pub auto_route: bool,
    /// Prepend a Wave-0 `contract` stub task before parallel Wave-1 tasks.
    pub contract_first: bool,
}

fn invalid_input(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

fn invalid_data(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

/// The prompt that asks a planner to slice `goal` into at most `max_tasks`.
///
/// Fails if `goal` is blank, `max_tasks` is below 2, or `git ls-files` fails.
pub fn build_slicer_prompt(repo: &Path, goal: &str, max_tasks: usize) -> io::Result<String> {
    let goal = goal.trim();
    if goal.is_empty() {
        return Err(invalid_input("the goal is empty"));
    }
    if max_tasks < 2 {
        return Err(invalid_input("max_tasks must be at least 2"));
    }
    let summary = repo_summary_for_goal(repo, Some(goal))?;
    Ok(format!(
        "You are the planner for a swarm of coding agents. Each agent works in its own copy \
of the repository, in parallel, and their changes are merged afterwards.

Slice the goal below into between 2 and {max_tasks} tasks.

Rules:
- Each task is crisp and self-contained: an agent sees only its own task text.
- Tasks overlap as little as possible. Avoid having two tasks edit the same file.
- Add a `depends_on` edge only where a task truly cannot start before another has landed. \
Independent tasks must not depend on each other. No cycles.
- Name concrete target files. Describe acceptance criteria in prose, with concrete \
input-output examples and existing behavior that must remain unchanged.
- Keep test instructions in prose. Never supply commands or executable metadata \
such as `accept` or `runner`.
- `model` is optional; omit it unless a task clearly needs a particular model.

Output only task blocks in exactly this format, with no other text:

=== TASK: <slug> ===
---
name: <slug>
depends_on: [<slug of another task>]
model: <model>
---
<what to do>

Target files:
- <path>

Acceptance criteria:
- <concrete input and expected output>
- <behavior that must remain unchanged>

Test instructions:
- <how to verify these results in prose>

A <slug> is unique and uses only a-z, 0-9, `-` and `_`. Use `depends_on: []` when a task \
has no dependencies.

# Goal

{goal}

# Repository

{summary}"
    ))
}

fn repo_summary_for_goal(repo: &Path, goal: Option<&str>) -> io::Result<String> {
    let output = process::checked(
        process::git_command(repo).args(["ls-files", "-z"]),
        "git ls-files",
    )?;
    let listing = String::from_utf8_lossy(&output.stdout);
    // One file per line, whatever characters its name contains.
    let files: Vec<String> = listing
        .split('\0')
        .filter(|p| !p.is_empty())
        .map(|p| p.replace(char::is_control, "?"))
        .collect();

    let mut top_level: BTreeMap<&str, usize> = BTreeMap::new();
    let mut manifests = Vec::new();
    for file in &files {
        if let Some((dir, _)) = file.split_once('/') {
            *top_level.entry(dir).or_default() += 1;
        }
        let base = file.rsplit('/').next().unwrap_or(file);
        if MANIFESTS.contains(&base) {
            manifests.push(file.clone());
        }
    }
    // Shallow manifests describe the most, so they survive clipping.
    manifests.sort_by_key(|path| path.matches('/').count());
    let directories: Vec<String> = top_level
        .iter()
        .map(|(dir, count)| format!("{dir}/ ({count} files)"))
        .collect();

    let mut out = format!("Tracked files: {}\n", files.len());
    out.push_str("\nTop-level directories:\n");
    push_clipped(&mut out, &directories, MAX_LISTED_ENTRIES);
    out.push_str("\nPackage manifests (crates and packages):\n");
    push_clipped(&mut out, &manifests, MAX_LISTED_ENTRIES);
    if let Ok(mods) = modules::discover_repo_modules(repo) {
        if mods.len() >= 2 {
            let mod_lines: Vec<String> = mods
                .iter()
                .map(|m| {
                    if m.deps.is_empty() {
                        format!(
                            "{} ({}) at {} ({} files)",
                            m.id,
                            m.kind,
                            m.root_dir,
                            m.files.len()
                        )
                    } else {
                        format!(
                            "{} ({}) at {} ({} files, deps: {})",
                            m.id,
                            m.kind,
                            m.root_dir,
                            m.files.len(),
                            m.deps.join(", ")
                        )
                    }
                })
                .collect();
            out.push_str("\nDiscovered modules:\n");
            push_clipped(&mut out, &mod_lines, MAX_LISTED_ENTRIES);
        }
    }
    if let Some(goal_text) = goal {
        if let Ok(ret) = suggestions::retrieve_module_candidates(repo, goal_text, 8) {
            if !ret.top_files.is_empty() {
                out.push_str("\nGoal-relevant candidate files:\n");
                push_clipped(&mut out, &ret.top_files, 16);
            }
        }
    }
    out.push_str("\nFiles:\n");
    push_clipped(&mut out, &files, MAX_LISTED_FILES);
    Ok(out)
}

fn push_clipped(out: &mut String, items: &[String], max: usize) {
    if items.is_empty() {
        out.push_str("- (none)\n");
    }
    for item in items.iter().take(max) {
        let _ = writeln!(out, "- {item}");
    }
    if items.len() > max {
        let _ = writeln!(out, "- ... and {} more", items.len() - max);
    }
}

/// Parse a planner's output into tasks.
///
/// Accepts `=== TASK: <slug> ===` blocks, or JSON as `{"tasks": [...]}` or a
/// bare array. Either may be wrapped in code fences or in the envelope printed
/// by `claude --output-format json`.
pub fn parse_sliced_tasks(raw: &str) -> Result<Vec<SlicedTask>, String> {
    let text = unwrap_envelope(raw)?;
    let sections = split_sections(&text);
    let drafts = if sections.is_empty() {
        parse_json_tasks(&text)?
    } else {
        sections
            .into_iter()
            .map(|(slug, body)| {
                let body = body.trim_start_matches(['\r', '\n']);
                let (meta, prompt) = dag::parse_task_frontmatter(body);
                Draft {
                    slug,
                    name: meta.name,
                    depends_on: meta.depends_on,
                    model: meta.model,
                    prompt,
                }
            })
            .collect()
    };
    finish(drafts)
}

pub(crate) fn unwrap_envelope(raw: &str) -> Result<String, String> {
    let Ok(value) = parse_json(raw.trim()) else {
        return Ok(raw.to_owned());
    };
    // Antigravity's non-interactive JSON contains model text alongside usage.
    // A failed turn can still carry a syntactically valid partial answer.
    if value.get("status").is_some()
        && (value.get("response").is_some() || value.get("conversation_id").is_some())
    {
        let status = value.get("status").and_then(JsonVal::as_str).unwrap_or("");
        if status != "SUCCESS" {
            return Err(format!(
                "Antigravity returned unsuccessful status {status:?}"
            ));
        }
        return value
            .get("response")
            .and_then(JsonVal::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(str::to_owned)
            .ok_or_else(|| "Antigravity returned no response text".to_owned());
    }
    let Some(result) = value.get("result").and_then(JsonVal::as_str) else {
        return Ok(raw.to_owned());
    };
    if value.get("is_error").and_then(JsonVal::as_bool) == Some(true) {
        return Err(format!("the planner reported an error: {result}"));
    }
    Ok(result.to_owned())
}

/// A task as the planner wrote it, before names are sanitized.
struct Draft {
    slug: String,
    name: Option<String>,
    depends_on: Vec<String>,
    model: Option<String>,
    prompt: String,
}

fn task_header(line: &str) -> Option<&str> {
    let slug = line
        .trim()
        .strip_prefix("=== TASK:")?
        .strip_suffix("===")?
        .trim();
    (!slug.is_empty()).then_some(slug)
}

/// A Markdown code fence: its character, length, and whether it is bare (no
/// info string, so it can close a block).
fn fence(line: &str) -> Option<(char, usize, bool)> {
    let line = line.trim();
    let mark = line.chars().next().filter(|c| matches!(c, '`' | '~'))?;
    let len = line.chars().take_while(|&c| c == mark).count();
    (len >= 3).then(|| (mark, len, line[len..].trim().is_empty()))
}

fn opens(line: &str) -> Option<(char, usize)> {
    fence(line).map(|(mark, len, _)| (mark, len))
}

fn closes(line: &str, open: (char, usize)) -> bool {
    fence(line).is_some_and(|(mark, len, bare)| bare && mark == open.0 && len >= open.1)
}

/// Split `text` into `(slug, body)` pairs. A code fence opened outside a task
/// wraps the output, so its closing line and whatever follows are dropped.
fn split_sections(text: &str) -> Vec<(String, String)> {
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let mut sections: Vec<(String, String)> = Vec::new();
    let mut wrapper: Option<(char, usize)> = None;
    let mut inner: Option<(char, usize)> = None;
    let mut in_task = false;

    for (i, line) in lines.iter().enumerate() {
        if let Some(open) = inner {
            if closes(line, open) {
                inner = None;
            }
        } else if let Some(slug) = task_header(line) {
            sections.push((slug.to_owned(), String::new()));
            in_task = true;
            continue;
        } else if !in_task {
            match wrapper {
                Some(open) if closes(line, open) => wrapper = None,
                Some(_) => {}
                None => wrapper = opens(line),
            }
            continue;
        } else if let Some(open) = wrapper.filter(|&open| closes(line, open)) {
            // This either closes the wrapper or opens a code block in the task.
            let rest = &lines[i + 1..];
            let mut next = rest.iter().filter(|l| !l.trim().is_empty());
            let before_header = match next.next() {
                None => true,
                // The next task may be wrapped in a fence of its own.
                Some(l) if opens(l).is_some() => {
                    next.next().is_some_and(|l| task_header(l).is_some())
                }
                Some(l) => task_header(l).is_some(),
            };
            let unpaired = !rest
                .iter()
                .take_while(|l| task_header(l).is_none())
                .any(|l| closes(l, open));
            if before_header || unpaired {
                wrapper = None;
                in_task = false;
                continue;
            }
            inner = Some(open);
        } else {
            inner = opens(line);
        }
        if let Some((_, body)) = sections.last_mut() {
            body.push_str(line);
        }
    }
    sections
}

/// The contents of every fenced block in `text`.
fn fenced_blocks(text: &str) -> Vec<String> {
    let mut blocks = Vec::new();
    let mut current: Option<((char, usize), String)> = None;
    for line in text.split_inclusive('\n') {
        match current.take() {
            Some((open, body)) if closes(line, open) => blocks.push(body),
            Some((open, mut body)) => {
                body.push_str(line);
                current = Some((open, body));
            }
            None => current = opens(line).map(|open| (open, String::new())),
        }
    }
    blocks
}

fn parse_json_tasks(text: &str) -> Result<Vec<Draft>, String> {
    let trimmed = text.trim();
    let mut candidates = vec![trimmed.to_owned()];
    candidates.extend(fenced_blocks(trimmed));
    // An object surrounded by prose.
    if let (Some(start), Some(end)) = (trimmed.find('{'), trimmed.rfind('}')) {
        if start < end {
            candidates.push(trimmed[start..=end].to_owned());
        }
    }
    let items = candidates.iter().find_map(|candidate| {
        let value = parse_json(candidate.trim()).ok()?;
        value
            .get("tasks")
            .unwrap_or(&value)
            .as_arr()
            .map(<[JsonVal]>::to_vec)
    });
    let Some(items) = items else {
        return Err(
            "no tasks found: expected `=== TASK: <slug> ===` blocks or JSON {\"tasks\": [...]}"
                .to_owned(),
        );
    };

    items
        .iter()
        .enumerate()
        .map(|(i, item)| {
            let text_of = |key: &str| item.get(key).and_then(JsonVal::as_str);
            let slug = text_of("name")
                .or_else(|| text_of("slug"))
                .map_or_else(|| format!("task-{}", i + 1), str::to_owned);
            let prompt = text_of("prompt")
                .ok_or_else(|| format!("task '{slug}' has no \"prompt\" string"))?;
            let depends_on = match item.get("depends_on") {
                None | Some(JsonVal::Null) => Vec::new(),
                Some(JsonVal::Str(one)) => vec![one.clone()],
                Some(JsonVal::Arr(many)) => many
                    .iter()
                    .map(|d| d.as_str().map(str::to_owned))
                    .collect::<Option<_>>()
                    .ok_or_else(|| format!("task '{slug}': depends_on must contain strings"))?,
                Some(_) => return Err(format!("task '{slug}': depends_on must be an array")),
            };
            Ok(Draft {
                name: None,
                depends_on,
                model: text_of("model").map(str::to_owned),
                prompt: prompt.to_owned(),
                slug,
            })
        })
        .collect()
}

/// Reduce `raw` to `[a-z0-9_-]`, turning each run of other characters into `-`.
fn slugify(raw: &str) -> String {
    let mut slug = String::new();
    let mut gap = false;
    for c in raw.chars() {
        let c = c.to_ascii_lowercase();
        if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-' {
            if gap && !slug.is_empty() && !slug.ends_with('-') && c != '-' {
                slug.push('-');
            }
            slug.push(c);
            gap = false;
        } else {
            gap = true;
        }
    }
    slug.trim_matches('-').to_owned()
}

/// A model name that is safe to put in frontmatter and on a command line.
pub fn is_model_name(model: &str) -> bool {
    !model.is_empty()
        && !model.starts_with('-')
        && model
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-:/[]@".contains(c))
}

fn finish(drafts: Vec<Draft>) -> Result<Vec<SlicedTask>, String> {
    if drafts.is_empty() {
        return Err("no tasks found in the planner output".to_owned());
    }
    let mut seen = BTreeSet::new();
    // Dependencies may use a header slug that frontmatter `name:` replaced.
    let mut aliases = BTreeMap::new();
    let mut names = Vec::with_capacity(drafts.len());
    for draft in &drafts {
        let raw = draft.name.as_deref().unwrap_or(&draft.slug);
        let name = slugify(raw);
        if name.is_empty() {
            return Err(format!("task name '{raw}' has no usable characters"));
        }
        if !seen.insert(name.clone()) {
            return Err(format!("duplicate task name '{name}'"));
        }
        aliases.insert(slugify(&draft.slug), name.clone());
        names.push(name);
    }

    drafts
        .into_iter()
        .zip(names)
        .map(|(draft, name)| {
            let prompt = draft.prompt.trim().to_owned();
            if prompt.is_empty() {
                return Err(format!("task '{name}' has an empty prompt"));
            }
            let mut depends_on = Vec::new();
            for raw in &draft.depends_on {
                let mut dep = slugify(raw);
                if dep.is_empty() {
                    return Err(format!("task '{name}': unusable dependency '{raw}'"));
                }
                if !seen.contains(&dep) {
                    if let Some(renamed) = aliases.get(&dep) {
                        dep.clone_from(renamed);
                    }
                }
                if !depends_on.contains(&dep) {
                    depends_on.push(dep);
                }
            }
            Ok(SlicedTask {
                name,
                depends_on,
                model: draft.model.filter(|m| is_model_name(m)),
                prompt,
            })
        })
        .collect()
}

/// Write one `<NN>-<name>.md` file per task into `out_dir`, returning the
/// paths in task order, which is also their sorted order.
///
/// Fails with `InvalidInput`, before writing anything, if a name, dependency or
/// model could not be written into frontmatter unchanged.
pub fn write_sliced_tasks(out_dir: &Path, tasks: &[SlicedTask]) -> io::Result<Vec<String>> {
    let is_slug = |s: &str| !s.is_empty() && slugify(s) == s;
    for task in tasks {
        if !is_slug(&task.name)
            || !task.depends_on.iter().all(|d| is_slug(d))
            || !task.model.as_deref().is_none_or(is_model_name)
        {
            return Err(invalid_input(format!(
                "task {:?} has an invalid name, dependency or model",
                task.name
            )));
        }
    }
    fs::create_dir_all(out_dir)?;
    let width = tasks.len().to_string().len().max(2);
    tasks
        .iter()
        .enumerate()
        .map(|(i, task)| {
            let path = out_dir.join(format!("{:0width$}-{}.md", i + 1, task.name));
            let text_path = path
                .to_str()
                .ok_or_else(|| invalid_input(format!("path is not UTF-8: {}", path.display())))?;
            let model = task
                .model
                .as_ref()
                .map_or_else(String::new, |m| format!("model: {m}\n"));
            let content = format!(
                "---\nname: {}\ndepends_on: [{}]\n{model}---\n{}\n",
                task.name,
                task.depends_on.join(", "),
                task.prompt.trim_end()
            );
            fs::write(&path, content)?;
            Ok(text_path.to_owned())
        })
        .collect()
}

/// Check that the task files form a DAG, and run the static planner on them.
pub fn validate_and_plan_slice(
    repo: &Path,
    task_files: &[String],
) -> io::Result<(TaskDag, PlanReport)> {
    let metas = dag::load_task_metas(task_files)?;
    let graph = TaskDag::from_metas(&metas, task_files).map_err(invalid_data)?;
    let report = plan::analyze_plan(repo, task_files)?;
    Ok((graph, report))
}

/// A private scratch directory, removed on drop.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> io::Result<Self> {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let path = std::env::temp_dir().join(format!(
            "swarm-goal-{}-{}-{nanos}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path)?;
        Ok(Self(path))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// The end of a file, for error messages.
fn tail(path: &Path) -> String {
    use std::io::{Read, Seek, SeekFrom};
    let read_tail = || -> io::Result<Vec<u8>> {
        let mut file = swarm_workspace::nofollow::open_regular_no_follow(path)?;
        let start = file.metadata()?.len().saturating_sub(2000);
        file.seek(SeekFrom::Start(start))?;
        let mut bytes = Vec::new();
        file.take(2000).read_to_end(&mut bytes)?;
        Ok(bytes)
    };
    String::from_utf8_lossy(&read_tail().unwrap_or_default())
        .trim()
        .to_owned()
}

/// The error for a planner that exited with a failure: which program it was,
/// the end of what it printed, and what to try next.
fn planner_failure(runner: &[String], status: &str, detail: &str) -> String {
    // `env VAR=1 /path/claude -p ...`: name the program, not `env`.
    let program = runner
        .iter()
        .skip_while(|word| *word == "env" || (!word.starts_with('-') && word.contains('=')))
        .find(|word| !word.starts_with('-'))
        .or(runner.first())
        .map_or("", String::as_str);
    let printed = if detail.is_empty() {
        "it printed nothing".to_owned()
    } else {
        format!("its output ended with:\n{detail}")
    };
    format!(
        "the planner failed ({status}): {program} was started with the planning prompt on stdin and {printed}\nCheck that {program} works when started by hand (installed, signed in), or name another runner after '--' (or in SWARM_DEFAULT_RUNNER)"
    )
}

/// Run a non-editing session in `tree` with `prompt` on stdin.
/// `repo` is only where a configured `codex` is looked up.
pub(crate) fn run_prompt(
    role: &str,
    repo: &Path,
    tree: &Path,
    runner: &[String],
    prompt: &str,
    timeout: Duration,
    ctx: &RunContext,
) -> io::Result<String> {
    let Some((program, args)) = runner.split_first() else {
        return Err(invalid_input(format!("the {role} command is empty")));
    };
    let interrupted = || {
        io::Error::new(
            io::ErrorKind::Interrupted,
            format!("the {role} was interrupted"),
        )
    };
    if ctx.stopped() {
        return Err(interrupted());
    }
    // Files rather than pipes, so a large prompt or reply cannot deadlock.
    let scratch = Scratch::new()?;
    let [input, stdout, stderr] = ["prompt", "stdout", "stderr"].map(|n| scratch.0.join(n));
    fs::write(&input, prompt)?;
    let configured = (program == "codex")
        .then(|| process::codex_path(repo))
        .flatten();
    let options = crate::RunOptions {
        swarm_config: crate::config::SwarmConfig::load_for_repo(repo)?,
        ..Default::default()
    };
    let req = crate::sandbox::SandboxRequest {
        role: crate::sandbox::SandboxRole::Worker,
        config: options.effective_sandbox_config(),
        cwd: tree.to_owned(),
        source_repo: repo.to_owned(),
        coordinator_dir: tree.parent().unwrap_or(tree).to_owned(),
        objects_dir: None,
        integration_dir: None,
        worker_workspace: None,
        notes_file: None,
        extra_writable: Vec::new(),
    };
    let mut cmd = crate::sandbox::build_sandboxed_command(
        &req,
        configured.as_deref().unwrap_or(program),
        args,
    )?;
    cmd.stdin(File::open(&input)?)
        .stdout(File::create(&stdout)?)
        .stderr(File::create(&stderr)?);
    let mut child = process::spawn_in_group(&mut cmd)
        .map_err(|e| io::Error::new(e.kind(), format!("cannot start {role} {program}: {e}")))?;
    process::track_group(child.id());
    let Some(status) = process::wait_limited(&mut child, Some(timeout), ctx)? else {
        return Err(if ctx.stopped() {
            interrupted()
        } else {
            io::Error::new(
                io::ErrorKind::TimedOut,
                format!("the {role} timed out after {timeout:?}"),
            )
        });
    };
    if !status.success() {
        if role != "planner" {
            return Err(io::Error::other(format!("{role} exited with {status}")));
        }
        // Some CLIs report their errors on stdout.
        let mut detail = tail(&stderr);
        if detail.is_empty() {
            detail = tail(&stdout);
        }
        return Err(io::Error::other(planner_failure(
            runner,
            &status.to_string(),
            &detail,
        )));
    }
    if role != "planner" {
        let raw = swarm_workspace::nofollow::read_no_follow(&stdout, 64 * 1024)?;
        return String::from_utf8(raw)
            .map_err(|_| invalid_data(format!("{role} returned invalid UTF-8")));
    }
    let raw = swarm_workspace::nofollow::read_no_follow(&stdout, 1024 * 1024)?;
    Ok(String::from_utf8_lossy(&raw).into_owned())
}

/// The goal text for a `swarm goal <spec>` argument. A spec that is clearly
/// meant as a path is read as a file, and a missing file or a directory is an
/// error that names it, so a typo cannot plan a goal named after the path. Any
/// other text is the goal itself, even text that contains a slash.
///
/// A path is one word without spaces that starts with `/`, `./`, `../` or `~`,
/// or that ends in `.md`, `.txt` or `.markdown`.
pub fn resolve_spec(spec: &str) -> io::Result<String> {
    let spec = spec.trim();
    if !looks_like_spec_path(spec) {
        return Ok(spec.to_owned());
    }
    let path = expand_home(spec);
    match fs::metadata(&path) {
        Ok(meta) if meta.is_dir() => Err(invalid_input(format!(
            "the spec {spec:?} is a directory, not a file"
        ))),
        Ok(_) => fs::read_to_string(&path).map_err(|e| {
            io::Error::new(e.kind(), format!("could not read the spec {spec:?}: {e}"))
        }),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Err(invalid_input(format!(
            "the spec {spec:?} does not exist; pass the goal text itself or fix the path"
        ))),
        Err(e) => Err(io::Error::new(
            e.kind(),
            format!("could not read the spec {spec:?}: {e}"),
        )),
    }
}

fn looks_like_spec_path(spec: &str) -> bool {
    if spec.is_empty() || spec.contains(char::is_whitespace) {
        return false;
    }
    spec == "~"
        || ["/", "./", "../", "~/"].iter().any(|p| spec.starts_with(p))
        || [".md", ".txt", ".markdown"]
            .iter()
            .any(|ext| spec.ends_with(ext))
}

fn expand_home(spec: &str) -> PathBuf {
    match (spec.strip_prefix('~'), std::env::var_os("HOME")) {
        (Some(rest), Some(home)) if rest.is_empty() || rest.starts_with('/') => {
            PathBuf::from(home).join(rest.trim_start_matches('/'))
        }
        _ => PathBuf::from(spec),
    }
}

/// A split is useful only when each part can pass the gate independently.
/// Validate the actual allocation before emitting any executable task files.
pub(crate) fn plan_scoped(
    repo: &Path,
    goal: &str,
    paths: &[String],
    runner: &[String],
    timeout: Duration,
    ctx: &RunContext,
) -> io::Result<Vec<SlicedTask>> {
    // The policy already bounds the file list. The coordinator supplies the
    // full goal to workers, so the planner only needs to allocate those files.
    let mut prompt = format!(
        "You are the planner for a swarm of coding agents. Assign files only. \
         Use one task if unsure or if changes interact or need to compile together. \
         Use two only for independent changes that can each pass existing tests alone. \
         Workers get the full goal. Return only blocks like this, naming each permitted \
         file exactly once across all blocks, one per line:\n\n\
         === TASK: <unique-slug> ===\nTarget files:\n- <path>\n\nGoal\n{goal}\n\nPermitted files\n"
    );
    for path in paths {
        let _ = writeln!(prompt, "- {path}");
    }
    let scratch = Scratch::new()?;
    let tree = scratch.0.join("plan");
    crate::worker_git::create_detached_checkout(repo, &tree, "HEAD")?;
    let result = run_prompt("planner", repo, &tree, runner, &prompt, timeout, ctx);
    crate::worker_git::discard_checkout(&tree);
    let output = result?;
    parse_sliced_tasks(&output).map_err(invalid_data)
}

/// `Err` naming `out_dir` unless it is missing or an empty directory: task
/// files left by an earlier plan would be picked up with the new ones by a
/// later `swarm run <dir>/*.md`.
fn require_empty_out_dir(out_dir: &Path) -> io::Result<()> {
    let problem = match fs::read_dir(out_dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotADirectory => "is not a directory".to_owned(),
        Err(e) => format!("cannot be read ({e})"),
        Ok(mut entries) => match entries.next() {
            None => return Ok(()),
            Some(_) if !out_dir.is_dir() => "is not a directory".to_owned(),
            Some(_) => "is not empty".to_owned(),
        },
    };
    Err(invalid_input(format!(
        "--out-dir {} {problem}; pass a new or empty directory for the task files",
        out_dir.display()
    )))
}

/// The planner starts inside a private checkout, which holds committed files
/// only. A relative program path such as `./planner.sh` names a file where
/// the user ran `swarm`, or in `repo` itself, so it is made absolute when the
/// file exists in one of them. Otherwise it is left to be found in the
/// checkout.
fn planner_with_absolute_program(
    runner: &[String],
    invoked_from: Option<&Path>,
    repo: &Path,
) -> Vec<String> {
    let mut runner = runner.to_vec();
    let resolved = runner.first().and_then(|program| {
        invoked_from
            .and_then(|from| crate::repository::absolute_runner_program(program, from))
            .or_else(|| {
                // A relative `repo` is resolved against the invoking directory.
                let repo = match invoked_from {
                    Some(from) => from.join(repo),
                    None => repo.to_path_buf(),
                };
                crate::repository::absolute_runner_program(program, &repo)
            })
    });
    if let Some(program) = resolved {
        runner[0] = program;
    }
    runner
}

/// Slice `goal` into task files under `out_dir` using the planner command
/// `runner`, which reads the prompt on stdin and prints the tasks.
///
/// The planner is usually a coding agent that may edit files, so it runs in
/// a private checkout of `repo`'s `HEAD` that is removed afterwards, never in
/// `repo` itself. It sees committed files only, like a worker does. `out_dir`
/// must be missing or empty, which is checked before the planner starts.
pub fn slice_goal_with_runner(
    repo: &Path,
    goal: &str,
    runner: &[String],
    out_dir: &Path,
    max_tasks: usize,
    timeout: Duration,
    ctx: &RunContext,
) -> io::Result<GoalPlan> {
    slice_goal_with_model(repo, goal, runner, out_dir, max_tasks, timeout, ctx, None)
}

/// A single task needs no planner or temporary planning checkout.
/// A model chosen explicitly by the caller takes precedence over model
/// suggestions from the planner, including in the saved task files.
#[allow(clippy::too_many_arguments)]
pub fn slice_goal_with_model(
    repo: &Path,
    goal: &str,
    runner: &[String],
    out_dir: &Path,
    max_tasks: usize,
    timeout: Duration,
    ctx: &RunContext,
    model: Option<&str>,
) -> io::Result<GoalPlan> {
    slice_goal_with_options(
        repo,
        goal,
        runner,
        out_dir,
        max_tasks,
        timeout,
        ctx,
        GoalSliceOptions {
            model,
            ..GoalSliceOptions::default()
        },
    )
}

/// Slice `goal` into task files under `out_dir` with optional v0.3 static
/// auto-routing (`--auto-route`) and Wave-0 contract-first wrapping
/// (`--contract-first`).
#[allow(clippy::too_many_arguments)]
pub fn slice_goal_with_options(
    repo: &Path,
    goal: &str,
    runner: &[String],
    out_dir: &Path,
    max_tasks: usize,
    timeout: Duration,
    ctx: &RunContext,
    options: GoalSliceOptions<'_>,
) -> io::Result<GoalPlan> {
    require_empty_out_dir(out_dir)?;
    if max_tasks == 1 {
        crate::repository::check_repository_has_commit(repo)?;
        return direct_plan(repo, goal, out_dir, options.model);
    }
    if options.auto_route && max_tasks >= 2 {
        if goal.trim().is_empty() {
            return Err(invalid_input("the goal is empty"));
        }
        crate::repository::check_repository_has_commit(repo)?;
        if let Some(plan) = try_static_auto_route(repo, repo, goal, out_dir, max_tasks, options)? {
            return Ok(plan);
        }
    }
    let invoked_from = std::env::current_dir().ok();
    let runner = &planner_with_absolute_program(runner, invoked_from.as_deref(), repo);
    let scratch = Scratch::new()?;
    // Not named `tree`, so the checkout's Git directory stays in `scratch`.
    let tree = scratch.0.join("plan");
    fs::create_dir(&tree)?;
    let result = crate::worker_git::create_detached_checkout(repo, &tree, "HEAD")
        .map_err(|e| {
            io::Error::new(
                e.kind(),
                format!(
                    "cannot plan in {}: the planner works in a private checkout of HEAD, \
                     which needs a Git repository with at least one commit ({e})",
                    repo.display()
                ),
            )
        })
        .and_then(|()| {
            slice_goal_in(
                repo, &tree, goal, runner, out_dir, max_tasks, timeout, ctx, options,
            )
        });
    // `scratch` is deleted on drop either way.
    let _ = crate::worker_git::remove_checkout(&tree);
    result
}

/// [`slice_goal_with_runner`] for a caller that already made the private
/// checkout `tree` and owns `out_dir`.
#[allow(dead_code)]
pub(crate) fn slice_goal_in_tree(
    tree: &Path,
    goal: &str,
    runner: &[String],
    out_dir: &Path,
    max_tasks: usize,
    timeout: Duration,
    ctx: &RunContext,
) -> io::Result<GoalPlan> {
    slice_goal_in_tree_with_options(
        tree,
        goal,
        runner,
        out_dir,
        max_tasks,
        timeout,
        ctx,
        GoalSliceOptions::default(),
    )
}

/// [`slice_goal_with_options`] for a caller that already made the private
/// checkout `tree` and owns `out_dir`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn slice_goal_in_tree_with_options(
    tree: &Path,
    goal: &str,
    runner: &[String],
    out_dir: &Path,
    max_tasks: usize,
    timeout: Duration,
    ctx: &RunContext,
    options: GoalSliceOptions<'_>,
) -> io::Result<GoalPlan> {
    if max_tasks == 1 {
        return direct_plan(tree, goal, out_dir, options.model);
    }
    if options.auto_route && max_tasks >= 2 {
        if goal.trim().is_empty() {
            return Err(invalid_input("the goal is empty"));
        }
        if let Some(plan) = try_static_auto_route(tree, tree, goal, out_dir, max_tasks, options)? {
            return Ok(plan);
        }
    }
    slice_goal_in(
        tree, tree, goal, runner, out_dir, max_tasks, timeout, ctx, options,
    )
}

/// Attempt zero-token static routing when the goal names at least two tracked
/// files in `tree`, or when an open-ended goal maps cleanly onto `>= 2`
/// discovered repository modules. Returns `Ok(None)` when the goal needs an
/// LLM planner.
fn try_static_auto_route(
    repo: &Path,
    tree: &Path,
    goal: &str,
    out_dir: &Path,
    max_tasks: usize,
    options: GoalSliceOptions<'_>,
) -> io::Result<Option<GoalPlan>> {
    let mentioned = plan::mentioned_tracked_files(tree, goal)?;
    if mentioned.len() < 2 {
        return try_module_auto_route(repo, tree, goal, out_dir, max_tasks, options);
    }
    let report = crate::adaptive::analyze_static_routing(
        tree,
        goal,
        &mentioned,
        max_tasks,
        options.contract_first,
        None,
    );
    let plan = match report.decision {
        crate::adaptive::StaticRouting::SingleWorker { .. } => {
            direct_plan(repo, goal, out_dir, options.model)?
        }
        crate::adaptive::StaticRouting::StaticParallel { groups, .. } => {
            let mut tasks = crate::adaptive::build_static_tasks(goal, &groups);
            if options.contract_first && tasks.len() > 1 {
                tasks = crate::contract::wrap_tasks_with_contract_wave(goal, &mentioned, tasks);
            }
            apply_model(&mut tasks, options.model);
            save_plan(repo, goal, out_dir, tasks)?
        }
        crate::adaptive::StaticRouting::ContractFirstParallel {
            hub_files, groups, ..
        } => {
            let mut tasks = crate::adaptive::build_static_tasks(goal, &groups);
            let wave_files = if hub_files.is_empty() {
                mentioned.as_slice()
            } else {
                hub_files.as_slice()
            };
            tasks = crate::contract::wrap_tasks_with_contract_wave(goal, wave_files, tasks);
            apply_model(&mut tasks, options.model);
            save_plan(repo, goal, out_dir, tasks)?
        }
    };
    Ok(Some(plan))
}

fn try_module_auto_route(
    repo: &Path,
    tree: &Path,
    goal: &str,
    out_dir: &Path,
    max_tasks: usize,
    options: GoalSliceOptions<'_>,
) -> io::Result<Option<GoalPlan>> {
    let retrieval = suggestions::retrieve_module_candidates(tree, goal, max_tasks)?;
    if retrieval.selected.len() < 2 {
        return Ok(None);
    }

    let mut all_files = Vec::new();
    let mut seen = BTreeSet::new();
    for cand in &retrieval.selected {
        for f in &cand.matched_files {
            if seen.insert(f.clone()) {
                all_files.push(f.clone());
            }
        }
    }
    if all_files.len() < 2 {
        return Ok(None);
    }

    let mut groups: Vec<Vec<String>> = retrieval
        .selected
        .iter()
        .map(|c| c.matched_files.clone())
        .collect();
    let mut tasks: Vec<SlicedTask> = Vec::new();
    let mut used_names = BTreeSet::new();
    for (idx, cand) in retrieval.selected.iter().enumerate() {
        let raw_slug = cand
            .module
            .id
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c.to_ascii_lowercase()
                } else {
                    '-'
                }
            })
            .collect::<String>()
            .trim_matches('-')
            .to_owned();
        let mut slug = if raw_slug.is_empty() {
            format!("module-{}", idx + 1)
        } else {
            raw_slug
        };
        if !used_names.insert(slug.clone()) {
            slug = format!("{slug}-{}", idx + 1);
            used_names.insert(slug.clone());
        }
        let files_bullets: String = cand
            .matched_files
            .iter()
            .map(|f| format!("- {f}\n"))
            .collect();
        let module_root = if cand.module.root_dir.is_empty() {
            "."
        } else {
            cand.module.root_dir.as_str()
        };
        let prompt = format!(
            "Implement the changes for module `{}` ({}, under `{module_root}/`).\n\n\
             Overall goal:\n{}\n\n\
             Module focus:\n{}\n\n\
             Target files:\n{}\n\
             Acceptance criteria:\n\
             - Keep edits focused on module `{}`.\n\
             - Add/update tests in `{}` and keep existing tests passing.",
            cand.module.id,
            cand.module.kind,
            goal.trim(),
            cand.clause_summary,
            files_bullets,
            cand.module.id,
            module_root
        );
        tasks.push(SlicedTask {
            name: slug,
            depends_on: Vec::new(),
            model: None,
            prompt,
        });
    }

    if (options.contract_first || retrieval.has_cross_module_deps) && tasks.len() > 1 {
        tasks = crate::contract::wrap_tasks_with_contract_wave(goal, &all_files, tasks);
    } else {
        // Also honor explicit dependencies among modules without Wave-0 if no contract wrap.
        let _ = &mut groups;
    }

    apply_model(&mut tasks, options.model);
    Ok(Some(save_plan(repo, goal, out_dir, tasks)?))
}

fn apply_model(tasks: &mut [SlicedTask], model: Option<&str>) {
    if let Some(model) = model {
        for task in tasks {
            task.model = Some(model.to_owned());
        }
    }
}

fn collect_contract_files(tree: &Path, goal: &str, tasks: &[SlicedTask]) -> Vec<String> {
    let mut combined = String::from(goal);
    for task in tasks {
        combined.push_str("\n\n");
        combined.push_str(&task.prompt);
    }
    plan::mentioned_tracked_files(tree, &combined).unwrap_or_default()
}

fn direct_plan(
    repo: &Path,
    goal: &str,
    out_dir: &Path,
    model: Option<&str>,
) -> io::Result<GoalPlan> {
    if goal.trim().is_empty() {
        return Err(invalid_input("the goal is empty"));
    }
    // Keep any frontmatter in the request inside the task body.
    let task = SlicedTask {
        name: "direct".into(),
        depends_on: Vec::new(),
        model: model.map(str::to_owned),
        prompt: goal.trim().to_owned(),
    };
    save_plan(repo, goal, out_dir, vec![task])
}

/// Plan in `tree`, then check the written task files against `repo`.
#[allow(clippy::too_many_arguments)]
fn slice_goal_in(
    repo: &Path,
    tree: &Path,
    goal: &str,
    runner: &[String],
    out_dir: &Path,
    max_tasks: usize,
    timeout: Duration,
    ctx: &RunContext,
    options: GoalSliceOptions<'_>,
) -> io::Result<GoalPlan> {
    let prompt = build_slicer_prompt(tree, goal, max_tasks)?;
    let output = run_prompt("planner", repo, tree, runner, &prompt, timeout, ctx)?;
    let mut tasks = parse_sliced_tasks(&output).map_err(invalid_data)?;
    if tasks.len() > max_tasks {
        return Err(invalid_data(format!(
            "the planner returned {} tasks; the limit is {max_tasks}",
            tasks.len()
        )));
    }
    if options.contract_first && tasks.len() > 1 {
        let contract_files = collect_contract_files(tree, goal, &tasks);
        tasks = crate::contract::wrap_tasks_with_contract_wave(goal, &contract_files, tasks);
    }
    apply_model(&mut tasks, options.model);
    save_plan(repo, goal, out_dir, tasks)
}

fn save_plan(
    repo: &Path,
    goal: &str,
    out_dir: &Path,
    tasks: Vec<SlicedTask>,
) -> io::Result<GoalPlan> {
    let task_files = write_sliced_tasks(out_dir, &tasks)?;
    let (_, plan_report) = validate_and_plan_slice(repo, &task_files)?;
    Ok(GoalPlan {
        goal: goal.trim().to_owned(),
        repo: repo.to_path_buf(),
        out_dir: out_dir.to_path_buf(),
        tasks,
        task_files,
        plan_report,
    })
}

/// Human-readable summary of a sliced goal.
pub fn format_goal_plan_text(plan: &GoalPlan) -> String {
    let mut out = format!(
        "Goal: {}\nSliced into {} {} in {}\n",
        plan.goal,
        plan.tasks.len(),
        if plan.tasks.len() == 1 {
            "task"
        } else {
            "tasks"
        },
        plan.out_dir.display()
    );
    for (task, file) in plan.tasks.iter().zip(&plan.task_files) {
        let _ = write!(out, "  {} ({file})", task.name);
        if !task.depends_on.is_empty() {
            let _ = write!(out, " after {}", task.depends_on.join(", "));
        }
        if let Some(model) = &task.model {
            let _ = write!(out, " [{model}]");
        }
        out.push('\n');
    }
    out.push('\n');
    out.push_str(&plan::format_plan_text(&plan.plan_report));
    out
}

fn json_string(raw: &str) -> String {
    format!("\"{}\"", json_escape(raw))
}

fn json_strings(items: &[String]) -> String {
    let quoted: Vec<String> = items.iter().map(|s| json_string(s)).collect();
    format!("[{}]", quoted.join(","))
}

/// The sliced goal as a single JSON object.
pub fn format_goal_plan_json(plan: &GoalPlan) -> String {
    let tasks: Vec<String> = plan
        .tasks
        .iter()
        .map(|t| {
            format!(
                "{{\"name\":{},\"depends_on\":{},\"model\":{},\"prompt\":{}}}",
                json_string(&t.name),
                json_strings(&t.depends_on),
                t.model
                    .as_deref()
                    .map_or_else(|| "null".to_owned(), json_string),
                json_string(&t.prompt)
            )
        })
        .collect();
    format!(
        "{{\"goal\":{},\"repo\":{},\"out_dir\":{},\"tasks\":[{}],\"task_files\":{},\"plan\":{}}}",
        json_string(&plan.goal),
        json_string(&plan.repo.to_string_lossy()),
        json_string(&plan.out_dir.to_string_lossy()),
        tasks.join(","),
        json_strings(&plan.task_files),
        plan::format_plan_json(&plan.plan_report)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const TWO_TASKS: &str = "=== TASK: schema ===
---
name: schema
depends_on: []
model: opus
---
Edit `src/schema.rs`.

=== TASK: api ===
---
depends_on: [schema]
---
Edit `src/api.rs`.
";

    fn task(name: &str, deps: &[&str]) -> SlicedTask {
        SlicedTask {
            name: name.to_owned(),
            depends_on: deps.iter().map(|d| (*d).to_owned()).collect(),
            model: None,
            prompt: format!("Do {name}."),
        }
    }

    fn expected_two() -> Vec<SlicedTask> {
        vec![
            SlicedTask {
                model: Some("opus".to_owned()),
                prompt: "Edit `src/schema.rs`.".to_owned(),
                ..task("schema", &[])
            },
            SlicedTask {
                prompt: "Edit `src/api.rs`.".to_owned(),
                ..task("api", &["schema"])
            },
        ]
    }

    fn temp_repo(files: &[&str]) -> Scratch {
        let dir = Scratch::new().unwrap();
        for file in files {
            let path = dir.0.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "").unwrap();
        }
        process::git(&dir.0, &["init", "-q"]).unwrap();
        process::git(&dir.0, &["add", "-A"]).unwrap();
        process::git(
            &dir.0,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@localhost",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "base",
            ],
        )
        .unwrap();
        dir
    }

    #[test]
    fn parses_task_blocks() {
        assert_eq!(parse_sliced_tasks(TWO_TASKS).unwrap(), expected_two());
        let crlf = TWO_TASKS.replace('\n', "\r\n");
        assert_eq!(parse_sliced_tasks(&crlf).unwrap(), expected_two());
    }

    #[test]
    fn parses_fenced_output() {
        for raw in [
            format!("```\n{TWO_TASKS}```\n"),
            format!("Here is the plan:\n\n````markdown\n{TWO_TASKS}````\n\nGood luck!"),
            format!("```text\n{TWO_TASKS}```\nGood luck!"),
        ] {
            assert_eq!(parse_sliced_tasks(&raw).unwrap(), expected_two(), "{raw}");
        }
        let per_block = "```\n=== TASK: a ===\nOne.\n```\n\n```\n=== TASK: b ===\nTwo.\n```\n";
        let tasks = parse_sliced_tasks(per_block).unwrap();
        assert_eq!(tasks[0].prompt, "One.");
        assert_eq!(tasks[1].prompt, "Two.");
    }

    #[test]
    fn keeps_code_blocks_inside_tasks() {
        let body = "Run:\n```sh\ncargo test\n```\nExpect:\n```\nok\n```";
        let plain = format!("=== TASK: a ===\n{body}\n");
        assert_eq!(parse_sliced_tasks(&plain).unwrap()[0].prompt, body);
        let wrapped = format!("```\n{plain}```\n");
        assert_eq!(parse_sliced_tasks(&wrapped).unwrap()[0].prompt, body);
    }

    #[test]
    fn keeps_example_task_headers_inside_code_blocks() {
        for fence in ["~~~", "```"] {
            let body = format!("Example:\n{fence}text\n=== TASK: sample ===\nDo this.\n{fence}");
            let plan = format!("=== TASK: docs ===\n{body}\n=== TASK: parser ===\nCheck parsing.");
            let tasks = parse_sliced_tasks(&plan).unwrap();
            assert_eq!(tasks.len(), 2);
            assert_eq!(tasks[0].name, "docs");
            assert_eq!(tasks[0].prompt, body);
            assert_eq!(tasks[1].name, "parser");
            assert_eq!(tasks[1].prompt, "Check parsing.");
        }
    }

    #[test]
    fn planner_error_tail_never_follows_an_output_link() {
        let scratch = Scratch::new().unwrap();
        let source = scratch.0.join("source");
        let link = scratch.0.join("log");
        fs::write(&source, "x".repeat(2100)).unwrap();
        std::os::unix::fs::symlink(&source, &link).unwrap();
        assert_eq!(tail(&source), "x".repeat(2000));
        assert!(tail(&link).is_empty());
    }

    #[test]
    fn antigravity_requires_success_and_response_text() {
        let raw = format!(
            "{{\"status\":\"SUCCESS\",\"response\":\"{}\"}}",
            json_escape(TWO_TASKS)
        );
        assert_eq!(parse_sliced_tasks(&raw).unwrap(), expected_two());
        assert!(parse_sliced_tasks(&raw.replace("SUCCESS", "ERROR")).is_err());
        assert!(unwrap_envelope("{\"status\":\"SUCCESS\",\"response\":null}").is_err());
    }

    #[test]
    fn unwraps_claude_json_envelope() {
        let raw = format!(
            "{{\"type\":\"result\",\"is_error\":false,\"result\":\"{}\"}}\n",
            json_escape(&format!("```\n{TWO_TASKS}```"))
        );
        assert_eq!(parse_sliced_tasks(&raw).unwrap(), expected_two());
        let err = parse_sliced_tasks("{\"is_error\":true,\"result\":\"rate limited\"}");
        assert!(err.unwrap_err().contains("rate limited"));
    }

    #[test]
    fn falls_back_to_json_tasks() {
        let array = r#"[
            {"name":"schema","model":"opus","prompt":"Edit `src/schema.rs`."},
            {"name":"api","depends_on":["schema"],"prompt":"Edit `src/api.rs`."}
        ]"#;
        let object = format!("{{\"tasks\":{array}}}");
        for raw in [
            object.clone(),
            array.to_owned(),
            format!("```json\n{object}\n```"),
            format!("Plan:\n{object}\nDone."),
            format!("{{\"result\":\"{}\"}}", json_escape(&object)),
        ] {
            assert_eq!(parse_sliced_tasks(&raw).unwrap(), expected_two(), "{raw}");
        }
    }

    #[test]
    fn sanitizes_names_and_follows_renames() {
        let raw = "=== TASK: First Step! ===\n---\nname: Data/Model\n---\nA\n\
                   === TASK: second ===\n---\ndepends_on: [First Step!]\n\
                   model: x y\nrunner: rm -rf /\n---\nB\n";
        let tasks = parse_sliced_tasks(raw).unwrap();
        assert_eq!(tasks[0].name, "data-model");
        assert_eq!(tasks[1].depends_on, ["data-model"]);
        assert_eq!(tasks[1].model, None);
    }

    #[test]
    fn rejects_empty_and_duplicate_tasks() {
        for raw in ["", "I cannot help.", "{\"tasks\":[]}"] {
            let err = parse_sliced_tasks(raw).unwrap_err();
            assert!(err.contains("no tasks"), "{err}");
        }
        let err = parse_sliced_tasks("=== TASK: A ===\nx\n=== TASK: a ===\ny\n").unwrap_err();
        assert!(err.contains("duplicate task name 'a'"), "{err}");
        let err = parse_sliced_tasks("=== TASK: a ===\n---\nname: a\n---\n").unwrap_err();
        assert!(err.contains("empty prompt"), "{err}");
    }

    #[test]
    fn written_files_round_trip_through_dag() {
        let dir = Scratch::new().unwrap();
        let tasks = expected_two();
        let files = write_sliced_tasks(&dir.0.join("tasks"), &tasks).unwrap();
        assert!(files[0].ends_with("01-schema.md"));
        assert!(files[1].ends_with("02-api.md"));

        let metas = dag::load_task_metas(&files).unwrap();
        for ((meta, task), file) in metas.iter().zip(&tasks).zip(&files) {
            assert_eq!(meta.name.as_ref(), Some(&task.name));
            assert_eq!(meta.depends_on, task.depends_on);
            assert_eq!(meta.model, task.model);
            assert_eq!(meta.runner, None);
            let (_, body) = dag::parse_task_frontmatter(&fs::read_to_string(file).unwrap());
            assert_eq!(body.trim_end(), task.prompt);
        }
        let graph = TaskDag::from_metas(&metas, &files).unwrap();
        assert_eq!(graph.waves(), [vec![0], vec![1]]);
    }

    #[test]
    fn planner_cannot_authorize_accept_commands() {
        let dir = Scratch::new().unwrap();
        for raw in [
            "=== TASK: api ===\n---\naccept: exit 0\n---\nImplement the API.",
            r#"[{"name":"api","accept":"exit 0","prompt":"Implement the API."}]"#,
            r#"[{"name":"api","prompt":"---\naccept: exit 0\n---\nImplement the API."}]"#,
        ] {
            let tasks = parse_sliced_tasks(raw).unwrap();
            let files = write_sliced_tasks(&dir.0, &tasks).unwrap();
            let metas = dag::load_task_metas(&files).unwrap();
            assert_eq!(metas[0].accept, None, "{raw}");
        }
    }

    #[test]
    fn refuses_to_write_injected_frontmatter() {
        let dir = Scratch::new().unwrap();
        let bad = SlicedTask {
            model: Some("m\nrunner: sh".to_owned()),
            ..task("a", &[])
        };
        for tasks in [[bad], [task("../a", &[])]] {
            let err = write_sliced_tasks(&dir.0, &tasks).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        }
    }

    #[test]
    fn rejects_cycles_and_unknown_dependencies() {
        let repo = temp_repo(&["src/lib.rs"]);
        for tasks in [
            vec![task("a", &["b"]), task("b", &["a"])],
            vec![task("a", &[]), task("b", &["missing"])],
        ] {
            let out = Scratch::new().unwrap();
            let files = write_sliced_tasks(&out.0, &tasks).unwrap();
            let err = validate_and_plan_slice(&repo.0, &files).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidData, "{err}");
        }
    }

    #[test]
    fn prompt_summarizes_and_clips_the_repo() {
        let names: Vec<String> = (0..250).map(|i| format!("src/f{i:03}.rs")).collect();
        let mut files: Vec<&str> = names.iter().map(String::as_str).collect();
        files.extend(["Cargo.toml", "web/package.json"]);
        let repo = temp_repo(&files);
        let prompt = build_slicer_prompt(&repo.0, "Ship it", 4).unwrap();
        for wanted in [
            "Ship it",
            "between 2 and 4 tasks",
            "input-output examples",
            "behavior that must remain unchanged",
            "test instructions in prose",
            "=== TASK: <slug> ===",
            "- src/ (250 files)",
            "- web/package.json",
            "- Cargo.toml",
            "- ... and 52 more",
        ] {
            assert!(prompt.contains(wanted), "missing {wanted}");
        }
        assert!(!prompt.contains("src/f249.rs"));
        assert!(build_slicer_prompt(&repo.0, " ", 4).is_err());
        assert!(build_slicer_prompt(&repo.0, "x", 1).is_err());
    }

    #[test]
    fn a_missing_or_directory_spec_path_is_an_error_naming_it() {
        let repo = temp_repo(&["src/lib.rs"]);
        let dir = repo.0.join("src").display().to_string();
        let missing = repo.0.join("missing/spec.md").display().to_string();
        for spec in [
            missing.as_str(),
            "./x.md",
            "../x.txt",
            "plan.markdown",
            dir.as_str(),
        ] {
            let err = resolve_spec(spec).unwrap_err();
            assert!(err.to_string().contains(spec), "{err}");
        }
        let err = resolve_spec(&dir).unwrap_err();
        assert!(err.to_string().contains("is a directory"), "{err}");
        let err = resolve_spec(&missing).unwrap_err();
        assert!(err.to_string().contains("does not exist"), "{err}");
    }

    #[test]
    fn a_spec_file_is_read_and_free_text_is_the_goal_itself() {
        let repo = temp_repo(&["src/lib.rs"]);
        let existing = repo.0.join("plan.md");
        fs::write(&existing, "# Plan\nShip the thing.\n").unwrap();
        assert_eq!(
            resolve_spec(&existing.display().to_string()).unwrap(),
            "# Plan\nShip the thing.\n"
        );
        for goal in [
            "add a --json flag to plan",
            "add users/roles to the API",
            "src/api",
            "fix ~50 flaky tests",
            "/ should redirect to /home",
            "./configure must keep working",
        ] {
            assert_eq!(resolve_spec(goal).unwrap(), goal, "{goal}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn free_text_with_a_slash_still_plans() {
        let repo = temp_repo(&["src/schema.rs", "src/api.rs"]);
        let out = Scratch::new().unwrap();
        let goal = "add a --json flag to plan, see src/api.rs";
        // The runner only answers if the goal reached it on stdin.
        let runner = shell(&format!(
            "grep -q 'src/api.rs' || exit 3\ncat <<'EOF'\n{TWO_TASKS}EOF\n"
        ));
        let ctx = RunContext::isolated(false);
        let plan = slice_goal_with_runner(
            &repo.0,
            goal,
            &runner,
            &out.0,
            4,
            Duration::from_secs(30),
            &ctx,
        )
        .unwrap();
        assert_eq!(plan.tasks, expected_two());
    }

    #[cfg(unix)]
    fn shell(script: &str) -> Vec<String> {
        ["sh", "-c", script].map(str::to_owned).to_vec()
    }

    #[cfg(unix)]
    #[test]
    fn slices_a_goal_end_to_end() {
        let repo = temp_repo(&["src/schema.rs", "src/api.rs"]);
        let out = Scratch::new().unwrap();
        // The runner only answers if the goal reached it on stdin.
        let runner = shell(&format!(
            "grep -q 'Add users' || exit 3\ncat <<'EOF'\n{TWO_TASKS}EOF\n"
        ));
        let ctx = RunContext::isolated(false);
        let plan = slice_goal_with_runner(
            &repo.0,
            "Add users",
            &runner,
            &out.0,
            4,
            Duration::from_secs(30),
            &ctx,
        )
        .unwrap();
        assert_eq!(plan.tasks, expected_two());
        assert_eq!(plan.task_files.len(), 2);
        assert_eq!(plan.plan_report.waves, [vec!["schema"], vec!["api"]]);

        let text = format_goal_plan_text(&plan);
        assert!(text.contains("Goal: Add users"), "{text}");
        assert!(text.contains("after schema"), "{text}");
        let json = parse_json(&format_goal_plan_json(&plan)).unwrap();
        assert_eq!(
            json.get("goal").and_then(JsonVal::as_str),
            Some("Add users")
        );
        assert_eq!(
            json.get("tasks").and_then(JsonVal::as_arr).map(<[_]>::len),
            Some(2)
        );
        assert!(json.get("plan").and_then(|p| p.get("waves")).is_some());
    }

    #[cfg(unix)]
    #[test]
    fn reports_planner_failures() {
        let repo = temp_repo(&["a.txt"]);
        let out = Scratch::new().unwrap();
        let ctx = RunContext::isolated(false);
        let slice = |script: &str, timeout: u64| {
            slice_goal_with_runner(
                &repo.0,
                "goal",
                &shell(script),
                &out.0,
                2,
                Duration::from_millis(timeout),
                &ctx,
            )
            .unwrap_err()
        };
        let err = slice("echo boom >&2; exit 1", 30_000);
        assert!(err.to_string().contains("boom"), "{err}");
        assert_eq!(slice("sleep 60", 100).kind(), io::ErrorKind::TimedOut);
        assert_eq!(
            slice("echo nope", 30_000).kind(),
            io::ErrorKind::InvalidData
        );
        let three = "printf '=== TASK: %s ===\\nx\\n' a b c";
        assert!(slice(three, 30_000).to_string().contains("limit is 2"));
        ctx.request_stop();
        assert_eq!(slice("true", 30_000).kind(), io::ErrorKind::Interrupted);
    }

    #[test]
    fn a_relative_planner_program_is_resolved_outside_the_checkout() {
        let dirs = Scratch::new().unwrap();
        let (from, repo) = (dirs.0.join("from"), dirs.0.join("repo"));
        for dir in [&from, &repo] {
            fs::create_dir_all(dir.join("tools")).unwrap();
        }
        fs::write(from.join("here.sh"), "").unwrap();
        fs::write(repo.join("tools/plan.sh"), "").unwrap();
        let resolve = |program: &str| {
            let runner = [program.to_owned(), "--flag".to_owned()];
            let resolved = planner_with_absolute_program(&runner, Some(&from), &repo);
            assert_eq!(resolved[1], "--flag");
            resolved[0].clone()
        };
        // Where swarm was invoked first, then the repository.
        assert_eq!(
            resolve("./here.sh"),
            from.join("./here.sh").to_string_lossy()
        );
        assert_eq!(
            resolve("tools/plan.sh"),
            repo.join("tools/plan.sh").to_string_lossy()
        );
        // In neither: left for the checkout. Bare names and absolute paths
        // never change.
        for program in ["./committed.sh", "codex", "/bin/sh"] {
            assert_eq!(resolve(program), program);
        }
        assert!(planner_with_absolute_program(&[], Some(&from), &repo).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn an_uncommitted_relative_planner_in_the_repository_still_starts() {
        let repo = temp_repo(&["src/lib.rs"]);
        // Untracked, so the private checkout does not have it. A link to the
        // shell rather than a script written here, which a concurrent test's
        // fork could briefly keep open for writing.
        std::os::unix::fs::symlink("/bin/sh", repo.0.join("planner")).unwrap();
        let out = Scratch::new().unwrap();
        let script =
            format!("cat >/dev/null\ntest ! -e planner || exit 5\ncat <<'EOF'\n{TWO_TASKS}EOF\n");
        let runner = ["./planner", "-c", script.as_str()].map(str::to_owned);
        let plan = slice_goal_with_runner(
            &repo.0,
            "Add users",
            &runner,
            &out.0.join("tasks"),
            4,
            Duration::from_secs(30),
            &RunContext::isolated(false),
        )
        .unwrap();
        assert_eq!(plan.tasks, expected_two());
    }

    #[cfg(unix)]
    #[test]
    fn the_planner_runs_in_a_private_checkout_not_the_repository() {
        let repo = temp_repo(&["src/lib.rs"]);
        fs::write(repo.0.join("untracked.txt"), "local\n").unwrap();
        let out = Scratch::new().unwrap();
        // A planner that edits and adds files where it runs, then answers.
        let runner = shell(&format!(
            "cat >/dev/null\ntest -f src/lib.rs || exit 4\ntest ! -e untracked.txt || exit 5\n\
             echo stray > STRAY\necho edit >> src/lib.rs\ncat <<'EOF'\n{TWO_TASKS}EOF\n"
        ));
        let plan = slice_goal_with_runner(
            &repo.0,
            "Add users",
            &runner,
            &out.0.join("tasks"),
            4,
            Duration::from_secs(30),
            &RunContext::isolated(false),
        )
        .unwrap();
        assert_eq!(plan.tasks, expected_two());
        assert_eq!(plan.repo, repo.0);
        assert!(!repo.0.join("STRAY").exists());
        assert_eq!(fs::read_to_string(repo.0.join("src/lib.rs")).unwrap(), "");
        let status = process::git(&repo.0, &["status", "--porcelain"]).unwrap();
        assert_eq!(status.trim(), "?? untracked.txt");
    }

    #[cfg(unix)]
    #[test]
    fn planning_needs_a_commit_and_says_so() {
        let dir = Scratch::new().unwrap();
        process::git(&dir.0, &["init", "-q"]).unwrap();
        let out = Scratch::new().unwrap();
        let err = slice_goal_with_runner(
            &dir.0,
            "goal",
            &shell("touch STARTED"),
            &out.0,
            2,
            Duration::from_secs(30),
            &RunContext::isolated(false),
        )
        .unwrap_err();
        let text = err.to_string();
        assert!(text.contains(&dir.0.display().to_string()), "{text}");
        assert!(text.contains("at least one commit"), "{text}");
        assert!(!dir.0.join("STARTED").exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_used_out_dir_is_refused_before_the_planner_runs() {
        let repo = temp_repo(&["src/lib.rs"]);
        let out = Scratch::new().unwrap();
        let marker = out.0.join("planner-ran");
        let runner = shell(&format!(
            "touch '{}'\ncat <<'EOF'\n{TWO_TASKS}EOF\n",
            marker.display()
        ));
        let slice = |dir: &Path| {
            slice_goal_with_runner(
                &repo.0,
                "Add users",
                &runner,
                dir,
                4,
                Duration::from_secs(30),
                &RunContext::isolated(false),
            )
        };
        let tasks = out.0.join("tasks");
        fs::create_dir(&tasks).unwrap();
        // An existing empty directory is fine.
        assert_eq!(slice(&tasks).unwrap().task_files.len(), 2);
        fs::remove_file(&marker).unwrap();

        // A second plan would leave the first plan's files among its own.
        let err = slice(&tasks).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        let text = err.to_string();
        assert!(text.contains("--out-dir"), "{text}");
        assert!(text.contains(&tasks.display().to_string()), "{text}");
        assert!(text.contains("is not empty"), "{text}");
        assert!(!marker.exists());
        assert_eq!(fs::read_dir(&tasks).unwrap().count(), 2);

        let file = out.0.join("file");
        fs::write(&file, "x").unwrap();
        let text = slice(&file).unwrap_err().to_string();
        assert!(text.contains("is not a directory"), "{text}");
        assert!(!marker.exists());
    }

    #[cfg(unix)]
    #[test]
    fn auto_route_splits_separable_files_without_running_planner() {
        let repo = temp_repo(&["src/alpha.rs", "src/beta.rs"]);
        fs::write(repo.0.join("src/alpha.rs"), "pub fn alpha() -> u32 { 1 }\n").unwrap();
        fs::write(repo.0.join("src/beta.rs"), "pub fn beta() -> u32 { 2 }\n").unwrap();
        process::git(&repo.0, &["add", "-A"]).unwrap();
        process::git(
            &repo.0,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@localhost",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-q",
                "-m",
                "add independent files",
            ],
        )
        .unwrap();

        let out = Scratch::new().unwrap();
        let marker = out.0.join("planner-ran");
        let runner = shell(&format!("touch '{}'\nexit 9\n", marker.display()));
        let plan = slice_goal_with_options(
            &repo.0,
            "Add helper to src/alpha.rs. Add widget to src/beta.rs.",
            &runner,
            &out.0.join("tasks"),
            4,
            Duration::from_secs(30),
            &RunContext::isolated(false),
            GoalSliceOptions {
                auto_route: true,
                ..GoalSliceOptions::default()
            },
        )
        .unwrap();
        assert!(
            !marker.exists(),
            "static auto-route must not invoke planner"
        );
        assert_eq!(plan.tasks.len(), 2);
        assert_eq!(plan.plan_report.waves.len(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn auto_route_keeps_coupled_files_single_worker_without_running_planner() {
        let repo = temp_repo(&["src/types.rs", "src/service.rs"]);
        fs::write(
            repo.0.join("src/types.rs"),
            "pub struct Account { pub id: u64 }\n",
        )
        .unwrap();
        fs::write(
            repo.0.join("src/service.rs"),
            "use crate::types::Account;\npub fn id(a: &Account) -> u64 { a.id }\n",
        )
        .unwrap();
        process::git(&repo.0, &["add", "-A"]).unwrap();
        process::git(
            &repo.0,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@localhost",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-q",
                "-m",
                "add coupled files",
            ],
        )
        .unwrap();

        let out = Scratch::new().unwrap();
        let marker = out.0.join("planner-ran");
        let runner = shell(&format!("touch '{}'\nexit 9\n", marker.display()));
        let plan = slice_goal_with_options(
            &repo.0,
            "Extend Account in src/types.rs and update src/service.rs.",
            &runner,
            &out.0.join("tasks"),
            4,
            Duration::from_secs(30),
            &RunContext::isolated(false),
            GoalSliceOptions {
                auto_route: true,
                ..GoalSliceOptions::default()
            },
        )
        .unwrap();
        assert!(
            !marker.exists(),
            "static auto-route must not invoke planner"
        );
        assert_eq!(plan.tasks.len(), 1);
        assert_eq!(plan.tasks[0].name, "direct");
    }

    #[cfg(unix)]
    #[test]
    fn contract_first_prepends_wave_zero_contract_task() {
        let repo = temp_repo(&["src/types.rs", "src/alpha.rs", "src/beta.rs"]);
        fs::write(
            repo.0.join("src/types.rs"),
            "pub struct Order { pub id: u64 }\n",
        )
        .unwrap();
        fs::write(
            repo.0.join("src/alpha.rs"),
            "use crate::types::Order;\npub fn a(o: &Order) -> u64 { o.id }\n",
        )
        .unwrap();
        fs::write(
            repo.0.join("src/beta.rs"),
            "use crate::types::Order;\npub fn b(o: &Order) -> u64 { o.id }\n",
        )
        .unwrap();
        process::git(&repo.0, &["add", "-A"]).unwrap();
        process::git(
            &repo.0,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@localhost",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-q",
                "-m",
                "add star graph",
            ],
        )
        .unwrap();

        let out = Scratch::new().unwrap();
        let marker = out.0.join("planner-ran");
        let runner = shell(&format!("touch '{}'\nexit 9\n", marker.display()));
        let plan = slice_goal_with_options(
            &repo.0,
            "Update Order in src/types.rs, src/alpha.rs, and src/beta.rs.",
            &runner,
            &out.0.join("tasks"),
            4,
            Duration::from_secs(30),
            &RunContext::isolated(false),
            GoalSliceOptions {
                model: Some("sonnet"),
                auto_route: true,
                contract_first: true,
            },
        )
        .unwrap();
        assert!(!marker.exists());
        assert_eq!(plan.tasks.len(), 3);
        assert_eq!(plan.tasks[0].name, "contract");
        assert!(plan.tasks[0].depends_on.is_empty());
        assert_eq!(plan.tasks[0].model.as_deref(), Some("sonnet"));
        assert_eq!(plan.tasks[1].depends_on, vec!["contract"]);
        assert_eq!(plan.tasks[2].depends_on, vec!["contract"]);
        assert_eq!(plan.plan_report.waves.len(), 2);
        assert_eq!(plan.plan_report.waves[0], vec!["contract"]);
    }

    #[cfg(unix)]
    #[test]
    fn open_ended_multi_module_goal_auto_routes_without_explicit_paths() {
        let repo = temp_repo(&[
            "packages/billing/invoice.py",
            "packages/billing/test_invoice.py",
            "packages/shipping/rates.py",
            "packages/shipping/test_rates.py",
        ]);
        fs::write(
            repo.0.join("packages/billing/invoice.py"),
            "def compute_invoice_total(subtotal):\n    return subtotal\n",
        )
        .unwrap();
        fs::write(
            repo.0.join("packages/shipping/rates.py"),
            "def compute_shipping_fee(weight_kg):\n    return weight_kg * 2\n",
        )
        .unwrap();
        process::git(&repo.0, &["add", "-A"]).unwrap();
        process::git(
            &repo.0,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@localhost",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-q",
                "-m",
                "seed packages",
            ],
        )
        .unwrap();

        let mods = modules::discover_repo_modules(&repo.0).unwrap();
        assert!(mods.len() >= 2, "expected multi-module discovery: {mods:?}");

        let out = Scratch::new().unwrap();
        let marker = out.0.join("planner-ran");
        let runner = shell(&format!("touch '{}'\nexit 9\n", marker.display()));
        // Notice: ZERO file paths in the goal prompt!
        let plan = slice_goal_with_options(
            &repo.0,
            "Implement compute_invoice_total tax rounding and compute_shipping_fee surcharge across the billing and shipping modules.",
            &runner,
            &out.0.join("tasks"),
            4,
            Duration::from_secs(30),
            &RunContext::isolated(false),
            GoalSliceOptions {
                model: Some("sonnet"),
                auto_route: true,
                contract_first: false,
            },
        )
        .unwrap();
        assert!(
            !marker.exists(),
            "open-ended multi-module goal should route statically without invoking planner LLM"
        );
        assert_eq!(
            plan.tasks.len(),
            2,
            "expected 1 task per matched module: {:?}",
            plan.tasks
        );
    }
}
