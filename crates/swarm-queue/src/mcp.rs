//! Zero-dependency stdio MCP server (`swarm mcp`) with MCP App support
//! (`ui://swarmspace/blocks.html`) for Antigravity, Claude Code, and Codex.
//!
//! Speaks newline-delimited JSON-RPC 2.0 on stdin/stdout (logs go exclusively
//! to stderr so stdout stays clean).

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{mpsc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::tools_list_json;
use crate::util::{now_unix, unique_run_id};
use swarm_workspace::{DiskBudget, SlotPool};

#[cfg(unix)]
use crate::broker::{default_socket_path, BrokerClient};
use crate::calibrate::{calibrate_repo, CalibrateOptions};
use crate::config::{repo_id_for, SwarmConfig};
use crate::json::json_escape;
use crate::lifecycle::{
    load_manifest_extra, load_run_flags, load_run_manifest, manual_merge_branch,
    pending_tasks_for_resume, prune_workspaces, rollback_merge_with, save_manifest_extra,
    verified_resume_base,
};
use crate::process::{git, RunContext};
use crate::publish::{land_staged_tip, pending_staged_tips, PublishOutcome};
use crate::viz::load_run_state_json;

pub const APP_RESOURCE_URI: &str = "ui://swarmspace/blocks.html";
pub const APP_MIME_TYPE: &str = "text/html;profile=mcp-app";

/// Configuration for `swarm mcp`.
#[derive(Clone, Debug)]
pub struct McpConfig {
    pub data_dir: PathBuf,
    pub app_html_path: Option<PathBuf>,
}

impl McpConfig {
    pub fn default_data_dir() -> PathBuf {
        crate::config::mcp_data_dir()
    }

    fn runs_root(&self) -> PathBuf {
        self.data_dir.join("runs")
    }
}

pub use crate::json::{parse_json, JsonVal};

#[derive(Clone, Debug)]
struct TrackedRun {
    run_id: String,
    branch: String,
    repo: String,
    run_dir: String,
    pid: u32,
    started_unix: u64,
}

fn registry_path(data_dir: &Path) -> PathBuf {
    data_dir.join("runs.tsv")
}

const MAX_REGISTRY_BYTES: u64 = 4 * 1024 * 1024;

fn user_id() -> u32 {
    extern "C" {
        fn getuid() -> u32;
    }
    // SAFETY: getuid has no preconditions.
    unsafe { getuid() }
}

fn registry_field(name: &str, value: &str) -> io::Result<()> {
    if value.chars().any(char::is_control) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{name} contains a control character"),
        ));
    }
    Ok(())
}

fn check_data_dir(dir: &Path) -> io::Result<()> {
    // A trailing slash or "/." would make lstat follow a final symlink.
    let clean: PathBuf = dir.components().collect();
    let meta = fs::symlink_metadata(clean)?;
    if !meta.is_dir() || meta.uid() != user_id() || meta.mode() & 0o022 != 0 {
        return Err(io::Error::other(format!(
            "{} must be a real user-owned directory without group or other write access",
            dir.display()
        )));
    }
    Ok(())
}

fn prepare_data_dir(dir: &Path) -> io::Result<()> {
    if dir.as_os_str().is_empty() {
        return Err(io::Error::other(
            "set SWARM_HOME, HOME or --data-dir for MCP storage",
        ));
    }
    registry_field("MCP data directory", &dir.to_string_lossy())?;
    let default = dir == crate::config::expand_swarm_path("~/.swarm/mcp");
    if default {
        if let Some(parent) = dir.parent() {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(parent)?;
            check_data_dir(parent)?;
        }
    }
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    check_data_dir(dir)?;
    // Do not change permissions on a directory explicitly chosen by the user.
    if default && fs::symlink_metadata(dir)?.mode() & 0o7777 != 0o700 {
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

// Lock a stable sibling, since replacing runs.tsv changes its inode.
fn registry_lock(dir: &Path) -> io::Result<fs::File> {
    let path = dir.join("runs.tsv.lock");
    let file = match OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
    {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            swarm_workspace::nofollow::open_regular_no_follow(&path)?
        }
        result => result?,
    };
    let meta = file.metadata()?;
    if meta.uid() != user_id() || meta.nlink() != 1 || meta.mode() & 0o022 != 0 {
        return Err(io::Error::other(format!("unsafe lock {}", path.display())));
    }
    let start = std::time::Instant::now();
    while !swarm_workspace::disk::try_flock_exclusive(&file)? {
        if start.elapsed() >= Duration::from_secs(30) {
            return Err(io::Error::other(format!(
                "timed out locking {}",
                path.display()
            )));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Ok(file)
}

fn read_registry(dir: &Path) -> io::Result<String> {
    check_data_dir(dir)?;
    let path = registry_path(dir);
    let meta = match fs::symlink_metadata(&path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(String::new()),
        result => result?,
    };
    if !meta.is_file() || meta.uid() != user_id() || meta.nlink() != 1 || meta.mode() & 0o022 != 0 {
        return Err(io::Error::other(format!(
            "unsafe registry {}",
            path.display()
        )));
    }
    String::from_utf8(swarm_workspace::nofollow::read_no_follow(
        &path,
        MAX_REGISTRY_BYTES,
    )?)
    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

impl TrackedRun {
    fn validate(&self) -> io::Result<()> {
        for (key, value) in [
            ("run_id", &self.run_id),
            ("branch", &self.branch),
            ("repo", &self.repo),
            ("run_dir", &self.run_dir),
        ] {
            registry_field(key, value)?;
        }
        if self.run_id.is_empty() || self.run_id.contains('/') || self.run_dir.is_empty() {
            return Err(io::Error::other("invalid runs.tsv run_id or run_dir"));
        }
        Ok(())
    }

    fn parse(line: &str) -> Option<Self> {
        let mut fields = line.split('\t');
        let run = Self {
            run_id: fields.next()?.into(),
            branch: fields.next()?.into(),
            repo: fields.next()?.into(),
            run_dir: fields.next()?.into(),
            pid: fields.next()?.parse().ok()?,
            started_unix: fields.next()?.parse().ok()?,
        };
        run.validate().ok()?;
        fields.next().is_none().then_some(run)
    }
}

fn prepare_registry(dir: &Path) -> io::Result<()> {
    prepare_data_dir(dir)?;
    let _lock = registry_lock(dir)?;
    read_registry(dir).map(drop)
}

fn append_tracked_run(data_dir: &Path, run: &TrackedRun) -> io::Result<()> {
    run.validate()?;
    prepare_data_dir(data_dir)?;
    let _lock = registry_lock(data_dir)?;
    let mut raw = read_registry(data_dir)?;
    if !raw.is_empty() && !raw.ends_with('\n') {
        raw.push('\n');
    }
    raw.push_str(&format!(
        "{}\t{}\t{}\t{}\t{}\t{}\n",
        run.run_id, run.branch, run.repo, run.run_dir, run.pid, run.started_unix
    ));
    if raw.len() as u64 > MAX_REGISTRY_BYTES {
        return Err(io::Error::other(
            "runs.tsv exceeds the MCP registry size limit",
        ));
    }
    let tmp = data_dir.join(unique_run_id(".runs.tsv-", now_unix()));
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&tmp)?;
    let result = file
        .write_all(raw.as_bytes())
        .and_then(|()| fs::rename(&tmp, registry_path(data_dir)));
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

fn load_tracked_runs(data_dir: &Path) -> Vec<TrackedRun> {
    // Atomic replacement lets readers use a single consistent snapshot.
    let mut runs: Vec<_> = read_registry(data_dir)
        .unwrap_or_default()
        .split('\n')
        .filter_map(TrackedRun::parse)
        .collect();
    // Runs started from the command line (`swarm run`, `resume`, `goal
    // --execute`) register themselves in `$SWARM_HOME/runs.tsv`.
    for run in crate::run_registry::registered() {
        let known = runs
            .iter()
            .any(|r| fs::canonicalize(&r.run_dir).is_ok_and(|dir| dir == run.run_dir));
        if known {
            continue;
        }
        let goal = crate::goal_session::session_root(&run.run_dir);
        if goal
            .as_ref()
            .is_some_and(|root| crate::goal_session::latest(root) != run.run_dir)
        {
            continue;
        }
        let name = goal
            .as_deref()
            .unwrap_or(&run.run_dir)
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "run".to_owned());
        runs.push(TrackedRun {
            run_id: name,
            branch: run.branch,
            repo: run.repo,
            run_dir: run.run_dir.display().to_string(),
            pid: run.pid,
            started_unix: run.started_unix,
        });
    }
    // Autopilot runs live outside the per-host registry. Only accept attempts
    // whose recorded path refers back to their own directory.
    let home = crate::config::expand_swarm_path("~/.swarm/autopilot");
    for project in fs::read_dir(home).into_iter().flatten().flatten() {
        let mut folders: Vec<_> = fs::read_dir(project.path().join("runs"))
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .collect();
        folders.sort_unstable();
        for folder in folders.into_iter().rev().take(20) {
            let run = folder.join("run");
            let Some(a) = crate::dashboard::attempt(&run) else {
                continue;
            };
            let field = |k| crate::inspection::field(&a, k).to_string();
            if runs.iter().any(|r| Path::new(&r.run_dir) == run) {
                continue;
            }
            runs.push(TrackedRun {
                run_id: field("attempt"),
                branch: field("branch"),
                repo: field("repository"),
                run_dir: field("run"),
                pid: 0,
                started_unix: a.get("started_at").and_then(JsonVal::as_u64).unwrap_or(0),
            });
        }
    }
    runs.sort_by_key(|run| std::cmp::Reverse(run.started_unix));
    runs
}

/// Run directories named `swarm-*` directly under `root` (`/tmp` in the
/// server) that hold `results.tsv` or `events.jsonl` and are not in `tracked`.
///
/// `/tmp` is writable by every local user and by workers, so these are only
/// ever listed by `swarm_list_runs`. They are never accepted as a `run_dir`
/// and never chosen as the default run. A directory owned by another user, or
/// writable by group or others, is not listed at all.
fn discover_untracked_runs(root: &Path, tracked: &[TrackedRun]) -> Vec<TrackedRun> {
    let uid = user_id();
    // Compared after resolving symlinks: `/tmp` is `/private/tmp` on macOS.
    let known: std::collections::HashSet<PathBuf> = tracked
        .iter()
        .filter_map(|r| fs::canonicalize(&r.run_dir).ok())
        .collect();
    let mut found = Vec::new();
    for entry in fs::read_dir(root).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with("swarm-") {
            continue;
        }
        let path = entry.path();
        // `symlink_metadata`: a link planted in `/tmp` is not followed.
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.is_dir() || meta.uid() != uid || meta.mode() & 0o022 != 0 {
            continue;
        }
        if !path.join("results.tsv").is_file() && !path.join("events.jsonl").is_file() {
            continue;
        }
        if fs::canonicalize(&path).is_ok_and(|real| known.contains(&real)) {
            continue;
        }
        let started_unix = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_secs());
        found.push(TrackedRun {
            run_id: name.clone(),
            branch: name,
            repo: String::new(),
            run_dir: path.display().to_string(),
            pid: 0,
            started_unix,
        });
    }
    found.sort_by_key(|run| std::cmp::Reverse(run.started_unix));
    found
}

fn resolve_app_html(config: &McpConfig) -> String {
    let mut candidates = Vec::new();
    if let Some(ref p) = config.app_html_path {
        candidates.push(p.clone());
    }
    if let Ok(env_p) = std::env::var("SWARM_APP_HTML") {
        if !env_p.trim().is_empty() {
            candidates.push(PathBuf::from(env_p));
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("blocks-app.html"));
        }
    }
    for path in candidates {
        if let Ok(html) = fs::read_to_string(&path) {
            if !html.trim().is_empty() {
                return html;
            }
        }
    }
    include_str!("../../../plugins/antigravity/app/dist/blocks-app.html").to_owned()
}

/// The runner for a tool call that names none; see [`crate::runner::default_runner`].
fn default_runner_for_mcp(repo: &str, model: Option<&str>) -> Result<Vec<String>, ToolReply> {
    crate::runner::default_runner(Some(Path::new(repo)), model)
        .map_err(|error| tool_error(error.to_string()))
}

/// Diff bytes returned by `app_block_diff` before it is cut short.
const MAX_DIFF_BYTES: usize = 16 * 1024;

type ToolReply = (bool, String, String);

fn tool_error(msg: impl Into<String>) -> ToolReply {
    (true, msg.into(), "{}".to_owned())
}

fn required_str<'a>(args: &'a JsonVal, key: &str) -> Result<&'a str, ToolReply> {
    args.get(key)
        .and_then(JsonVal::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| tool_error(format!("missing required argument: {key}")))
}

/// The `inputSchema` of every tool, by tool name, read once from the list the
/// server publishes. Arguments are checked against the same text a client sees.
fn tool_schemas() -> &'static BTreeMap<String, JsonVal> {
    static SCHEMAS: std::sync::OnceLock<BTreeMap<String, JsonVal>> = std::sync::OnceLock::new();
    SCHEMAS.get_or_init(|| {
        let mut schemas = BTreeMap::new();
        let listed = parse_json(tools_list_json()).ok();
        let tools = listed
            .as_ref()
            .and_then(|list| list.get("tools"))
            .and_then(JsonVal::as_arr)
            .unwrap_or_default();
        for tool in tools {
            if let (Some(name), Some(schema)) = (
                tool.get("name").and_then(JsonVal::as_str),
                tool.get("inputSchema"),
            ) {
                schemas.insert(name.to_owned(), schema.clone());
            }
        }
        schemas
    })
}

/// How an argument of the wrong type is described in an error.
fn json_kind(value: &JsonVal) -> String {
    match value {
        JsonVal::Null => "null".to_owned(),
        JsonVal::Bool(flag) => format!("{flag}"),
        JsonVal::Num(n) => format!("the number {n}"),
        JsonVal::Str(text) if text.chars().count() <= 40 => format!("the string {text:?}"),
        JsonVal::Str(_) => "a string".to_owned(),
        JsonVal::Arr(items) if items.is_empty() => "an empty array".to_owned(),
        JsonVal::Arr(_) => "an array".to_owned(),
        JsonVal::Obj(_) => "an object".to_owned(),
    }
}

/// `a, b or c`.
fn or_list(items: &[&str]) -> String {
    match items {
        [] => String::new(),
        [only] => (*only).to_owned(),
        [head @ .., last] => format!("{} or {last}", head.join(", ")),
    }
}

/// What a schema accepts, in words.
fn schema_expectation(schema: &JsonVal) -> String {
    if let Some(choices) = schema.get("oneOf").and_then(JsonVal::as_arr) {
        let each: Vec<String> = choices.iter().map(schema_expectation).collect();
        return or_list(&each.iter().map(String::as_str).collect::<Vec<_>>());
    }
    match schema.get("type").and_then(JsonVal::as_str) {
        Some("string") => "a string".to_owned(),
        Some("boolean") => "true or false".to_owned(),
        Some("integer") => "a whole number".to_owned(),
        Some("number") => "a number".to_owned(),
        Some("array") => match schema
            .get("items")
            .and_then(|items| items.get("type"))
            .and_then(JsonVal::as_str)
        {
            Some("string") => "an array of strings".to_owned(),
            _ => "an array".to_owned(),
        },
        Some("object") => "an object".to_owned(),
        _ => "a value of another type".to_owned(),
    }
}

/// Checks `value` against `schema`: its type, the types of what it holds,
/// required and unknown properties, and enum values. `path` names the value
/// in the error (`jobs`, `tasks[1].depends_on`). A `null` property and a blank
/// enum string count as "not given", which is how the tools read them.
fn check_against_schema(path: &str, schema: &JsonVal, value: &JsonVal) -> Result<(), String> {
    let mismatch = || {
        format!(
            "{path} must be {}, got {}",
            schema_expectation(schema),
            json_kind(value)
        )
    };
    if let Some(choices) = schema.get("oneOf").and_then(JsonVal::as_arr) {
        let mut same_kind_error = None;
        for choice in choices {
            match check_against_schema(path, choice, value) {
                Ok(()) => return Ok(()),
                Err(error) => {
                    let kind = choice.get("type").and_then(JsonVal::as_str);
                    let same_kind = matches!(
                        (kind, value),
                        (Some("object"), JsonVal::Obj(_)) | (Some("array"), JsonVal::Arr(_))
                    );
                    if same_kind {
                        same_kind_error = Some(error);
                    }
                }
            }
        }
        return Err(same_kind_error.unwrap_or_else(mismatch));
    }
    match (schema.get("type").and_then(JsonVal::as_str), value) {
        (Some("string"), JsonVal::Str(text)) => {
            let allowed: Vec<&str> = schema
                .get("enum")
                .and_then(JsonVal::as_arr)
                .unwrap_or_default()
                .iter()
                .filter_map(JsonVal::as_str)
                .collect();
            if !allowed.is_empty()
                && !text.trim().is_empty()
                && !allowed.iter().any(|choice| {
                    if path.ends_with(".effort") {
                        choice.eq_ignore_ascii_case(text.trim())
                    } else {
                        *choice == text.as_str()
                    }
                })
            {
                return Err(format!(
                    "{path} must be {}, got {text:?}",
                    or_list(&allowed)
                ));
            }
            Ok(())
        }
        (Some("boolean"), JsonVal::Bool(_)) => Ok(()),
        (Some("integer"), JsonVal::Num(n)) if n.is_finite() && n.fract() == 0.0 => Ok(()),
        (Some("number"), JsonVal::Num(n)) if n.is_finite() => Ok(()),
        (Some("array"), JsonVal::Arr(items)) => {
            if let Some(item_schema) = schema.get("items") {
                for (index, item) in items.iter().enumerate() {
                    check_against_schema(&format!("{path}[{index}]"), item_schema, item)?;
                }
            }
            Ok(())
        }
        (Some("object"), JsonVal::Obj(fields)) => {
            let empty = BTreeMap::new();
            let properties = schema
                .get("properties")
                .and_then(JsonVal::as_obj)
                .unwrap_or(&empty);
            let inside = |key: &str| {
                if path.is_empty() {
                    key.to_owned()
                } else {
                    format!("{path}.{key}")
                }
            };
            for (key, field) in fields {
                let Some(property) = properties.get(key) else {
                    let known: Vec<&str> = properties.keys().map(String::as_str).collect();
                    return Err(format!(
                        "unknown argument {:?}; the arguments {} are: {}",
                        inside(key),
                        if path.is_empty() {
                            "this tool takes".to_owned()
                        } else {
                            format!("{path} takes")
                        },
                        known.join(", ")
                    ));
                };
                if !matches!(field, JsonVal::Null) {
                    check_against_schema(&inside(key), property, field)?;
                }
            }
            for key in schema
                .get("required")
                .and_then(JsonVal::as_arr)
                .unwrap_or_default()
                .iter()
                .filter_map(JsonVal::as_str)
            {
                if matches!(fields.get(key), None | Some(JsonVal::Null)) {
                    let wanted = properties
                        .get(key)
                        .map_or_else(String::new, |p| format!(" ({})", schema_expectation(p)));
                    return Err(format!(
                        "missing required argument: {}{wanted}",
                        inside(key)
                    ));
                }
            }
            Ok(())
        }
        (Some(_), _) => Err(mismatch()),
        (None, _) => Ok(()),
    }
}

/// An explicitly given runner is the argv to start: a non-empty array of
/// strings whose first word names a program. Anything else is refused, never
/// replaced by the default runner, which may be a paid model.
fn check_runner_argv(path: &str, value: Option<&JsonVal>) -> Result<(), String> {
    let Some(value) = value else {
        return Ok(());
    };
    let words: Option<Vec<&str>> = value
        .as_arr()
        .and_then(|words| words.iter().map(JsonVal::as_str).collect());
    match words {
        Some(words) if words.first().is_some_and(|w| !w.trim().is_empty()) => Ok(()),
        _ => Err(format!(
            "{path} must be a non-empty array of strings (the runner's command line, such as \
             [\"sh\", \"runner.sh\"]), got {}; leave {path} out to use the default runner",
            json_kind(value)
        )),
    }
}

/// What the schema cannot say about inline tasks: a task has a usable, unique
/// name (`depends_on` refers to tasks by name), a prompt with text in it, and
/// a runner that is a real command line when it has one.
fn check_inline_tasks(tasks: &[JsonVal]) -> Result<(), String> {
    let mut seen: Vec<&str> = Vec::new();
    for (index, item) in tasks.iter().enumerate() {
        let Some(task) = item.as_obj() else {
            continue;
        };
        let at = format!("tasks[{index}]");
        let name = task
            .get("name")
            .and_then(JsonVal::as_str)
            .map_or("", str::trim);
        if name.is_empty() {
            return Err(format!("{at}.name must not be empty"));
        }
        let odd = name.contains(|c: char| c.is_control() || "/\\,[]#\"'".contains(c))
            || name.starts_with(['-', '.']);
        if odd {
            return Err(format!(
                "{at}.name {name:?} is not a usable task name: it must not start with '-' or '.' \
                 or contain '/', '\\', quotes, brackets, commas, '#' or control characters"
            ));
        }
        if seen.contains(&name) {
            return Err(format!(
                "{at}.name {name:?} is already the name of an earlier task; task names must be \
                 unique because depends_on refers to tasks by name"
            ));
        }
        seen.push(name);
        let prompt = task.get("prompt").and_then(JsonVal::as_str).unwrap_or("");
        if prompt.trim().is_empty() {
            return Err(format!("{at}.prompt must not be empty"));
        }
        let (meta, _) = crate::dag::parse_task_frontmatter(prompt);
        if let Some(header_name) = meta.name {
            if header_name != name {
                return Err(format!(
                    "{at}.name {name:?} conflicts with prompt frontmatter name {header_name:?}"
                ));
            }
        }
        if task_effort(task.get("effort"))
            .map_err(|e| format!("{at}.{e}"))?
            .is_some()
            && meta.effort.is_some()
        {
            return Err(format!("{at}.effort is also set in the prompt frontmatter"));
        }
        check_runner_argv(&format!("{at}.runner"), task.get("runner"))?;
    }
    Ok(())
}

fn reject_removed_sharding(args: &JsonVal) -> Result<(), String> {
    if args.get("shard_queue").is_some() {
        return Err(
            "shard_queue was removed. Use ordinary scheduling or CLI --gate-lanes".to_owned(),
        );
    }
    Ok(())
}

/// Checks a tool call's arguments against the tool's own `inputSchema` before
/// anything runs, so a wrong type or a misspelt argument is an error that
/// names the tool and the argument instead of being ignored.
fn validate_tool_args(tool: &str, args: &JsonVal) -> Result<(), String> {
    let Some(schema) = tool_schemas().get(tool) else {
        // An unknown tool is reported by the dispatcher.
        return Ok(());
    };
    let checked = (|| {
        if !matches!(args, JsonVal::Obj(_)) {
            return Err(format!(
                "arguments must be a JSON object, got {}",
                json_kind(args)
            ));
        }
        if tool == "swarm_start" {
            reject_removed_sharding(args)?;
        }
        // First, so every bad runner gets the same answer.
        if schema
            .get("properties")
            .is_some_and(|p| p.get("runner").is_some())
        {
            check_runner_argv("runner", args.get("runner"))?;
        }
        check_against_schema("", schema, args)?;
        if matches!(tool, "swarm_start" | "swarm_resume") {
            for key in ["repo", "branch", "run_dir"] {
                if let Some(value) = args.get(key).and_then(JsonVal::as_str) {
                    registry_field(key, value).map_err(|e| e.to_string())?;
                }
            }
        }
        if let Some(tasks) = args.get("tasks").and_then(JsonVal::as_arr) {
            check_inline_tasks(tasks)?;
        }
        Ok(())
    })();
    checked.map_err(|error: String| format!("{tool}: {error}"))
}

/// A value that can be written into frontmatter without changing its meaning.
/// Both `dag.rs` and `plan.rs` treat quotes, brackets, commas and `#` as syntax.
fn frontmatter_value<'a>(field: &str, raw: &'a str) -> Result<&'a str, String> {
    let value = raw.trim();
    if value.is_empty() || value.contains(|c: char| c.is_control() || ",[]#\"'".contains(c)) {
        return Err(format!(
            "invalid {field} {raw:?}: must be non-empty, without newlines, quotes, brackets, commas, or '#'"
        ));
    }
    Ok(value)
}

/// String list helper for inline task metadata keys (`depends_on`, `allow_test_changes`).
fn task_string_list(task: &BTreeMap<String, JsonVal>, key: &str) -> Result<Vec<String>, String> {
    let items = match task.get(key) {
        None | Some(JsonVal::Null) => return Ok(Vec::new()),
        Some(JsonVal::Arr(items)) => items.as_slice(),
        Some(single) => std::slice::from_ref(single),
    };
    items
        .iter()
        .map(|item| {
            let name = item
                .as_str()
                .ok_or_else(|| format!("{key} entries must be strings"))?;
            frontmatter_value(&format!("{key} entry"), name).map(str::to_owned)
        })
        .collect()
}

/// The `depends_on` entries of an inline task: an array of names or one name.
fn task_dependencies(task: &BTreeMap<String, JsonVal>) -> Result<Vec<String>, String> {
    task_string_list(task, "depends_on")
}

/// The frontmatter `runner:` line value, from an argv array or a command line.
fn runner_line(val: &JsonVal) -> Result<Option<String>, String> {
    let line = match val {
        JsonVal::Null => return Ok(None),
        JsonVal::Str(s) => s.trim().to_owned(),
        JsonVal::Arr(words) => {
            let quoted: Option<Vec<String>> = words
                .iter()
                .map(|w| Some(format!("'{}'", w.as_str()?.replace('\'', "'\\''"))))
                .collect();
            quoted.ok_or("runner entries must be strings")?.join(" ")
        }
        _ => return Err("runner must be a string or an array of strings".to_owned()),
    };
    if line.contains(['\n', '\r']) {
        return Err("runner must not contain newlines".to_owned());
    }
    Ok((!line.is_empty()).then_some(line))
}

/// The `accept` field of an inline task: one shell line the coordinator runs in
/// the integration checkout after the test gate. Missing or blank means none.
fn task_accept(task: &BTreeMap<String, JsonVal>, name: &str) -> Result<Option<String>, String> {
    let raw = match task.get("accept") {
        None | Some(JsonVal::Null) => return Ok(None),
        Some(JsonVal::Str(s)) => s.trim(),
        Some(_) => return Err(format!("task {name:?}: accept must be a string")),
    };
    if raw.is_empty() {
        return Ok(None);
    }
    if raw.chars().any(char::is_control) {
        return Err(format!(
            "task {name:?}: invalid accept {raw:?}: must be one shell line without newlines or control characters"
        ));
    }
    Ok(Some(raw.to_owned()))
}

/// The `budget_usd` field of an inline task: a finite, non-negative number.
fn task_budget(task: &BTreeMap<String, JsonVal>, name: &str) -> Result<Option<f64>, String> {
    match task.get("budget_usd") {
        None | Some(JsonVal::Null) => Ok(None),
        Some(JsonVal::Num(n)) if n.is_finite() && *n >= 0.0 => Ok(Some(*n)),
        Some(JsonVal::Num(n)) => Err(format!(
            "task {name:?}: invalid budget_usd {n}: must be a finite, non-negative number"
        )),
        Some(JsonVal::Str(s)) => Err(format!(
            "task {name:?}: invalid budget_usd {s:?}: must be a JSON number"
        )),
        Some(_) => Err(format!("task {name:?}: budget_usd must be a JSON number")),
    }
}

fn task_effort(value: Option<&JsonVal>) -> Result<Option<String>, String> {
    let Some(value) = value else { return Ok(None) };
    let raw = value.as_str().ok_or("effort must be a string")?;
    let effort = raw.trim().to_ascii_lowercase();
    if raw.chars().any(char::is_control)
        || !matches!(effort.as_str(), "low" | "medium" | "high" | "xhigh" | "max")
    {
        return Err(format!(
            "effort must be low, medium, high, xhigh or max, got {raw:?}"
        ));
    }
    Ok(Some(effort))
}

fn task_filename_suffix(name: &str) -> String {
    name.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// Keep plain prompts verbatim unless metadata or dependency resolution needs a header.
fn render_task_file(
    task: &BTreeMap<String, JsonVal>,
    prompt: &str,
    depended_on: &[String],
) -> Result<String, String> {
    let name = task.get("name").and_then(JsonVal::as_str).unwrap_or("task");
    let depends_on = task_dependencies(task)?;
    let allow_test_changes = task_string_list(task, "allow_test_changes")?;
    let model = match task.get("model").and_then(JsonVal::as_str) {
        Some(m) if !m.trim().is_empty() => Some(frontmatter_value("model", m)?),
        _ => None,
    };
    let runner = match task.get("runner") {
        Some(val) => runner_line(val)?,
        None => None,
    };
    let effort = task_effort(task.get("effort"))?;
    let accept = task_accept(task, name)?;
    let budget_usd = task_budget(task, name)?;
    let has_meta = !depends_on.is_empty()
        || !allow_test_changes.is_empty()
        || model.is_some()
        || effort.is_some()
        || runner.is_some()
        || accept.is_some()
        || budget_usd.is_some();
    if !has_meta {
        // Without a header the DAG uses the generated <index>-<suffix> stem
        // as a name, which can shadow another task's declared name.
        let suffix = task_filename_suffix(name);
        let needs_name = depended_on.iter().any(|dep| {
            dep == name.trim()
                || dep.split_once('-').is_some_and(|(index, tail)| {
                    tail == suffix
                        && !index.starts_with('0')
                        && !index.is_empty()
                        && index.bytes().all(|b| b.is_ascii_digit())
                })
        });
        if !needs_name {
            return Ok(prompt.to_owned());
        }
    }

    // Merge into frontmatter the prompt already has, so it is not demoted to body.
    let (existing_meta, body) = crate::dag::parse_task_frontmatter(prompt);
    if effort.is_some() && existing_meta.effort.is_some() {
        return Err(format!(
            "task {name:?}: effort is set in both the prompt frontmatter and the effort field"
        ));
    }
    if accept.is_some() && existing_meta.accept.is_some() {
        return Err(format!(
            "task {name:?}: accept is set in both the prompt frontmatter and the accept field; keep only one"
        ));
    }
    if budget_usd.is_some() && existing_meta.budget_usd.is_some() {
        return Err(format!(
            "task {name:?}: budget_usd is set in both the prompt frontmatter and the budget_usd field; keep only one"
        ));
    }
    let mut block = String::new();
    if body.len() != prompt.len() {
        let head = &prompt[..prompt.len() - body.len()];
        let lines: Vec<&str> = head.trim_end().lines().collect();
        for line in &lines[1..lines.len() - 1] {
            block.push_str(line);
            block.push('\n');
        }
    }
    if existing_meta.name.is_none() {
        block.push_str(&format!("name: {}\n", frontmatter_value("name", name)?));
    }
    if !depends_on.is_empty() {
        block.push_str(&format!("depends_on: [{}]\n", depends_on.join(", ")));
    }
    if !allow_test_changes.is_empty() {
        block.push_str(&format!(
            "allow_test_changes: [{}]\n",
            allow_test_changes.join(", ")
        ));
    }
    if let Some(effort) = effort {
        block.push_str(&format!("effort: {effort}\n"));
    }
    if let Some(model) = model {
        block.push_str(&format!("model: {model}\n"));
    }
    if let Some(runner) = runner {
        block.push_str(&format!("runner: {runner}\n"));
    }
    if let Some(accept) = &accept {
        block.push_str(&format!("accept: {accept}\n"));
    }
    if let Some(budget) = budget_usd {
        block.push_str(&format!("budget_usd: {budget}\n"));
    }
    let rendered = format!("---\n{block}---\n{body}");
    // The reader strips some quote pairs, so check that the command reads back unchanged.
    if let Some(accept) = &accept {
        let read_back = crate::dag::parse_task_frontmatter(&rendered).0.accept;
        if read_back.as_deref() != Some(accept.as_str()) {
            return Err(format!(
                "task {name:?}: accept {accept:?} cannot be written as one frontmatter line (it would read back as {read_back:?}); pass a task file instead"
            ));
        }
    }
    Ok(rendered)
}

/// Turn a `tasks` argument into task file paths, writing inline tasks to `dir`.
fn write_task_files(tasks: &[JsonVal], dir: &Path) -> Result<Vec<String>, String> {
    let mut depended_on = Vec::new();
    // Saved tasks can also refer to inline names, regardless of input order.
    if tasks.iter().any(|item| item.as_obj().is_some()) {
        let saved: Vec<_> = tasks
            .iter()
            .filter_map(JsonVal::as_str)
            .map(str::to_owned)
            .collect();
        for meta in crate::dag::load_task_metas(&saved).map_err(|e| e.to_string())? {
            depended_on.extend(meta.depends_on);
        }
    }
    for task in tasks.iter().filter_map(JsonVal::as_obj) {
        depended_on.extend(task_dependencies(task)?);
        if let Some(prompt) = task.get("prompt").and_then(JsonVal::as_str) {
            let (meta, _) = crate::dag::parse_task_frontmatter(prompt);
            depended_on.extend(meta.depends_on);
        }
    }
    let mut paths = Vec::new();
    for (idx, item) in tasks.iter().enumerate() {
        if let Some(path) = item.as_str() {
            paths.push(path.to_owned());
            continue;
        }
        let Some(task) = item.as_obj() else {
            return Err("each task must be a path string or {name, prompt} object".to_owned());
        };
        let name = task.get("name").and_then(JsonVal::as_str).unwrap_or("task");
        let prompt = task.get("prompt").and_then(JsonVal::as_str).unwrap_or("");
        if prompt.trim().is_empty() {
            return Err(format!("task #{} missing non-empty prompt", idx + 1));
        }
        let safe = task_filename_suffix(name);
        let body = render_task_file(task, prompt, &depended_on)
            .map_err(|e| format!("task #{}: {e}", idx + 1))?;
        let path = dir.join(format!("{}-{safe}.md", idx + 1));
        fs::write(&path, body).map_err(|e| format!("failed to write task file: {e}"))?;
        paths.push(path.display().to_string());
    }
    Ok(paths)
}

/// The `swarm run` flags for `swarm_start`'s optional budget, test, gate cache
/// and trunk sync settings.
fn optional_run_flags(args: &JsonVal) -> Result<Vec<String>, String> {
    let mut flags = Vec::new();
    match args.get("max_cost_usd") {
        None | Some(JsonVal::Null) => {}
        Some(JsonVal::Num(n)) if n.is_finite() && *n > 0.0 => {
            flags.extend(["--max-cost-usd".to_owned(), n.to_string()]);
        }
        Some(_) => return Err("max_cost_usd must be a positive number".to_owned()),
    }
    if args.get("affected_tests").and_then(JsonVal::as_bool) == Some(true) {
        flags.push("--affected-tests".to_owned());
    }
    if args.get("gate_cache").and_then(JsonVal::as_bool) == Some(true) {
        flags.push("--gate-cache".to_owned());
    }
    for (key, flag) in [
        ("gate_cache_dir", "--gate-cache-dir"),
        ("sync_trunk", "--sync-trunk"),
        ("fast_test", "--fast-test"),
        ("publish_policy", "--publish-policy"),
        ("protect", "--protect"),
        ("protect_mode", "--protect-mode"),
        ("gate_wrapper", "--gate-wrapper"),
    ] {
        match args.get(key) {
            None | Some(JsonVal::Null) => {}
            Some(JsonVal::Str(v)) if !v.trim().is_empty() => {
                flags.extend([flag.to_owned(), v.clone()]);
            }
            Some(_) => return Err(format!("{key} must be a non-empty string")),
        }
    }
    for (key, flag) in [
        ("max_builds", "--max-builds"),
        ("max_train_size", "--max-train-size"),
    ] {
        match args.get(key) {
            None | Some(JsonVal::Null) => {}
            Some(JsonVal::Num(n)) if n.is_finite() && *n >= 1.0 && n.fract() == 0.0 => {
                flags.extend([flag.to_owned(), (*n as u64).to_string()]);
            }
            Some(_) => return Err(format!("{key} must be a positive integer")),
        }
    }
    match args.get("disk_floor_gb") {
        None | Some(JsonVal::Null) => {}
        Some(JsonVal::Num(n)) if n.is_finite() && *n > 0.0 => {
            flags.extend(["--disk-floor-gb".to_owned(), n.to_string()]);
        }
        Some(_) => return Err("disk_floor_gb must be a positive number".to_owned()),
    }
    if args.get("train").and_then(JsonVal::as_bool) == Some(true) {
        flags.push("--train".to_owned());
    }
    if args.get("exclusive_gate").and_then(JsonVal::as_bool) == Some(true) {
        flags.push("--exclusive-gate".to_owned());
    }
    if args.get("use_slots").and_then(JsonVal::as_bool) == Some(false)
        || args.get("no_slots").and_then(JsonVal::as_bool) == Some(true)
    {
        flags.push("--no-slots".to_owned());
    }
    if args.get("use_governor").and_then(JsonVal::as_bool) == Some(false)
        || args.get("no_governor").and_then(JsonVal::as_bool) == Some(true)
    {
        flags.push("--no-governor".to_owned());
    }
    if args.get("use_broker").and_then(JsonVal::as_bool) == Some(false)
        || args.get("no_broker").and_then(JsonVal::as_bool) == Some(true)
    {
        flags.push("--no-broker".to_owned());
    }
    match args.get("union_mode") {
        None | Some(JsonVal::Null) => {}
        Some(JsonVal::Str(v)) if v.trim().is_empty() => {}
        Some(JsonVal::Str(v))
            if matches!(v.as_str(), "off" | "all" | "append-only" | "structural") =>
        {
            flags.push(format!("--union={v}"));
        }
        Some(_) => return Err("union_mode must be off, all, append-only or structural".to_owned()),
    }
    match args.get("ssi_mode") {
        None | Some(JsonVal::Null) => {}
        Some(JsonVal::Str(v)) if v.trim().is_empty() => {}
        Some(JsonVal::Str(v)) if matches!(v.as_str(), "off" | "escalate" | "strict") => {
            flags.push(format!("--ssi={v}"));
        }
        Some(_) => return Err("ssi_mode must be off, escalate or strict".to_owned()),
    }
    match args.get("mutation_gate") {
        None | Some(JsonVal::Null) => {}
        Some(JsonVal::Str(v)) if v.trim().is_empty() => {}
        Some(JsonVal::Str(v)) if matches!(v.as_str(), "off" | "report" | "enforce") => {
            flags.extend(["--mutation-gate".to_owned(), v.clone()]);
        }
        Some(_) => return Err("mutation_gate must be off, report or enforce".to_owned()),
    }
    match args.get("mutation_budget") {
        None | Some(JsonVal::Null) => {}
        Some(JsonVal::Num(n)) if n.is_finite() && *n >= 1.0 && n.fract() == 0.0 => {
            flags.extend(["--mutation-budget".to_owned(), (*n as u64).to_string()]);
        }
        Some(_) => return Err("mutation_budget must be a positive integer".to_owned()),
    }
    match args.get("mutation_min_kill") {
        None | Some(JsonVal::Null) => {}
        Some(JsonVal::Num(n)) if n.is_finite() && n.fract() == 0.0 && (0.0..=100.0).contains(n) => {
            flags.extend(["--mutation-min-kill".to_owned(), (*n as u8).to_string()]);
        }
        Some(_) => return Err("mutation_min_kill must be a whole number from 0 to 100".to_owned()),
    }
    match args.get("mutation_timeout_s") {
        None | Some(JsonVal::Null) => {}
        Some(JsonVal::Num(n)) if n.is_finite() && *n >= 1.0 && n.fract() == 0.0 => {
            flags.extend(["--mutation-timeout".to_owned(), (*n as u64).to_string()]);
        }
        Some(_) => return Err("mutation_timeout_s must be a positive integer".to_owned()),
    }
    match args.get("interaction_guard") {
        None | Some(JsonVal::Null) => {}
        Some(JsonVal::Str(v)) if v.trim().is_empty() => {}
        Some(JsonVal::Str(v)) if matches!(v.as_str(), "off" | "report" | "enforce") => {
            flags.push(format!("--interaction-guard={v}"));
        }
        Some(_) => return Err("interaction_guard must be off, report or enforce".to_owned()),
    }
    reject_removed_sharding(args)?;
    match args.get("sandbox") {
        None | Some(JsonVal::Null) => {}
        Some(JsonVal::Str(v)) if v.trim().is_empty() => {}
        Some(JsonVal::Str(v)) if matches!(v.as_str(), "auto" | "on" | "off") => {
            flags.push(format!("--sandbox={v}"));
        }
        Some(_) => return Err("sandbox must be auto, on or off".to_owned()),
    }
    match args.get("sidecars") {
        None | Some(JsonVal::Null) => {}
        Some(JsonVal::Arr(items)) => {
            for item in items {
                let Some(raw) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
                    return Err("sidecars entries must be non-empty strings".to_owned());
                };
                flags.extend(["--sidecar".to_owned(), raw.to_owned()]);
            }
        }
        Some(_) => {
            return Err("sidecars must be an array of <name>:<kind>[:<path>] strings".to_owned())
        }
    }
    if args.get("eager_workers").and_then(JsonVal::as_bool) == Some(true) {
        flags.push("--eager-workers".to_owned());
    }
    if args.get("reuse_landed_baseline").and_then(JsonVal::as_bool) == Some(true) {
        flags.push("--reuse-landed-baseline".to_owned());
    }
    if args.get("restore_failed_edits").and_then(JsonVal::as_bool) == Some(true) {
        flags.push("--restore-failed-edits".to_owned());
    }
    Ok(flags)
}

/// An optional `swarm_start` count or timeout: a whole number of at least 1.
/// `swarm run` refuses 0, and a fraction or a string is not silently dropped.
fn positive_int_arg(args: &JsonVal, key: &str) -> Result<Option<u64>, String> {
    match args.get(key) {
        None | Some(JsonVal::Null) => Ok(None),
        Some(JsonVal::Num(n)) if n.is_finite() && *n >= 1.0 && n.fract() == 0.0 => {
            Ok(Some(*n as u64))
        }
        Some(JsonVal::Num(n)) => Err(format!(
            "{key} must be a whole number of at least 1, got {n}"
        )),
        Some(_) => Err(format!(
            "{key} must be a whole number of at least 1, not a string or other value"
        )),
    }
}

/// An optional shell command argument (`final_check`, `post_merge`). Clients
/// often send `""` for a field they mean to leave out, so a blank value counts
/// as absent instead of reaching `swarm run`, which refuses an empty command.
fn optional_command_arg<'a>(args: &'a JsonVal, key: &str) -> Result<Option<&'a str>, String> {
    match args.get(key) {
        None | Some(JsonVal::Null) => Ok(None),
        Some(JsonVal::Str(text)) => Ok(Some(text.as_str()).filter(|t| !t.trim().is_empty())),
        Some(_) => Err(format!("{key} must be a string holding a shell command")),
    }
}

/// Worker timeout `swarm_start` applies when the caller gives none.
/// `swarm run` has no default of its own, so without one a hung runner is
/// never killed. A calibrated repository gets a longer bound that scales with
/// its gate timeout.
fn default_worker_timeout_secs(repo_cfg: Option<&SwarmConfig>) -> u64 {
    match repo_cfg {
        None => 360,
        Some(cfg) => cfg.gate.timeout_s.saturating_mul(4).max(1800),
    }
}

/// Validates `swarm_start`'s profile, limits, timeouts, hooks and test
/// protection settings and returns the `swarm run` flags for them. Everything
/// `swarm run` would refuse here is refused first, naming the argument: the
/// run starts in the background, so its own usage error would only reach a log.
fn start_run_flags(args: &JsonVal, repo_cfg: Option<&SwarmConfig>) -> Result<Vec<String>, String> {
    let mut flags: Vec<String> = Vec::new();
    let profile = match args.get("profile") {
        None | Some(JsonVal::Null) => None,
        Some(JsonVal::Str(name)) if name.trim().is_empty() => None,
        Some(JsonVal::Str(name))
            if matches!(name.as_str(), "fast" | "safe" | "strict" | "proof") =>
        {
            Some(name.as_str())
        }
        Some(JsonVal::Str(name)) => {
            return Err(format!(
                "profile must be fast, safe, strict or proof, got {name:?}"
            ))
        }
        Some(_) => return Err("profile must be fast, safe, strict or proof".to_owned()),
    };
    let profile = profile.or(if repo_cfg.is_none() {
        Some("fast")
    } else {
        None
    });
    if let Some(name) = profile {
        flags.extend(["--profile".to_owned(), name.to_owned()]);
    }
    // A mode other than identity only acts on protected paths, which come
    // from `protect` or from the safe, strict and proof profiles.
    let protect_mode = args.get("protect_mode").and_then(JsonVal::as_str);
    let has_protect = args
        .get("protect")
        .and_then(JsonVal::as_str)
        .is_some_and(|p| !p.trim().is_empty());
    if let Some(mode) = protect_mode.filter(|m| !m.trim().is_empty() && *m != "identity") {
        if !has_protect && !matches!(profile, Some("safe" | "strict" | "proof")) {
            return Err(format!(
                "protect_mode {mode:?} needs protect (the paths to guard, such as \"tests\") \
                 or profile safe, strict or proof; without one nothing is protected"
            ));
        }
    }
    let timeout =
        positive_int_arg(args, "timeout")?.unwrap_or_else(|| default_worker_timeout_secs(repo_cfg));
    flags.extend(["--timeout".to_owned(), timeout.to_string()]);
    // With swarm.toml, `swarm run` takes the test timeout from [gate] timeout_s.
    let test_timeout =
        positive_int_arg(args, "test_timeout")?.or(repo_cfg.is_none().then_some(240));
    if let Some(seconds) = test_timeout {
        flags.extend(["--test-timeout".to_owned(), seconds.to_string()]);
    }
    if let Some(jobs) = positive_int_arg(args, "jobs")? {
        flags.extend(["--jobs".to_owned(), jobs.to_string()]);
    }
    for (key, flag) in [
        ("final_check", "--final-check"),
        ("post_merge", "--post-merge"),
    ] {
        if let Some(command) = optional_command_arg(args, key)? {
            flags.extend([flag.to_owned(), command.to_owned()]);
        }
    }
    Ok(flags)
}

/// The first words of the `swarm run` command line `swarm_start` builds. A
/// test command the caller gave is passed as `--test <cmd>`, so no later word
/// can be mistaken for it; without one `swarm run` reads `[gate] full_cmd`
/// from swarm.toml itself.
fn run_command_head(
    repo: &str,
    branch: &str,
    run_dir: &Path,
    test_cmd: Option<&str>,
) -> Vec<String> {
    let mut words = vec![
        "run".to_owned(),
        repo.to_owned(),
        branch.to_owned(),
        run_dir.to_string_lossy().into_owned(),
    ];
    if let Some(command) = test_cmd {
        words.extend(["--test".to_owned(), command.to_owned()]);
    }
    words
}

/// What `swarm run` checks before it registers a run, made here first so a
/// refusal is the tool's answer whatever the machine's load: the repository,
/// branch name and run directory, a `post_merge` hook that no merge would
/// ever run, and automatic integration into the run's own branch.
fn check_start_request(
    repo: &str,
    test: &str,
    branch: &str,
    run_dir: &Path,
    args: &JsonVal,
) -> Result<(), String> {
    crate::run::check_run_request(Path::new(repo), branch, run_dir).map_err(|e| e.to_string())?;
    let merge_request = args.get("auto_merge").and_then(JsonVal::as_bool);
    let auto_main =
        merge_request != Some(false) && crate::lifecycle::auto_merge_main_enabled(Path::new(repo));
    if optional_command_arg(args, "post_merge")?.is_some()
        && !(auto_main || merge_request == Some(true))
    {
        return Err(
            "post_merge needs auto_merge: true (or git config swarm.autoMergeMain true): \
             without a merge the hook never runs"
                .to_owned(),
        );
    }
    if auto_main || merge_request == Some(true) {
        crate::lifecycle::check_merge_destination(Path::new(repo), branch)
            .map_err(|e| e.to_string())?;
        crate::lifecycle::require_independent_check(
            optional_command_arg(args, "final_check")?,
            test,
        )
        .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// What `swarm resume` checks before it starts a worker: a `post_merge` hook
/// needs a resume that merges. Blank hooks count as absent.
fn check_resume_request(run_dir: &Path, repo: &Path, args: &JsonVal) -> Result<(), String> {
    crate::lifecycle::check_resume_compatibility(run_dir).map_err(|e| e.to_string())?;
    let given = optional_command_arg(args, "final_check")?;
    let merge_request = args.get("auto_merge").and_then(JsonVal::as_bool);
    let auto_main = merge_request != Some(false)
        && load_manifest_extra(run_dir, "auto_merge_main").is_some()
        && crate::lifecycle::auto_merge_main_enabled(repo);
    if optional_command_arg(args, "post_merge")?.is_some()
        && !(auto_main || merge_request == Some(true))
    {
        return Err(
            "post_merge needs auto_merge: true (or a run that merges through git config \
             swarm.autoMergeMain true): without a merge the hook never runs"
                .to_owned(),
        );
    }
    if auto_main || merge_request == Some(true) {
        let manifest = load_run_manifest(run_dir).map_err(|e| e.to_string())?;
        let saved = if given.is_none() {
            crate::lifecycle::saved_final_check(run_dir, true).map_err(|e| e.to_string())?
        } else {
            None
        };
        crate::lifecycle::require_independent_check(given.or(saved.as_deref()), &manifest.test)
            .map_err(|e| e.to_string())?;
        crate::lifecycle::check_merge_destination(repo, &format!("{}-resume", manifest.branch))
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Waits briefly for a background `swarm` child and returns its status if it
/// has already failed. Best effort only: the refusals that matter are made
/// in-process before the child starts.
fn early_failure(child: &mut std::process::Child) -> Option<std::process::ExitStatus> {
    for _ in 0..15 {
        match child.try_wait() {
            Ok(Some(status)) => return Some(status).filter(|status| !status.success()),
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(_) => return None,
        }
    }
    None
}

/// A rollback error for an MCP caller: the library names the command-line
/// flag, and a tool caller sets a parameter instead.
fn rollback_error_for_mcp(error: &str) -> String {
    error.replace(
        "run `swarm rollback` with --discard-later-commits",
        "call swarm_rollback again with discard_later_commits set to true",
    )
}

/// The last lines of a run log, for an error reply.
fn log_tail(path: &Path, lines: usize) -> String {
    let text = fs::read(path)
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .unwrap_or_default();
    let all: Vec<&str> = text.lines().collect();
    all[all.len().saturating_sub(lines)..].join("\n")
}

/// Why a run stopped before it wrote a summary, read from the log the server
/// keeps for each run it starts (`<data-dir>/logs/<run-id>.log`).
struct EarlyExit {
    /// The `baseline failed: ...` line, or the last lines of the log.
    reason: String,
    /// The test command failed on the starting commit, so no task ever ran.
    baseline: bool,
    log: PathBuf,
}

impl EarlyExit {
    /// One line for a list: the reason without the advice that follows it.
    fn short(&self) -> String {
        let line = self.reason.lines().next().unwrap_or("");
        let line = line.split(" before any task ran").next().unwrap_or(line);
        let mut short: String = line.chars().take(200).collect();
        if short.len() < line.len() {
            short.push_str("...");
        }
        short
    }
}

fn early_exit(config: &McpConfig, runs: &[TrackedRun], run_dir: &str) -> Option<EarlyExit> {
    let wanted = fs::canonicalize(run_dir).ok();
    let run = runs.iter().find(|run| {
        run.run_dir == run_dir
            || (wanted.is_some() && fs::canonicalize(&run.run_dir).ok() == wanted)
    })?;
    // Run ids are made by this server; anything else names no log of ours.
    if run.run_id.is_empty() || run.run_id.contains(['/', '\\']) || run.run_id.starts_with('.') {
        return None;
    }
    let log = config
        .data_dir
        .join("logs")
        .join(format!("{}.log", run.run_id));
    let tail = log_tail(&log, 40);
    let baseline = tail
        .lines()
        .rev()
        .find_map(|line| line.find("baseline failed").map(|at| line[at..].to_owned()));
    let reason = match &baseline {
        Some(line) => line.clone(),
        None => {
            let lines: Vec<&str> = tail.lines().filter(|l| !l.trim().is_empty()).collect();
            lines[lines.len().saturating_sub(5)..].join("\n")
        }
    };
    if reason.trim().is_empty() {
        return None;
    }
    Some(EarlyExit {
        reason,
        baseline: baseline.is_some(),
        log,
    })
}

/// The status sentence for a run that is not running and has no summary.
fn exited_run_text(
    config: &McpConfig,
    runs: &[TrackedRun],
    chosen: &str,
    exit_raw: Option<&str>,
) -> String {
    let code = exit_raw.map(|raw| raw.strip_prefix("status=").unwrap_or(raw));
    let how = code.map_or_else(String::new, |code| format!(" ({code})"));
    match early_exit(config, runs, chosen) {
        Some(early) if early.baseline => format!(
            "Run {chosen} never started{how}: the baseline failed, so no task ran and nothing was published.\n{}\nThere is nothing to resume. Fix the test command or the starting commit, then call swarm_start again.\nRun log: {}",
            early.reason,
            early.log.display()
        ),
        Some(early) => format!(
            "Run {chosen} exited early{how} before publishing. Last lines of its log:\n{}\nRun log: {}",
            early.reason,
            early.log.display()
        ),
        None if code.is_some() => format!(
            "Run {chosen} exited early{how} before publishing; its output is in the run log under {}.",
            config.data_dir.join("logs").display()
        ),
        None => format!("Run {chosen} is initializing or exited without summary.json."),
    }
}

/// The status sentence for a finished run: where the work is, how many tasks
/// landed, and what to call for the ones that did not.
fn finished_run_text(chosen: &str, location: &str, summary_raw: &str, can_resume: bool) -> String {
    let summary = parse_json(summary_raw).ok();
    let count = |key: &str| {
        summary
            .as_ref()
            .and_then(|s| s.get(key))
            .and_then(JsonVal::as_u64)
            .unwrap_or(0)
    };
    let flag = |key: &str| {
        summary
            .as_ref()
            .and_then(|s| s.get(key))
            .and_then(JsonVal::as_bool)
            == Some(true)
    };
    let run_path = Path::new(chosen);
    let tasks = load_run_manifest(run_path).ok().and_then(|manifest| {
        let pending = pending_tasks_for_resume(run_path, &manifest).ok()?;
        Some((pending.len(), manifest.tasks.len().max(pending.len())))
    });
    let mut text = format!("Run {chosen} (finished)");
    if !location.trim().is_empty() {
        text.push_str(&format!(" {}", location.trim()));
    }
    let pending = match tasks {
        Some((0, total)) => {
            text.push_str(&format!(" All {total} task(s) are complete."));
            0
        }
        Some((pending, total)) => {
            text.push_str(&format!(
                " PARTIAL: {} of {total} task(s) are complete; {pending} did not land.",
                total - pending
            ));
            pending
        }
        None => 0,
    };
    if flag("interrupted") {
        text.push_str(" The run was interrupted.");
    }
    if flag("budget_exceeded") {
        text.push_str(" The cost budget was exceeded.");
    }
    if can_resume {
        text.push_str(&format!(
            " Call swarm_resume with run_dir {chosen} to retry the {} that did not land.",
            if pending == 1 { "task" } else { "tasks" }
        ));
    }
    if summary.is_some() {
        text.push_str(&format!(
            "\nCounts: landed={} submitted={} rejected={} conflicts={}",
            count("landed"),
            count("submitted"),
            count("rejected"),
            count("conflicts")
        ));
        let ssi_hazards = count("ssi_hazards");
        let structural_merges = count("structural_merges");
        let monotone_landings = count("monotone_landings");
        if ssi_hazards > 0 || structural_merges > 0 || monotone_landings > 0 {
            let mut sem_parts = Vec::new();
            if ssi_hazards > 0 {
                sem_parts.push(format!("ssi_hazards={ssi_hazards}"));
            }
            if structural_merges > 0 {
                sem_parts.push(format!("structural_merges={structural_merges}"));
            }
            if monotone_landings > 0 {
                sem_parts.push(format!("monotone_landings={monotone_landings}"));
            }
            text.push_str(&format!("\nSemantic: {}", sem_parts.join(" ")));
        }
    }
    if let Some(proof) = crate::mutation::load_proof_certificate(run_path) {
        text.push_str(&format!(
            "\nMutation proof: {}% kill rate ({} killed, {} survived, {} timed_out, {} uncompiled)",
            proof.kill_rate_pct, proof.killed, proof.survived, proof.timed_out, proof.uncompiled
        ));
    }
    text
}

// Worktrees and subdirectories can name the same set of local refs.
fn is_goal_branch(config: &McpConfig, repo: &Path, branch: &str) -> bool {
    fn common_dir(repo: &Path) -> io::Result<PathBuf> {
        repo.join(git(repo, &["rev-parse", "--git-common-dir"])?)
            .canonicalize()
    }
    fn short(branch: &str) -> &str {
        branch.strip_prefix("refs/heads/").unwrap_or(branch)
    }
    load_tracked_runs(&config.data_dir).iter().any(|run| {
        let dir = Path::new(&run.run_dir);
        if short(&run.branch) != short(branch) || load_manifest_extra(dir, "goal_session").is_none()
        {
            return false;
        }
        let recorded = load_run_manifest(dir).map_or_else(|_| PathBuf::from(&run.repo), |m| m.repo);
        common_dir(repo)
            .is_ok_and(|git_dir| common_dir(&recorded).is_ok_and(|other| git_dir == other))
    })
}

/// What `swarm_merge` checks itself, so the answer names what is wrong
/// instead of quoting a failed git command: the repository, the branch to
/// merge, and the branch it would be merged into. Returns that target branch.
fn check_merge_request(tool: &str, repo: &str, branch: &str) -> Result<String, String> {
    let repo_path = Path::new(repo);
    if repo.trim().is_empty() {
        return Err(format!("{tool}: missing required argument: repo"));
    }
    if branch.trim().is_empty() {
        return Err(format!("{tool}: missing required argument: branch"));
    }
    if !repo_path.is_dir() {
        return Err(format!(
            "{tool}: repo {repo:?} is not a directory; nothing was merged"
        ));
    }
    if git(repo_path, &["rev-parse", "--git-dir"]).is_err() {
        return Err(format!(
            "{tool}: {repo} is not a Git repository; nothing was merged"
        ));
    }
    let short = branch.strip_prefix("refs/heads/").unwrap_or(branch);
    let exists = git(
        repo_path,
        &[
            "show-ref",
            "--verify",
            "--quiet",
            &format!("refs/heads/{short}"),
        ],
    )
    .is_ok();
    if !exists {
        return Err(format!(
            "{tool}: branch '{short}' does not exist in {repo}; nothing was merged. It may have been merged already (a merge removes the integration branch), or its run is still running or published nothing: check swarm_status"
        ));
    }
    let target = git(repo_path, &["symbolic-ref", "--quiet", "--short", "HEAD"]).map_err(|_| {
        format!(
            "{tool}: {repo} has no branch checked out (detached HEAD), so there is nothing to merge '{short}' into; check out the target branch first. Nothing was merged"
        )
    })?;
    if target == short {
        return Err(format!(
            "{tool}: cannot merge branch '{short}' into itself: it is the branch checked out in {repo}. Check out the branch to merge into (for example main) and call {tool} again; nothing was merged"
        ));
    }
    Ok(target)
}

fn swarm_plan(args: &JsonVal) -> ToolReply {
    let repo = match required_str(args, "repo") {
        Ok(v) => v,
        Err(reply) => return reply,
    };
    let Some(tasks) = args
        .get("tasks")
        .and_then(JsonVal::as_arr)
        .filter(|t| !t.is_empty())
    else {
        return tool_error("missing required argument: tasks (non-empty array)");
    };
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let dir = std::env::temp_dir().join(format!("swarm-mcp-plan-{}-{nanos}", std::process::id()));
    if let Err(e) = fs::create_dir(&dir) {
        return tool_error(format!("failed to create tasks dir: {e}"));
    }
    let report = write_task_files(tasks, &dir).and_then(|paths| {
        crate::plan::analyze_plan(Path::new(repo), &paths).map_err(|e| e.to_string())
    });
    let _ = fs::remove_dir_all(&dir);
    match report {
        Ok(report) => (
            false,
            crate::plan::format_plan_text(&report),
            crate::plan::format_plan_json(&report),
        ),
        Err(e) => tool_error(format!("swarm_plan failed: {e}")),
    }
}

fn swarm_pr(config: &McpConfig, args: &JsonVal) -> ToolReply {
    let run_dir = match required_str(args, "run_dir") {
        Ok(v) => v,
        Err(reply) => return reply,
    };
    // A report made while workers are still landing is not the final one.
    let wanted = fs::canonicalize(run_dir).ok();
    let pid = load_tracked_runs(&config.data_dir)
        .iter()
        .find(|run| {
            run.run_dir == run_dir
                || (wanted.is_some() && fs::canonicalize(&run.run_dir).ok() == wanted)
        })
        .map_or(0, |run| run.pid);
    let running = crate::activity::live(Path::new(run_dir), pid);
    if running && args.get("open").and_then(JsonVal::as_bool) == Some(true) {
        return tool_error(format!(
            "swarm_pr: run {run_dir} is still running, so no pull request was opened; wait until swarm_status reports it finished, then call swarm_pr again"
        ));
    }
    let text_arg = |key: &str| {
        args.get(key)
            .and_then(JsonVal::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(str::to_owned)
    };
    let flag = |key: &str| args.get(key).and_then(JsonVal::as_bool) == Some(true);
    let opts = crate::pr::PrOptions {
        title: text_arg("title"),
        base_branch: text_arg("base"),
        draft: flag("draft"),
        push: flag("push"),
    };
    let report = match crate::pr::build_pr_report(Path::new(run_dir), &opts) {
        Ok(r) => r,
        Err(e) => return tool_error(format!("swarm_pr failed: {e}")),
    };
    let url = if flag("open") {
        match crate::pr::open_github_pr(&report, &opts) {
            Ok(url) => Some(url),
            Err(e) => return tool_error(format!("swarm_pr failed to open pull request: {e}")),
        }
    } else {
        None
    };
    let quoted = |s: Option<&str>| {
        s.map_or_else(|| "null".to_owned(), |s| format!("\"{}\"", json_escape(s)))
    };
    let structured = format!(
        "{{\"running\":{running},\"title\":{},\"branch\":{},\"base\":{},\"goal_verdict\":{},\"status\":{},\"landed\":{},\"submitted\":{},\"total_cost_usd\":{},\"rollback_ref\":{},\"opened\":{},\"pr_url\":{},\"body\":{}}}",
        quoted(Some(&report.title)),
        quoted(Some(&report.branch)),
        quoted(Some(&report.base)),
        quoted(Some(report.goal_verdict)),
        report.status.as_ref().map_or_else(|| "null".to_owned(), JsonVal::to_json_string),
        report.landed,
        report.submitted,
        crate::cost::json_cost(report.total_cost_usd),
        quoted(report.rollback_ref.as_deref()),
        url.is_some(),
        quoted(url.as_deref()),
        quoted(Some(&report.body)),
    );
    let text = match &url {
        Some(url) => format!("Opened pull request: {url}\n\n{}", report.body),
        None if running => format!(
            "Run {run_dir} is still RUNNING: this report is incomplete and has no final publication yet. Call swarm_pr again once swarm_status reports the run finished.\n\n{}",
            report.body
        ),
        None => report.body,
    };
    (false, text, structured)
}

fn app_block_diff(args: &JsonVal) -> ToolReply {
    let (repo, commit) = match (required_str(args, "repo"), required_str(args, "commit")) {
        (Ok(repo), Ok(commit)) => (repo, commit),
        (Err(reply), _) | (_, Err(reply)) => return reply,
    };
    let run_dir = args
        .get("run_dir")
        .and_then(JsonVal::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(Path::new);
    match crate::control::read_block_diff(Path::new(repo), run_dir, commit, MAX_DIFF_BYTES) {
        Ok(diff) => {
            let structured = format!(
                "{{\"commit\":\"{}\",\"diff\":\"{}\"}}",
                json_escape(commit),
                json_escape(&diff)
            );
            (false, diff, structured)
        }
        Err(e) => tool_error(e.to_string()),
    }
}

/// Tasks `swarm_goal` asks the planner for when `max_tasks` is omitted.
const DEFAULT_GOAL_TASKS: u64 = 6;
const GOAL_PLANNER_TIMEOUT: Duration = Duration::from_secs(180);

fn swarm_goal(config: &McpConfig, args: &JsonVal) -> ToolReply {
    let (repo, goal) = match (required_str(args, "repo"), required_str(args, "goal")) {
        (Ok(repo), Ok(goal)) => (repo, goal),
        (Err(reply), _) | (_, Err(reply)) => return reply,
    };
    let max_tasks = match args.get("max_tasks") {
        None | Some(JsonVal::Null) => DEFAULT_GOAL_TASKS,
        Some(val) => match val.as_u64() {
            Some(n) if n >= 1 => n,
            _ => return tool_error("max_tasks must be a positive integer"),
        },
    };
    let auto_route = args
        .get("auto_route")
        .and_then(JsonVal::as_bool)
        .unwrap_or(false)
        || SwarmConfig::load_for_repo(Path::new(repo))
            .ok()
            .flatten()
            .is_some_and(|c| c.profile.static_routing);
    let contract_first = args
        .get("contract_first")
        .and_then(JsonVal::as_bool)
        .unwrap_or(false);
    let model = args
        .get("model")
        .and_then(JsonVal::as_str)
        .filter(|s| !s.trim().is_empty());
    let mut deferred_runner_err: Option<ToolReply> = None;
    let runner = match args.get("runner") {
        None if max_tasks == 1 => Vec::new(),
        None => match default_runner_for_mcp(repo, model) {
            Ok(runner) => runner,
            Err(reply) if auto_route => {
                deferred_runner_err = Some(reply);
                Vec::new()
            }
            Err(reply) => return reply,
        },
        Some(val) => {
            let words: Option<Vec<String>> = val.as_arr().and_then(|words| {
                words
                    .iter()
                    .map(|w| w.as_str().map(str::to_owned))
                    .collect()
            });
            match words {
                Some(words) if !words.is_empty() => words,
                _ => return tool_error("runner must be a non-empty array of strings"),
            }
        }
    };
    let out_dir = args
        .get("out_dir")
        .and_then(JsonVal::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let stamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos());
            config.data_dir.join("goals").join(format!("goal-{stamp}"))
        });
    match crate::goal::slice_goal_with_options(
        Path::new(repo),
        goal,
        &runner,
        &out_dir,
        usize::try_from(max_tasks).unwrap_or(usize::MAX),
        GOAL_PLANNER_TIMEOUT,
        &RunContext::isolated(true),
        crate::goal::GoalSliceOptions {
            model,
            auto_route,
            contract_first,
        },
    ) {
        Ok(plan) => (
            false,
            crate::goal::format_goal_plan_text(&plan),
            crate::goal::format_goal_plan_json(&plan),
        ),
        Err(e) => {
            if let Some(reply) =
                deferred_runner_err.filter(|_| e.to_string().contains("planner command is empty"))
            {
                return reply;
            }
            tool_error(format!("swarm_goal failed: {e}"))
        }
    }
}

fn swarm_verify(args: &JsonVal) -> ToolReply {
    let repo = match required_str(args, "repo") {
        Ok(v) => v,
        Err(reply) => return reply,
    };
    let repo_path = Path::new(repo);
    if !repo_path.is_dir() {
        return tool_error(format!("swarm_verify: repo {repo:?} is not a directory"));
    }

    let range = match args.get("range") {
        None | Some(JsonVal::Null) => None,
        Some(JsonVal::Str(raw)) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                None
            } else {
                if trimmed.contains("...") {
                    return tool_error(format!(
                        "swarm_verify: range must be \"base..head\" (not triple-dot), got {raw:?}"
                    ));
                }
                let Some((base, head)) = trimmed.split_once("..") else {
                    return tool_error(format!(
                        "swarm_verify: range must be \"base..head\", got {raw:?}"
                    ));
                };
                if base.is_empty()
                    || head.is_empty()
                    || head.contains("..")
                    || base.ends_with('.')
                    || head.starts_with('.')
                    || base.starts_with('-')
                    || head.starts_with('-')
                {
                    return tool_error(format!(
                        "swarm_verify: range must be \"base..head\" with valid revisions, got {raw:?}"
                    ));
                }
                Some((base.to_owned(), head.to_owned()))
            }
        }
        Some(_) => return tool_error("swarm_verify: range must be a string \"base..head\""),
    };

    let run_dir = args
        .get("run_dir")
        .and_then(JsonVal::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(Path::new);

    let test_cmd = match optional_command_arg(args, "test_cmd") {
        Ok(v) => v,
        Err(e) => return tool_error(format!("swarm_verify: {e}")),
    };

    let mutation_budget = match positive_int_arg(args, "mutation_budget") {
        Ok(v) => v.map(|n| usize::try_from(n).unwrap_or(usize::MAX)),
        Err(e) => return tool_error(format!("swarm_verify: {e}")),
    };

    let min_kill_pct = match args.get("min_kill_pct") {
        None | Some(JsonVal::Null) => None,
        Some(JsonVal::Num(n)) if n.is_finite() && n.fract() == 0.0 && (0.0..=100.0).contains(n) => {
            Some(*n as u8)
        }
        Some(other) => {
            return tool_error(format!(
                "swarm_verify: min_kill_pct must be a whole number from 0 to 100, got {}",
                json_kind(other)
            ))
        }
    };

    let mutation_timeout_s = match positive_int_arg(args, "mutation_timeout_s") {
        Ok(v) => v,
        Err(e) => return tool_error(format!("swarm_verify: {e}")),
    };

    let compare = match args.get("compare") {
        None | Some(JsonVal::Null) => None,
        Some(JsonVal::Arr(items)) => {
            if items.len() != 2 {
                return tool_error(format!(
                    "swarm_verify: compare must be an array of exactly 2 non-empty strings [ref_a, ref_b], got {} element(s)",
                    items.len()
                ));
            }
            let Some(ref_a) = items[0].as_str().map(str::trim).filter(|s| !s.is_empty()) else {
                return tool_error("swarm_verify: compare[0] must be a non-empty revision string");
            };
            let Some(ref_b) = items[1].as_str().map(str::trim).filter(|s| !s.is_empty()) else {
                return tool_error("swarm_verify: compare[1] must be a non-empty revision string");
            };
            if ref_a.starts_with('-') || ref_b.starts_with('-') {
                return tool_error("swarm_verify: compare revisions must not start with '-'");
            }
            Some((ref_a.to_owned(), ref_b.to_owned()))
        }
        Some(_) => return tool_error(
            "swarm_verify: compare must be an array of exactly 2 non-empty strings [ref_a, ref_b]",
        ),
    };

    let probe_cmd = match optional_command_arg(args, "probe_cmd") {
        Ok(v) => v,
        Err(e) => return tool_error(format!("swarm_verify: {e}")),
    };

    let probe_inputs: Option<Vec<String>> = match args.get("probe_inputs") {
        None | Some(JsonVal::Null) => None,
        Some(JsonVal::Arr(items)) => {
            let mut out = Vec::with_capacity(items.len());
            for (idx, item) in items.iter().enumerate() {
                match item.as_str() {
                    Some(s) => out.push(s.to_owned()),
                    None => {
                        return tool_error(format!(
                            "swarm_verify: probe_inputs[{idx}] must be a string"
                        ))
                    }
                }
            }
            Some(out)
        }
        Some(_) => return tool_error("swarm_verify: probe_inputs must be an array of strings"),
    };

    let repo_cfg = match SwarmConfig::load_for_repo(repo_path) {
        Ok(cfg) => cfg,
        Err(e) => return tool_error(format!("swarm_verify: cannot load config for {repo}: {e}")),
    };

    if let Some((ref_a, ref_b)) = compare {
        let Some(probe) = probe_cmd else {
            return tool_error("swarm_verify: compare requires probe_cmd");
        };
        if range.is_some()
            || run_dir.is_some()
            || test_cmd.is_some()
            || mutation_budget.is_some()
            || min_kill_pct.is_some()
            || mutation_timeout_s.is_some()
        {
            return tool_error(
                "swarm_verify: compare cannot be combined with range, run_dir, test_cmd, mutation_budget, min_kill_pct or mutation_timeout_s",
            );
        }
        let ctx = RunContext::isolated(true);
        ctx.set_gate_wrapper(repo_cfg.as_ref().and_then(|c| c.gate.wrapper.as_deref()));
        let inputs = probe_inputs.unwrap_or_default();
        return match crate::mutation::compare_candidates(
            repo_path,
            &ref_a,
            &ref_b,
            probe,
            &inputs,
            crate::mutation::MutationConfig::default().per_mutant_timeout,
            &ctx,
        ) {
            Ok(report) => (false, report.render(), report.to_json()),
            Err(e) => tool_error(format!("swarm_verify failed: {e}")),
        };
    }

    if probe_cmd.is_some() || probe_inputs.is_some() {
        return tool_error("swarm_verify: probe_cmd and probe_inputs require compare");
    }
    if range.is_some() && run_dir.is_some() {
        return tool_error("swarm_verify: range cannot be combined with run_dir");
    }

    let cfg_full_cmd = repo_cfg
        .as_ref()
        .and_then(|c| c.gate.full_cmd.as_deref())
        .filter(|s| !s.trim().is_empty());

    let (git_source, base, head, resolved_test, run_wrapper) = if let Some(dir) = run_dir {
        let manifest = match load_run_manifest(dir) {
            Ok(m) => m,
            Err(e) => return tool_error(format!("swarm_verify: cannot read run_dir: {e}")),
        };
        if manifest.base.trim().is_empty() {
            return tool_error(format!(
                "swarm_verify: run_dir {} does not record a base commit",
                dir.display()
            ));
        }
        let head = match verified_resume_base(dir, &manifest) {
            Ok(h) => h,
            Err(e) => {
                return tool_error(format!(
                    "swarm_verify: cannot resolve verified tip for run_dir: {e}"
                ))
            }
        };
        let in_repo = git(repo_path, &["cat-file", "-t", &head]).is_ok()
            && git(repo_path, &["cat-file", "-t", &manifest.base]).is_ok();
        let source = if !in_repo && dir.join("objects.git").is_dir() {
            dir.join("objects.git")
        } else {
            repo_path.to_path_buf()
        };
        let run_test = (!manifest.test.trim().is_empty()).then_some(manifest.test.as_str());
        let Some(resolved) = test_cmd.or(run_test).or(cfg_full_cmd) else {
            return tool_error(
                "swarm_verify: missing test_cmd (pass test_cmd, use run_dir with a saved test command, or set [gate] full_cmd in swarm.toml)",
            );
        };
        let saved_wrapper = load_run_flags(dir).and_then(|f| f.gate_wrapper);
        (
            source,
            manifest.base,
            head,
            resolved.to_owned(),
            saved_wrapper,
        )
    } else {
        let Some(resolved) = test_cmd.or(cfg_full_cmd) else {
            return tool_error(
                "swarm_verify: missing test_cmd (pass test_cmd, provide run_dir, or set [gate] full_cmd in swarm.toml)",
            );
        };
        let (base, head) = range.unwrap_or_else(|| ("HEAD~1".to_owned(), "HEAD".to_owned()));
        (
            repo_path.to_path_buf(),
            base,
            head,
            resolved.to_owned(),
            None,
        )
    };

    let ctx = RunContext::isolated(true);
    ctx.set_gate_wrapper(
        run_wrapper
            .as_deref()
            .or_else(|| repo_cfg.as_ref().and_then(|c| c.gate.wrapper.as_deref())),
    );
    let defaults = crate::mutation::MutationConfig::default();
    let cfg_budget = repo_cfg.as_ref().map(|c| c.protect.mutation_budget);
    let cfg_min_kill = repo_cfg.as_ref().map(|c| c.protect.mutation_min_kill);
    let per_mutant_timeout = crate::mutation::resolve_mutation_timeout(
        mutation_timeout_s,
        repo_cfg.as_ref(),
        None,
        None,
    );
    let mut_cfg = crate::mutation::MutationConfig {
        mode: crate::mutation::MutationMode::Enforce,
        budget: mutation_budget.or(cfg_budget).unwrap_or(defaults.budget),
        min_kill_pct: min_kill_pct
            .or(cfg_min_kill)
            .unwrap_or(defaults.min_kill_pct),
        per_mutant_timeout,
    };
    let delegated = if test_cmd.is_none() {
        repo_cfg
            .as_ref()
            .and_then(|c| crate::mutation::delegated_from_config(c, &resolved_test))
    } else {
        None
    };
    let full_timeout = repo_cfg
        .as_ref()
        .map(|c| Duration::from_secs(c.gate.timeout_s).max(per_mutant_timeout));
    let mut_env = crate::mutation::MutationEnv {
        extra_env: None,
        delegated: delegated.as_ref(),
        full_timeout,
        baseline_timeout: full_timeout,
    };

    match crate::mutation::verify_range_with_env(
        &git_source,
        &base,
        &head,
        &resolved_test,
        &mut_cfg,
        &mut_env,
        repo_cfg.as_ref(),
        &ctx,
    ) {
        Ok(result) => (false, result.render(), result.to_json()),
        Err(e) => tool_error(format!("swarm_verify failed: {e}")),
    }
}

/// The reply of a worker intervention: `{"<done>":true,"agent":..,"message":..}`.
fn intervention_reply(done: &str, agent: &str, message: String) -> ToolReply {
    let structured = format!(
        "{{\"{done}\":true,\"agent\":\"{}\",\"message\":\"{}\"}}",
        json_escape(agent),
        json_escape(&message)
    );
    (false, message, structured)
}

fn app_kill_worker(args: &JsonVal) -> ToolReply {
    let (run_dir, agent) = match (required_str(args, "run_dir"), required_str(args, "agent")) {
        (Ok(run_dir), Ok(agent)) => (run_dir, agent),
        (Err(reply), _) | (_, Err(reply)) => return reply,
    };
    match crate::control::kill_worker(Path::new(run_dir), agent) {
        Ok(message) => intervention_reply("killed", agent, message),
        Err(e) => tool_error(format!("app_kill_worker failed: {e}")),
    }
}

fn app_rescue_worker(args: &JsonVal) -> ToolReply {
    let (run_dir, agent) = match (required_str(args, "run_dir"), required_str(args, "agent")) {
        (Ok(run_dir), Ok(agent)) => (run_dir, agent),
        (Err(reply), _) | (_, Err(reply)) => return reply,
    };
    let hint = args.get("hint").and_then(JsonVal::as_str);
    match crate::control::request_rescue(Path::new(run_dir), agent, hint) {
        Ok(message) => intervention_reply("rescue_requested", agent, message),
        Err(e) => tool_error(format!("app_rescue_worker failed: {e}")),
    }
}

fn recent_runs_json(runs: &[TrackedRun], selected: Option<(&str, bool)>) -> String {
    let entries: Vec<_> = runs.iter().take(20).map(|r| {
        let running = selected.filter(|(dir, _)| *dir == r.run_dir)
            .map_or_else(|| crate::activity::live(Path::new(&r.run_dir), r.pid), |(_, live)| live);
        let finished = !running && Path::new(&r.run_dir).join("summary.json").is_file();
        format!(
            "{{\"run_id\":\"{}\",\"branch\":\"{}\",\"repo\":\"{}\",\"run_dir\":\"{}\",\"running\":{running},\"finished\":{finished},\"started_unix\":{}}}",
            json_escape(&r.run_id), json_escape(&r.branch), json_escape(&r.repo),
            json_escape(&r.run_dir), r.started_unix
        )
    }).collect();
    format!("[{}]", entries.join(","))
}

fn build_poll_payload(config: &McpConfig, requested_dir: Option<&str>) -> String {
    let runs = load_tracked_runs(&config.data_dir);
    let chosen_dir = requested_dir
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
        .or_else(|| runs.first().map(|r| r.run_dir.clone()))
        .unwrap_or_default();

    let pid = runs
        .iter()
        .find(|r| r.run_dir == chosen_dir)
        .map_or(0, |r| r.pid);
    let running = !chosen_dir.is_empty() && crate::activity::live(Path::new(&chosen_dir), pid);

    let state_json = if chosen_dir.is_empty() {
        "null".to_owned()
    } else {
        load_run_state_json(Path::new(&chosen_dir)).unwrap_or_else(|_| "null".to_owned())
    };

    let runs_json = recent_runs_json(&runs, Some((&chosen_dir, running)));

    let rollback_field = Some(chosen_dir.as_str())
        .filter(|d| !d.is_empty())
        .and_then(|d| load_manifest_extra(Path::new(d), "rollback_ref"))
        .filter(|r| !r.is_empty())
        .map(|r| format!("\"rollback_ref\":\"{}\",", json_escape(&r)))
        .unwrap_or_default();

    let mutation_proof_field = Some(chosen_dir.as_str())
        .filter(|d| !d.is_empty())
        .and_then(|d| crate::mutation::load_proof_certificate(Path::new(d)))
        .map(|report| format!("\"mutation_proof\":{},", report.to_json()))
        .unwrap_or_default();

    let handoff = crate::goal_session::handoff(Path::new(&chosen_dir));
    let parsed_state = parse_json(&state_json).ok();
    let collaboration = parsed_state
        .as_ref()
        .and_then(|state| state.get("collaboration"));
    let projected_verdict = parsed_state
        .as_ref()
        .and_then(|state| state.get("dashboard"))
        .and_then(|dashboard| dashboard.get("status"))
        .and_then(|status| status.get("goal_verdict"))
        .and_then(JsonVal::as_str);
    let goal_verdict = if let Some(verdict) = projected_verdict {
        verdict
    } else if chosen_dir.is_empty()
        || collaboration
            .and_then(crate::inspection::collaboration::error)
            .is_some()
    {
        "unverified"
    } else if let Some(verdict) = collaboration
        .and_then(|value| value.get("goal_verdict"))
        .and_then(JsonVal::as_str)
    {
        verdict
    } else {
        crate::pr::verdict_for(Path::new(&chosen_dir), handoff.as_ref())
    };
    let handoff = handoff.map_or_else(|| "null".to_owned(), |h| h.to_json_string());
    format!(
        "{{\"run_dir\":\"{}\",\"running\":{},\"goal_verdict\":\"{goal_verdict}\",\"handoff\":{handoff},{rollback_field}{mutation_proof_field}\"runs\":{},\"state\":{},\"collaboration\":{}}}",
        json_escape(&chosen_dir),
        running,
        runs_json,
        state_json,
        collaboration.map_or_else(|| "null".to_owned(), JsonVal::to_json_string)
    )
}

fn swarm_init(args: &JsonVal) -> ToolReply {
    let repo = match required_str(args, "repo") {
        Ok(v) => v,
        Err(reply) => return reply,
    };
    let repo_path = Path::new(&repo);
    if !repo_path.is_dir() {
        return tool_error(format!("swarm_init: repo {repo:?} is not a directory"));
    }
    let do_calibrate = args
        .get("calibrate")
        .and_then(JsonVal::as_bool)
        .unwrap_or(false);
    let local_only = args
        .get("local")
        .and_then(JsonVal::as_bool)
        .unwrap_or(false);

    let plan = crate::init::detect_repo_init(repo_path);
    if !do_calibrate {
        return (false, plan.render_summary(), plan.to_json());
    }

    let Some(full_cmd) = plan.full_test_cmd.clone() else {
        return tool_error(format!(
            "swarm_init: could not auto-detect a test command for {repo:?} (ecosystem '{}'); call swarm_calibrate with an explicit full_cmd",
            plan.ecosystem
        ));
    };
    let mut opts = CalibrateOptions::new(repo_path, full_cmd);
    opts.fast_cmd = plan.fast_test_cmd.clone();
    opts.local = local_only;
    match calibrate_repo(&opts) {
        Ok(report) => {
            let refreshed = crate::init::detect_repo_init(repo_path);
            let text = format!(
                "{}\nCalibrated: {}",
                refreshed.render_summary(),
                report.written_path.display()
            );
            (false, text, refreshed.to_json())
        }
        Err(e) => tool_error(format!("swarm_init calibration failed: {e}")),
    }
}

fn swarm_calibrate(args: &JsonVal) -> ToolReply {
    let repo = match required_str(args, "repo") {
        Ok(v) => v,
        Err(reply) => return reply,
    };
    let full_cmd = match required_str(args, "full_cmd") {
        Ok(v) => v,
        Err(reply) => return reply,
    };
    let fast_cmd = args
        .get("fast_cmd")
        .and_then(JsonVal::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned);
    let local_only = args
        .get("local")
        .and_then(JsonVal::as_bool)
        .unwrap_or(false);
    let skip_concurrency = args
        .get("skip_concurrency")
        .and_then(JsonVal::as_bool)
        .unwrap_or(false);
    let budget_s = args
        .get("budget_s")
        .and_then(JsonVal::as_u64)
        .unwrap_or(600);
    let disk_floor_gb = match args.get("disk_floor_gb") {
        None | Some(JsonVal::Null) => None,
        Some(JsonVal::Num(n)) if n.is_finite() && *n >= 0.0 => Some(*n),
        Some(_) => {
            return tool_error("disk_floor_gb must be a non-negative number".to_owned());
        }
    };
    let mut opts = CalibrateOptions::new(PathBuf::from(repo), full_cmd);
    opts.fast_cmd = fast_cmd;
    opts.local = local_only;
    opts.budget = Duration::from_secs(budget_s);
    opts.skip_concurrency = skip_concurrency;
    opts.disk_floor_gb = disk_floor_gb;
    match calibrate_repo(&opts) {
        Ok(report) => {
            let c = &report.config;
            let mut text = format!(
                "Calibrated {} (ecosystem={}, exclusive={}, warm={:.2}s, fast={}, landing_mode={}, timeout={}s, fast_timeout={}s)\nWritten: {}",
                c.repo.id,
                c.repo.ecosystem,
                c.calibration.exclusive,
                c.calibration.warm_s,
                c.calibration
                    .fast_warm_s
                    .map_or_else(|| "none".to_owned(), |s| format!("{s:.2}s")),
                c.profile.landing_mode,
                c.gate.timeout_s,
                c.gate.fast_timeout_s,
                report.written_path.display()
            );
            if let Some(note) = report.profile_note() {
                text.push('\n');
                text.push_str(&note);
            }
            let structured = format!(
                "{{\"repo_id\":\"{}\",\"ecosystem\":\"{}\",\"exclusive\":{},\"warm_s\":{:.3},\"fast_warm_s\":{},\"landing_mode\":\"{}\",\"publish_policy\":\"{}\",\"timeout_s\":{},\"fast_timeout_s\":{},\"written_path\":\"{}\"}}",
                json_escape(&c.repo.id),
                json_escape(&c.repo.ecosystem),
                c.calibration.exclusive,
                c.calibration.warm_s,
                c.calibration
                    .fast_warm_s
                    .map_or_else(|| "null".to_owned(), |s| format!("{s:.3}")),
                json_escape(&c.profile.landing_mode),
                json_escape(&c.profile.publish_policy),
                c.gate.timeout_s,
                c.gate.fast_timeout_s,
                json_escape(&report.written_path.display().to_string()),
            );
            (false, text, structured)
        }
        Err(e) => tool_error(format!("swarm_calibrate failed: {e}")),
    }
}

fn open_slot_pool_for_mcp(repo: &Path) -> io::Result<SlotPool> {
    let top = PathBuf::from(git(repo, &["rev-parse", "--show-toplevel"])?);
    let cfg = SwarmConfig::load_for_repo(&top)?;
    let repo_id = cfg
        .as_ref()
        .map(|c| c.repo.id.trim())
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| repo_id_for(&top));
    let slots_base = cfg
        .as_ref()
        .map(|c| c.resolve_slots_base_root(&repo_id))
        .unwrap_or_else(SlotPool::default_slots_base_root);
    let cache_root = cfg
        .as_ref()
        .map(|c| c.resolve_cache_root(&repo_id))
        .unwrap_or_else(|| SlotPool::default_cache_root(&repo_id));
    let common = PathBuf::from(git(&top, &["rev-parse", "--git-common-dir"])?);
    let repo_objects = if common.is_absolute() {
        common.join("objects")
    } else {
        top.join(common).join("objects")
    };
    let strategy = SlotPool::auto_strategy(&slots_base);
    let floor_gb = cfg.as_ref().map_or(8.0, |c| c.slots.disk_floor_gb);
    let max_total_gb = cfg.as_ref().map_or(24.0, |c| c.slots.max_total_disk_gb);
    let build_slots = cfg.as_ref().map_or(1, |c| c.slots.build_slots.max(1));
    let worker_slots = cfg.as_ref().map_or(4, |c| c.slots.worker_slots.max(1));
    SlotPool::new(
        slots_base,
        repo_id,
        cache_root,
        repo_objects,
        strategy,
        DiskBudget::from_gb(floor_gb, max_total_gb, build_slots),
        worker_slots,
    )
}

fn swarm_slots(args: &JsonVal) -> ToolReply {
    let action = args
        .get("action")
        .and_then(JsonVal::as_str)
        .unwrap_or("status");
    if !matches!(action, "status" | "prune" | "reset") {
        return tool_error("action must be one of: status, prune, reset");
    }
    let repo = match required_str(args, "repo") {
        Ok(v) => v,
        Err(reply) => return reply,
    };
    let max_gb = args
        .get("max_gb")
        .and_then(JsonVal::as_f64)
        .filter(|v| v.is_finite() && *v >= 0.0);
    let pool = match open_slot_pool_for_mcp(Path::new(repo)) {
        Ok(p) => p,
        Err(e) => return tool_error(format!("swarm_slots failed: {e}")),
    };
    match action {
        "status" => match pool.status() {
            Ok(st) => {
                let lines = crate::slot_status::format_slot_status(&st);
                let mut slot_objs = Vec::new();
                for s in &st.slots {
                    slot_objs.push(format!(
                        "{{\"name\":\"{}\",\"locked\":{},\"tree_bytes\":{},\"tree_exclusive_bytes\":{},\"tree_shared_bytes\":{},\"derived_bytes\":{},\"derived_exclusive_bytes\":{},\"derived_shared_bytes\":{},\"head_sha\":\"{}\",\"built_sha\":\"{}\",\"build_dirty\":{}}}",
                        json_escape(&s.name),
                        s.locked,
                        s.tree_bytes,
                        s.tree_exclusive_bytes,
                        s.tree_shared_bytes,
                        s.derived_bytes,
                        s.derived_exclusive_bytes,
                        s.derived_shared_bytes,
                        json_escape(&s.meta.head_sha),
                        json_escape(&s.meta.built_sha),
                        s.meta.build_dirty,
                    ));
                }
                let structured = format!(
                    "{{\"repo_id\":\"{}\",\"root\":\"{}\",\"total_managed_bytes\":{},\"total_exclusive_bytes\":{},\"total_shared_cow_bytes\":{},\"free_disk_bytes\":{},\"slots\":[{}]}}",
                    json_escape(&st.repo_id),
                    json_escape(&st.root.display().to_string()),
                    st.total_managed_bytes,
                    st.total_exclusive_bytes,
                    st.total_shared_cow_bytes,
                    st.free_disk_bytes,
                    slot_objs.join(","),
                );
                (false, lines.join("\n"), structured)
            }
            Err(e) => tool_error(format!("swarm_slots status failed: {e}")),
        },
        "prune" | "reset" => {
            let cap = if action == "reset" { Some(0.0) } else { max_gb };
            match pool.prune(cap) {
                Ok(rep) => {
                    let text = format!(
                        "{action} {} freed={:.1}MiB removed_derived={} removed_slots={} removed_cache={}",
                        pool.repo_id(),
                        rep.freed_bytes as f64 / (1024.0 * 1024.0),
                        rep.removed_derived_dirs.len(),
                        rep.removed_slots.len(),
                        rep.removed_cache_entries,
                    );
                    let structured = format!(
                        "{{\"action\":\"{action}\",\"repo_id\":\"{}\",\"freed_bytes\":{},\"removed_derived\":{},\"removed_slots\":{},\"removed_cache\":{}}}",
                        json_escape(pool.repo_id()),
                        rep.freed_bytes,
                        rep.removed_derived_dirs.len(),
                        rep.removed_slots.len(),
                        rep.removed_cache_entries,
                    );
                    (false, text, structured)
                }
                Err(e) => tool_error(format!("swarm_slots {action} failed: {e}")),
            }
        }
        _ => unreachable!(),
    }
}

fn swarm_land_staged(args: &JsonVal) -> ToolReply {
    let repo = match required_str(args, "repo") {
        Ok(v) => v,
        Err(reply) => return reply,
    };
    let repo_path = Path::new(repo);
    let target = args
        .get("target")
        .and_then(JsonVal::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| {
            git(repo_path, &["symbolic-ref", "--quiet", "--short", "HEAD"])
                .unwrap_or_else(|_| "main".to_owned())
        });
    let staged_ref = match args.get("ref") {
        None | Some(JsonVal::Null) => None,
        Some(JsonVal::Str(name)) if !name.trim().is_empty() && !name.trim().starts_with('-') => {
            Some(name.trim())
        }
        Some(_) => {
            return tool_error(
                "swarm_land_staged: ref must be a non-empty staged ref name that does not start with '-'",
            )
        }
    };
    match land_staged_tip(repo_path, &target, staged_ref) {
        Ok(PublishOutcome::Published { old_sha, new_sha }) => {
            // Other runs' tips for this branch stay staged; say so, since
            // nothing else tells the caller there is more to land.
            let remaining = pending_staged_tips(repo_path, &target).unwrap_or_default();
            let mut text = format!("Published {target}: {old_sha} -> {new_sha}");
            if !remaining.is_empty() {
                text.push_str(&format!(
                    "\n{} staged tip(s) still wait for {target}; land one by passing its name as `ref`:",
                    remaining.len()
                ));
                for tip in &remaining {
                    text.push_str(&format!("\n- {} ({})", tip.ref_name, tip.tip_sha));
                }
            }
            let remaining_json: Vec<String> = remaining
                .iter()
                .map(|tip| {
                    format!(
                        "{{\"ref\":\"{}\",\"tip_sha\":\"{}\"}}",
                        json_escape(&tip.ref_name),
                        json_escape(&tip.tip_sha)
                    )
                })
                .collect();
            (
                false,
                text,
                format!(
                    "{{\"status\":\"published\",\"target\":\"{}\",\"old_sha\":\"{}\",\"new_sha\":\"{}\",\"remaining\":[{}]}}",
                    json_escape(&target),
                    json_escape(&old_sha),
                    json_escape(&new_sha),
                    remaining_json.join(","),
                ),
            )
        }
        Ok(PublishOutcome::Staged {
            ref_name,
            tip_sha,
            reason,
        }) => (
            true,
            format!("Still staged at {ref_name} ({tip_sha}): {reason}"),
            format!(
                "{{\"status\":\"staged\",\"ref_name\":\"{}\",\"tip_sha\":\"{}\",\"reason\":\"{}\"}}",
                json_escape(&ref_name),
                json_escape(&tip_sha),
                json_escape(&reason),
            ),
        ),
        Ok(PublishOutcome::CasConflict { observed_tip }) => (
            true,
            format!("{target} diverged to {observed_tip}; rebase staged ref before landing"),
            format!(
                "{{\"status\":\"conflict\",\"target\":\"{}\",\"observed_tip\":\"{}\"}}",
                json_escape(&target),
                json_escape(&observed_tip),
            ),
        ),
        // The shared message names the command-line flag; this tool takes `ref`.
        Err(e) => tool_error(format!(
            "swarm_land_staged failed: {}",
            e.to_string()
                .replace("choose one with --ref:", "choose one with the `ref` argument:")
        )),
    }
}

fn finite_numbers(value: &JsonVal) -> bool {
    match value {
        JsonVal::Num(n) => n.is_finite(),
        JsonVal::Obj(fields) => fields.values().all(finite_numbers),
        JsonVal::Arr(items) => items.iter().all(finite_numbers),
        _ => true,
    }
}

fn swarm_broker_status(args: &JsonVal) -> ToolReply {
    #[cfg(unix)]
    {
        let sock = args
            .get("socket_path")
            .and_then(JsonVal::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(default_socket_path);
        match BrokerClient::connect(sock.clone()).and_then(|c| c.status()) {
            Ok(json_line) => {
                // Overflowed JSON numbers would serialize as invalid "inf".
                let trimmed = match parse_json(&json_line) {
                    Ok(value @ JsonVal::Obj(_)) if finite_numbers(&value) => value.to_json_string(),
                    _ => {
                        return tool_error(format!(
                            "swarm_broker_status: invalid JSON object from {}",
                            sock.display()
                        ))
                    }
                };
                (
                    false,
                    format!("Broker active at {}:\n{trimmed}", sock.display()),
                    trimmed,
                )
            }
            Err(_) => {
                let structured = format!(
                    "{{\"running\":false,\"socket_path\":\"{}\"}}",
                    json_escape(&sock.display().to_string())
                );
                (
                    false,
                    format!("Build broker is not running (socket: {}).", sock.display()),
                    structured,
                )
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = args;
        tool_error("build broker is only supported on Unix systems")
    }
}

/// Arguments that end up as positional parameters of `swarm` or `git`. The
/// CLI has no `--` before its positionals, so a value such as `--land` or
/// `--output=...` would be read as a flag.
const POSITIONAL_ARGS: [&str; 6] = [
    "repo",
    "branch",
    "run_dir",
    "base",
    "rollback_ref",
    "test_cmd",
];

fn reject_flag_like(args: &JsonVal) -> Result<(), String> {
    for key in POSITIONAL_ARGS {
        if let Some(value) = args.get(key).and_then(JsonVal::as_str) {
            if value.trim_start().starts_with('-') {
                return Err(format!(
                    "{key} must not start with '-': {value:?} would be read as a command-line flag"
                ));
            }
        }
    }
    for task in args
        .get("tasks")
        .and_then(JsonVal::as_arr)
        .unwrap_or_default()
    {
        if let Some(path) = task.as_str() {
            if path.trim_start().starts_with('-') {
                return Err(format!(
                    "task path must not start with '-': {path:?} would be read as a command-line flag"
                ));
            }
        }
    }
    Ok(())
}

/// A `run_dir` argument must name a run this server knows: one it started or
/// resumed (the registry), one started from the command line (registered in
/// `$SWARM_HOME/runs.tsv`), an Autopilot run, or a directory under its own
/// data directory. Paths are compared after resolving symlinks, so `..` and
/// links cannot point a tool at some other directory.
/// A `swarm-*` directory that merely exists in `/tmp` is not such a run: any
/// local user or worker can create one.
fn confine_run_dir(config: &McpConfig, given: &str) -> Result<(), String> {
    let refuse = || {
        format!(
            "run_dir {given:?} is not a run this server started or tracks; \
             use swarm_list_runs to see the runs it knows"
        )
    };
    let wanted = fs::canonicalize(given.trim_end_matches('/')).map_err(|_| refuse())?;
    if !wanted.is_dir() {
        return Err(refuse());
    }
    if check_data_dir(&config.data_dir).is_ok()
        && fs::canonicalize(&config.data_dir).is_ok_and(|data| wanted.starts_with(data))
    {
        return Ok(());
    }
    let known = load_tracked_runs(&config.data_dir)
        .iter()
        .any(|run| fs::canonicalize(&run.run_dir).is_ok_and(|dir| dir == wanted));
    if known {
        Ok(())
    } else {
        Err(refuse())
    }
}

fn handle_tool_call(config: &McpConfig, name: &str, args: &JsonVal) -> (bool, String, String) {
    if let Err(message) = validate_tool_args(name, args) {
        return tool_error(message);
    }
    if let Err(message) = reject_flag_like(args) {
        return tool_error(message);
    }
    // Resolve only managed goals. The resolved attempt must still be tracked.
    let mut mapped;
    let mut args = args;
    if matches!(
        name,
        "swarm_status" | "swarm_resume" | "swarm_pr" | "swarm_verify"
    ) {
        if let Some(root) = args
            .get("run_dir")
            .and_then(JsonVal::as_str)
            .and_then(|d| crate::goal_session::session_root(Path::new(d)))
        {
            mapped = args.clone();
            if let JsonVal::Obj(ref mut fields) = mapped {
                fields.insert(
                    "run_dir".into(),
                    JsonVal::Str(crate::goal_session::latest(&root).display().to_string()),
                );
            }
            args = &mapped;
        }
    }
    // `swarm_start` creates its run directory; every other tool acts on an
    // existing one.
    if name != "swarm_start" {
        let given = args
            .get("run_dir")
            .and_then(JsonVal::as_str)
            .filter(|dir| !dir.trim().is_empty());
        if let Some(given) = given {
            if let Err(message) = confine_run_dir(config, given) {
                return tool_error(message);
            }
            if load_manifest_extra(Path::new(given), "goal_session").is_some()
                && (matches!(name, "swarm_merge" | "app_merge_run" | "app_rescue_worker")
                    || (name == "swarm_pr"
                        && args.get("open").and_then(JsonVal::as_bool) == Some(true))
                    || (name == "swarm_resume"
                        && (args.get("auto_merge").and_then(JsonVal::as_bool) == Some(true)
                            || args.get("prune_workspaces").and_then(JsonVal::as_bool)
                                == Some(true)
                            || args.get("final_check").is_some()
                            || args.get("post_merge").is_some())))
            {
                return tool_error(
                    "goal sessions are branch-only and use pinned checks and workers",
                );
            }
        }
    }
    dispatch_tool_call(config, name, args)
}

fn dispatch_tool_call(config: &McpConfig, name: &str, args: &JsonVal) -> (bool, String, String) {
    match name {
        "swarm_plan" => swarm_plan(args),
        "swarm_pr" => swarm_pr(config, args),
        "swarm_calibrate" => swarm_calibrate(args),
        "swarm_init" => swarm_init(args),
        "swarm_slots" => swarm_slots(args),
        "swarm_land_staged" => swarm_land_staged(args),
        "swarm_broker_status" => swarm_broker_status(args),
        "app_block_diff" => app_block_diff(args),
        "swarm_goal" => swarm_goal(config, args),
        "swarm_verify" => swarm_verify(args),
        "app_kill_worker" => app_kill_worker(args),
        "app_rescue_worker" => app_rescue_worker(args),
        "app_set_worker" => {
            let get = |k| crate::inspection::field(args, k);
            match crate::autopilot::select_worker(
                Path::new(get("run_dir")),
                get("worker"),
                get("version"),
            ) {
                Ok(()) => (
                    false,
                    "Worker saved for the next Autopilot run".into(),
                    r#"{"saved":true}"#.into(),
                ),
                Err(e) => tool_error(e.to_string()),
            }
        }
        "swarm_open_blocks" | "swarm_status" | "app_poll_run" => {
            let run_dir = args.get("run_dir").and_then(JsonVal::as_str);
            let structured = build_poll_payload(config, run_dir);
            let runs = load_tracked_runs(&config.data_dir);
            let chosen = run_dir
                .filter(|s| !s.trim().is_empty())
                .map(str::to_owned)
                .or_else(|| runs.first().map(|r| r.run_dir.clone()))
                .unwrap_or_else(|| "(no runs yet)".to_owned());
            let summary_text = if chosen == "(no runs yet)" {
                "No swarm runs recorded yet. Call swarm_start to launch a parallel agent swarm."
                    .to_owned()
            } else {
                let parsed = parse_json(&structured).ok();
                let alive = parsed
                    .as_ref()
                    .and_then(|p| p.get("running"))
                    .and_then(JsonVal::as_bool)
                    == Some(true);
                let dash = parsed
                    .as_ref()
                    .and_then(|p| p.get("state")?.get("dashboard"));
                let location = dash
                    .and_then(|d| d.get("destination")?.get("description"))
                    .and_then(JsonVal::as_str)
                    .unwrap_or("");
                let stage = dash
                    .and_then(|d| d.get("stage"))
                    .and_then(JsonVal::as_str)
                    .unwrap_or("");
                let summary_raw = fs::read_to_string(Path::new(&chosen).join("summary.json"))
                    .ok()
                    .map(|s| s.trim().to_owned());
                let exit_raw = fs::read_to_string(Path::new(&chosen).join("mcp-exit.txt"))
                    .ok()
                    .map(|s| s.trim().to_owned());
                let can_resume = dash
                    .and_then(|d| d.get("can_resume"))
                    .and_then(JsonVal::as_bool)
                    == Some(true);
                let collaboration = parsed.as_ref().and_then(|value| value.get("collaboration"));
                let diagnostic = collaboration.and_then(crate::inspection::collaboration::error);
                let mut text = match summary_raw {
                    _ if alive => format!("Run {chosen} is currently RUNNING. {stage}. Open Swarm Blocks to watch progress live."),
                    _ if diagnostic.is_some() => format!("Run {chosen} · goal unverified."),
                    Some(s) => finished_run_text(&chosen, location, &s, can_resume),
                    None => exited_run_text(config, &runs, &chosen, exit_raw.as_deref()),
                };
                if let Some(collaboration) = collaboration {
                    for line in crate::inspection::collaboration::lines(collaboration) {
                        text.push('\n');
                        text.push_str(&line);
                    }
                }
                text
            };
            (false, summary_text, structured)
        }
        "swarm_list_runs" => {
            let runs = load_tracked_runs(&config.data_dir);
            let untracked = discover_untracked_runs(Path::new("/tmp"), &runs);
            let structured = format!("{{\"runs\":{}}}", recent_runs_json(&runs, None));
            if runs.is_empty() && untracked.is_empty() {
                return (false, "No swarm runs found.".to_owned(), structured);
            }
            let mut lines: Vec<String> = runs
                .iter()
                .take(15)
                .map(|r| {
                    let status = if crate::activity::live(Path::new(&r.run_dir), r.pid) {
                        "running".to_owned()
                    } else if Path::new(&r.run_dir).join("summary.json").is_file() {
                        "finished".to_owned()
                    } else {
                        // Not running and no summary: say why when the run's
                        // log tells, instead of "unknown".
                        match early_exit(config, &runs, &r.run_dir) {
                            Some(early) if early.baseline => {
                                format!("never started: {}", early.short())
                            }
                            Some(early) => format!("exited early: {}", early.short()),
                            None if Path::new(&r.run_dir).join("mcp-exit.txt").is_file() => {
                                "exited early".to_owned()
                            }
                            None => "unknown".to_owned(),
                        }
                    };
                    format!(
                        "- {} [{}] branch={} dir={}",
                        r.run_id, status, r.branch, r.run_dir
                    )
                })
                .collect();
            // Found in `/tmp` but started by nothing this server tracks: shown
            // so the user can find them, never accepted as a `run_dir`.
            lines.extend(untracked.iter().take(15).map(|r| {
                format!(
                    "- {} [untracked: listed only, not usable as run_dir] dir={}",
                    r.run_id, r.run_dir
                )
            }));
            (false, lines.join("\n"), structured)
        }
        "swarm_start" => {
            let Some(repo) = args.get("repo").and_then(JsonVal::as_str) else {
                return (
                    true,
                    "missing required argument: repo".to_owned(),
                    "{}".to_owned(),
                );
            };
            let repo_cfg = match SwarmConfig::load_for_repo(Path::new(repo)) {
                Ok(cfg) => cfg,
                Err(e) => {
                    return tool_error(format!("swarm_start: cannot load config for {repo}: {e}"))
                }
            };
            let explicit_test_cmd = args
                .get("test_cmd")
                .and_then(JsonVal::as_str)
                .filter(|s| !s.trim().is_empty());
            let test_cmd = match explicit_test_cmd {
                Some(cmd) => Some(cmd.to_owned()),
                None => repo_cfg
                    .as_ref()
                    .and_then(|c| c.gate.full_cmd.as_deref())
                    .filter(|s| !s.trim().is_empty())
                    .map(str::to_owned),
            };
            if test_cmd.is_none() {
                return (
                    true,
                    "missing required argument: test_cmd (or configure [gate] full_cmd in swarm.toml)"
                        .to_owned(),
                    "{}".to_owned(),
                );
            }
            let Some(tasks_val) = args.get("tasks").and_then(JsonVal::as_arr) else {
                return (
                    true,
                    "missing required argument: tasks (array of {name, prompt} or file paths)"
                        .to_owned(),
                    "{}".to_owned(),
                );
            };
            if tasks_val.is_empty() {
                return (
                    true,
                    "tasks array must not be empty".to_owned(),
                    "{}".to_owned(),
                );
            }

            let extra_flags = match optional_run_flags(args) {
                Ok(flags) => flags,
                Err(e) => return tool_error(format!("swarm_start: {e}")),
            };
            let start_flags = match start_run_flags(args, repo_cfg.as_ref()) {
                Ok(flags) => flags,
                Err(e) => return tool_error(format!("swarm_start: {e}")),
            };

            let stamp = now_unix();
            let run_id = unique_run_id("swarm-", stamp);
            let branch = args
                .get("branch")
                .and_then(JsonVal::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| format!("integration/{run_id}"));
            let given_run_dir = args
                .get("run_dir")
                .and_then(JsonVal::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(PathBuf::from);
            // The place for runs is made only for a run that names no
            // directory, and taken away again if the request is refused.
            let runs_root = config.runs_root();
            let made_runs_root = given_run_dir.is_none() && !runs_root.is_dir();
            let existing_data_dir = config.data_dir.exists();
            if given_run_dir.is_none() {
                if let Err(e) = prepare_data_dir(&config.data_dir)
                    .and_then(|()| {
                        fs::DirBuilder::new()
                            .mode(0o700)
                            .recursive(true)
                            .create(&runs_root)
                    })
                    .and_then(|()| check_data_dir(&runs_root))
                {
                    return tool_error(format!(
                        "swarm_start: cannot create the run directory parent {}: {e}; no run was created",
                        runs_root.display()
                    ));
                }
            }
            let run_dir = given_run_dir.unwrap_or_else(|| runs_root.join(&run_id));
            if let Err(e) = check_start_request(
                repo,
                test_cmd.as_deref().unwrap_or_default(),
                &branch,
                &run_dir,
                args,
            ) {
                if made_runs_root {
                    // Both fail harmlessly when the directory holds anything.
                    let _ = fs::remove_dir(&runs_root);
                    if !existing_data_dir {
                        let _ = fs::remove_dir(&config.data_dir);
                    }
                }
                return tool_error(format!("swarm_start: {e}; no run was created"));
            }
            if let Err(e) = prepare_registry(&config.data_dir) {
                return tool_error(format!(
                    "swarm_start: cannot use runs.tsv: {e}; no run was created"
                ));
            }
            let tasks_dir = config.data_dir.join("tasks").join(&run_id);
            if let Err(e) = fs::create_dir_all(&tasks_dir) {
                return (
                    true,
                    format!("failed to create tasks dir: {e}"),
                    "{}".to_owned(),
                );
            }

            let task_paths = match write_task_files(tasks_val, &tasks_dir) {
                Ok(paths) => paths,
                Err(e) => return tool_error(e),
            };

            let has_repo_cfg = repo_cfg.is_some();
            let explicit_profile = args
                .get("profile")
                .and_then(JsonVal::as_str)
                .filter(|s| !s.trim().is_empty());
            // Name the file the settings really come from: a repository
            // calibrated with `local: true` has only .swarm/local.toml.
            let effective_profile_label = match explicit_profile {
                Some(name) => format!("profile={name}"),
                None if !has_repo_cfg => "profile=fast".to_owned(),
                None if Path::new(repo).join("swarm.toml").is_file() => {
                    "profile from swarm.toml".to_owned()
                }
                None => "profile from .swarm/local.toml".to_owned(),
            };
            let merge_request = args.get("auto_merge").and_then(JsonVal::as_bool);
            let auto_merge = merge_request
                .unwrap_or_else(|| crate::lifecycle::auto_merge_main_enabled(Path::new(repo)));
            let prune_ws = args
                .get("prune_workspaces")
                .and_then(JsonVal::as_bool)
                .unwrap_or(false);
            let model = args.get("model").and_then(JsonVal::as_str);

            // Only a runner that was not given at all falls back to the
            // default one: a mistyped runner must never start a paid model.
            let runner: Vec<String> = match args.get("runner") {
                None => match default_runner_for_mcp(repo, model) {
                    Ok(runner) => runner,
                    Err(reply) => return reply,
                },
                Some(given) => {
                    if let Err(e) = check_runner_argv("runner", Some(given)) {
                        return tool_error(format!("swarm_start: {e}; no run was created"));
                    }
                    given
                        .as_arr()
                        .unwrap_or_default()
                        .iter()
                        .filter_map(JsonVal::as_str)
                        .map(str::to_owned)
                        .collect()
                }
            };

            let exe = match std::env::current_exe() {
                Ok(p) => p,
                Err(e) => {
                    return (
                        true,
                        format!("cannot locate swarm binary: {e}"),
                        "{}".to_owned(),
                    )
                }
            };

            let log_dir = config.data_dir.join("logs");
            let _ = fs::create_dir_all(&log_dir);
            let log_path = log_dir.join(format!("{run_id}.log"));
            let log_file = match fs::File::create_new(&log_path) {
                Ok(f) => f,
                Err(e) => {
                    return (
                        true,
                        format!("failed to open run log {}: {e}", log_path.display()),
                        "{}".to_owned(),
                    )
                }
            };

            let mut cmd = Command::new(&exe);
            cmd.args(run_command_head(repo, &branch, &run_dir, explicit_test_cmd));
            cmd.args(&start_flags);
            if let Some(enabled) = merge_request {
                cmd.arg(if enabled {
                    "--auto-merge"
                } else {
                    "--no-auto-merge"
                });
            }
            if prune_ws {
                cmd.arg("--prune-workspaces");
            }
            cmd.args(&extra_flags);
            for tp in &task_paths {
                cmd.arg(tp);
            }
            cmd.arg("--");
            cmd.args(&runner);
            let stdout_stdio = log_file
                .try_clone()
                .map(Stdio::from)
                .unwrap_or_else(|_| Stdio::null());
            cmd.process_group(0)
                .stdin(Stdio::null())
                .stdout(stdout_stdio)
                .stderr(log_file);

            match cmd.spawn() {
                Ok(mut child) => {
                    let pid = child.id();
                    // The common refusals were made above. Anything else
                    // `swarm run` refuses at once is still reported here when
                    // it exits in time, instead of only reaching the log.
                    if let Some(status) = early_failure(&mut child) {
                        return tool_error(format!(
                            "swarm_start: swarm run refused to start ({status}); no run was created.\n{}\nLog: {}",
                            log_tail(&log_path, 20),
                            log_path.display()
                        ));
                    }
                    let run_dir_for_reap = run_dir.clone();
                    std::thread::spawn(move || {
                        let status = child.wait();
                        let code_str = match status {
                            Ok(s) => format!("status={s}"),
                            Err(e) => format!("wait_err={e}"),
                        };
                        let _ = swarm_workspace::write_atomic(
                            &run_dir_for_reap.join("mcp-exit.txt"),
                            format!("{code_str}\n").as_bytes(),
                        );
                    });
                    if let Err(e) = append_tracked_run(
                        &config.data_dir,
                        &TrackedRun {
                            run_id: run_id.clone(),
                            branch: branch.clone(),
                            repo: repo.to_owned(),
                            run_dir: run_dir.display().to_string(),
                            pid,
                            started_unix: stamp,
                        },
                    ) {
                        return tool_error(format!(
                            "swarm_start: launched pid {pid} but failed to update runs.tsv: {e}"
                        ));
                    }
                    let structured = format!(
                        "{{\"run_id\":\"{}\",\"run_dir\":\"{}\",\"branch\":\"{}\",\"pid\":{pid},\"log\":\"{}\",\"running\":{}}}",
                        json_escape(&run_id), json_escape(&run_dir.to_string_lossy()),
                        json_escape(&branch), json_escape(&log_path.to_string_lossy()),
                        crate::activity::live(&run_dir, pid)
                    );
                    let msg = format!(
                        "Started swarm run `{run_id}` (pid={pid}) on branch `{branch}` ({} tasks, {effective_profile_label}, auto_merge={auto_merge}).\nRun dir: {}\nLog: {}\nUse swarm_status or the Swarm Blocks side pane to watch live progress.",
                        task_paths.len(),
                        run_dir.display(),
                        log_path.display()
                    );
                    (false, msg, structured)
                }
                Err(e) => (
                    true,
                    format!("failed to spawn swarm run: {e}"),
                    "{}".to_owned(),
                ),
            }
        }
        "swarm_resume" => {
            let fail = |msg: String| (true, msg, "{}".to_owned());
            let Some(run_dir) = args
                .get("run_dir")
                .and_then(JsonVal::as_str)
                .filter(|s| !s.trim().is_empty())
            else {
                return fail("missing required argument: run_dir".to_owned());
            };
            // A trailing slash would nest the `-resume` directory inside the old run.
            let run_dir = run_dir.trim_end_matches('/');
            let run_path = Path::new(run_dir);
            // The manifest is written once the baseline passes. Without one
            // no task ever started, so there is nothing to retry.
            if run_path.is_dir() && !run_path.join("run-manifest.tsv").exists() {
                let runs = load_tracked_runs(&config.data_dir);
                let why = match early_exit(config, &runs, run_dir) {
                    Some(early) => format!("\n{}\nRun log: {}", early.reason, early.log.display()),
                    None => String::new(),
                };
                return fail(format!(
                    "swarm_resume: run {run_dir} never started (it has no run-manifest.tsv: it stopped before any task ran), so there is nothing to resume. Fix the cause and call swarm_start again.{why}"
                ));
            }
            let loaded = load_run_manifest(run_path).and_then(|m| {
                let pending = pending_tasks_for_resume(run_path, &m)?;
                Ok((m, pending))
            });
            let (manifest, pending) = match loaded {
                Ok(v) => v,
                Err(e) => return fail(format!("cannot resume {run_dir}: {e}")),
            };
            if let Err(e) = registry_field("branch", &manifest.branch)
                .and_then(|()| registry_field("repo", &manifest.repo.to_string_lossy()))
                .and_then(|()| registry_field("run_dir", run_dir))
            {
                return fail(format!("swarm_resume: {e}; nothing was resumed"));
            }
            if let Err(e) = check_resume_request(run_path, &manifest.repo, args) {
                return fail(format!("swarm_resume: {e}; nothing was resumed"));
            }
            let exe = match std::env::current_exe() {
                Ok(p) => p,
                Err(e) => return fail(format!("cannot locate swarm binary: {e}")),
            };
            let stamp = now_unix();
            if let Err(e) = prepare_registry(&config.data_dir) {
                return fail(format!(
                    "swarm_resume: cannot use runs.tsv: {e}; nothing was resumed"
                ));
            }
            let run_id = unique_run_id("swarm-resume-", stamp);
            let log_dir = config.data_dir.join("logs");
            let _ = fs::create_dir_all(&log_dir);
            let log_path = log_dir.join(format!("{run_id}.log"));
            let log_files = fs::File::create_new(&log_path).and_then(|f| Ok((f.try_clone()?, f)));
            let (stdout_log, stderr_log) = match log_files {
                Ok(v) => v,
                Err(e) => {
                    return fail(format!(
                        "failed to open run log {}: {e}",
                        log_path.display()
                    ))
                }
            };

            let mut cmd = Command::new(&exe);
            cmd.args(["resume", run_dir]);
            if let Some(enabled) = args.get("auto_merge").and_then(JsonVal::as_bool) {
                cmd.arg(if enabled {
                    "--auto-merge"
                } else {
                    "--no-auto-merge"
                });
            }
            // A blank hook means "none", as in swarm_start.
            for (key, flag) in [
                ("final_check", "--final-check"),
                ("post_merge", "--post-merge"),
            ] {
                let hook = args
                    .get(key)
                    .and_then(JsonVal::as_str)
                    .filter(|s| !s.trim().is_empty());
                if let Some(command) = hook {
                    cmd.args([flag, command]);
                }
            }
            if args.get("prune_workspaces").and_then(JsonVal::as_bool) == Some(true) {
                cmd.arg("--prune-workspaces");
            }
            cmd.process_group(0)
                .stdin(Stdio::null())
                .stdout(stdout_log)
                .stderr(stderr_log);

            let mut child = match cmd.spawn() {
                Ok(c) => c,
                Err(e) => return fail(format!("failed to spawn swarm resume: {e}")),
            };
            let pid = child.id();
            // A resume that fails at once resumed nothing: say so and track
            // no run for it.
            if let Some(status) = early_failure(&mut child) {
                return fail(format!(
                    "swarm_resume: swarm resume refused to start ({status}); nothing was resumed.\n{}\nLog: {}",
                    log_tail(&log_path, 20),
                    log_path.display()
                ));
            }
            // `swarm resume` writes into `<run_dir>-resume`. With nothing pending
            // it creates no directory, so there is no new run to track.
            let resume_dir = (!pending.is_empty()
                && crate::goal_session::session_root(run_path).is_none())
            .then(|| format!("{run_dir}-resume"));
            let exit_path = resume_dir
                .as_ref()
                .map(|d| Path::new(d).join("mcp-exit.txt"));
            std::thread::spawn(move || {
                let code_str = match child.wait() {
                    Ok(s) => format!("status={s}"),
                    Err(e) => format!("wait_err={e}"),
                };
                if let Some(path) = exit_path {
                    let _ =
                        swarm_workspace::write_atomic(&path, format!("{code_str}\n").as_bytes());
                }
            });
            if let Some(ref dir) = resume_dir {
                if let Err(e) = append_tracked_run(
                    &config.data_dir,
                    &TrackedRun {
                        run_id,
                        branch: format!("{}-resume", manifest.branch),
                        repo: manifest.repo.display().to_string(),
                        run_dir: dir.clone(),
                        pid,
                        started_unix: stamp,
                    },
                ) {
                    return tool_error(format!(
                        "swarm_resume: launched pid {pid} but failed to update runs.tsv: {e}"
                    ));
                }
            }
            let shown_dir = resume_dir.as_deref().unwrap_or(run_dir);
            let msg = format!(
                "Resumed swarm run {run_dir} (pid={pid}, {} pending tasks).\nRun dir: {shown_dir}\nLog: {}",
                pending.len(),
                log_path.display()
            );
            let structured = format!(
                "{{\"pid\":{pid},\"run_dir\":\"{}\",\"log\":\"{}\",\"message\":\"{}\"}}",
                json_escape(shown_dir),
                json_escape(&log_path.display().to_string()),
                json_escape(&msg)
            );
            (false, msg, structured)
        }
        "swarm_merge" | "app_merge_run" => {
            let Some(repo) = args.get("repo").and_then(JsonVal::as_str) else {
                return (
                    true,
                    "missing required argument: repo".to_owned(),
                    "{}".to_owned(),
                );
            };
            let Some(branch) = args.get("branch").and_then(JsonVal::as_str) else {
                return (
                    true,
                    "missing required argument: branch".to_owned(),
                    "{}".to_owned(),
                );
            };
            let given_run_dir = args
                .get("run_dir")
                .and_then(JsonVal::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(PathBuf::from);
            let target = match check_merge_request(name, repo, branch) {
                Ok(target) => target,
                Err(message) => return tool_error(message),
            };
            // A caller can omit run_dir or supply a different tracked run.
            if is_goal_branch(config, Path::new(repo), branch) {
                return tool_error(format!(
                    "{name}: goal sessions are branch-only, cannot merge {branch}"
                ));
            }
            // Counted before the merge: tasks of this run that did not land
            // are not on the branch, and the caller should hear so.
            let not_landed = given_run_dir.as_deref().and_then(|dir| {
                let manifest = load_run_manifest(dir).ok()?;
                let pending = pending_tasks_for_resume(dir, &manifest).ok()?;
                Some((pending.len(), manifest.tasks.len().max(pending.len())))
            });
            let run_dir = given_run_dir
                .clone()
                .unwrap_or_else(|| config.data_dir.join("merge-tmp"));
            if given_run_dir.is_some() {
                if let Err(e) =
                    crate::lifecycle::manual_merge_run(Path::new(repo), branch, &run_dir)
                {
                    return tool_error(format!("{name}: {e}"));
                }
                if let Err(e) = crate::dashboard::guard_merge(&run_dir) {
                    return tool_error(e.to_string());
                }
            }
            let base = args.get("base").and_then(JsonVal::as_str).unwrap_or("");
            let final_check = args.get("final_check").and_then(JsonVal::as_str);
            let post_merge = args.get("post_merge").and_then(JsonVal::as_str);
            let prune_ws = args
                .get("prune_workspaces")
                .and_then(JsonVal::as_bool)
                .unwrap_or(false);
            let ctx = RunContext::isolated(true);
            let tip_before = git(Path::new(repo), &["rev-parse", "HEAD"]).ok();
            match manual_merge_branch(
                Path::new(repo),
                branch,
                base,
                final_check,
                post_merge,
                &run_dir,
                Some(Duration::from_secs(240)),
                &ctx,
            ) {
                Ok(out) => {
                    if let Some(dir) = &given_run_dir {
                        let saved = load_manifest_extra(dir, "rollback_ref");
                        if !out.rollback_ref.is_empty()
                            && saved.as_deref() != Some(out.rollback_ref.as_str())
                        {
                            let _ = save_manifest_extra(dir, "rollback_ref", &out.rollback_ref);
                        }
                    }
                    if prune_ws {
                        let _ = prune_workspaces(&run_dir);
                    }
                    let pending = not_landed.map_or(0, |(pending, _)| pending);
                    let structured = format!(
                        "{{\"merged\":true,\"target_branch\":\"{}\",\"rollback_ref\":\"{}\",\"merged_tip\":\"{}\",\"fast_forwarded\":{},\"tasks_not_landed\":{pending}}}",
                        json_escape(&out.target_branch),
                        json_escape(&out.rollback_ref),
                        json_escape(&out.merged_tip),
                        out.fast_forwarded
                    );
                    let mut msg = if out.rollback_ref.is_empty() {
                        // Nothing moved, so there is nothing to roll back to.
                        format!(
                            "`{}` already contains `{branch}` (tip {}); nothing was merged and no rollback ref was saved.",
                            out.target_branch,
                            &out.merged_tip[..out.merged_tip.len().min(10)],
                        )
                    } else {
                        format!(
                            "Merged `{branch}` into `{}` (tip {}, fast_forward={}). Rollback ref: `{}`",
                            out.target_branch,
                            &out.merged_tip[..out.merged_tip.len().min(10)],
                            out.fast_forwarded,
                            out.rollback_ref
                        )
                    };
                    if let Some((pending, total)) = not_landed.filter(|(pending, _)| *pending > 0) {
                        let hint = match crate::lifecycle::check_resume_compatibility(&run_dir) {
                            Ok(()) => format!(
                                "swarm_resume with run_dir {} can retry them.",
                                run_dir.display()
                            ),
                            Err(error) => error.to_string(),
                        };
                        msg.push_str(&format!(
                            "\nWarning: this run is only partly done. {pending} of its {total} task(s) did not land and are not part of this merge. {hint}"
                        ));
                    }
                    (false, msg, structured)
                }
                // The hook runs after the merge: the branch is merged and
                // gone, and only the hook failed.
                Err(e) if e.to_string().contains("post-merge hook failed") => {
                    let rollback_ref = load_manifest_extra(&run_dir, "rollback_ref")
                        .filter(|saved| !saved.is_empty())
                        .or_else(|| {
                            let text = e.to_string();
                            text.split("rollback ref saved at ")
                                .nth(1)
                                .and_then(|saved| saved.split_whitespace().next())
                                .map(|saved| saved.trim_end_matches(['.', ';', ',']).to_owned())
                        })
                        .unwrap_or_default();
                    let structured = format!(
                        "{{\"merged\":true,\"post_merge_failed\":true,\"target_branch\":\"{}\",\"rollback_ref\":\"{}\"}}",
                        json_escape(&target),
                        json_escape(&rollback_ref)
                    );
                    let msg = format!(
                        "{name}: the merge succeeded, but the post_merge hook then failed. `{branch}` IS merged into `{target}` and the integration branch was removed, so do not merge again. Hook output: {}. To undo the merge, call swarm_rollback with rollback_ref `{rollback_ref}`.",
                        run_dir.join("post-merge.log").display()
                    );
                    (true, msg, structured)
                }
                Err(e) => {
                    let tip_after = git(Path::new(repo), &["rev-parse", "HEAD"]).ok();
                    let outcome = if tip_before.is_some() && tip_before == tip_after {
                        format!("Nothing was merged: `{target}` is unchanged.")
                    } else {
                        format!("`{target}` changed during the call; check it before retrying.")
                    };
                    (
                        true,
                        format!("{name} failed: {e}. {outcome}"),
                        "{}".to_owned(),
                    )
                }
            }
        }
        "swarm_rollback" | "app_rollback_run" => {
            let Some(repo) = args.get("repo").and_then(JsonVal::as_str) else {
                return (
                    true,
                    "missing required argument: repo".to_owned(),
                    "{}".to_owned(),
                );
            };
            let Some(rollback_ref) = args.get("rollback_ref").and_then(JsonVal::as_str) else {
                return (
                    true,
                    "missing required argument: rollback_ref".to_owned(),
                    "{}".to_owned(),
                );
            };
            let discard_later_commits = match args.get("discard_later_commits") {
                None | Some(JsonVal::Null) => false,
                Some(JsonVal::Bool(discard)) => *discard,
                Some(_) => {
                    return tool_error(
                        "swarm_rollback: discard_later_commits must be true or false",
                    )
                }
            };
            if !Path::new(repo).is_dir()
                || git(Path::new(repo), &["rev-parse", "--git-dir"]).is_err()
            {
                return tool_error(format!(
                    "{name}: {repo} is not a Git repository; nothing was rolled back"
                ));
            }
            match rollback_merge_with(Path::new(repo), rollback_ref, discard_later_commits) {
                Ok(outcome) => {
                    let sha = &outcome.restored_tip;
                    let mut msg = if outcome.saved_ref.is_empty() {
                        format!(
                            "{} is already at {}; nothing to roll back",
                            outcome.branch,
                            &sha[..sha.len().min(10)]
                        )
                    } else {
                        format!(
                            "Rolled back {} to {}. Previous tip {} saved at {}",
                            repo,
                            &sha[..sha.len().min(10)],
                            &outcome.previous_tip[..outcome.previous_tip.len().min(10)],
                            outcome.saved_ref
                        )
                    };
                    if !outcome.discarded.is_empty() {
                        msg.push_str(&format!(
                            "\nDropped {} commit(s) made after the merge:\n  {}",
                            outcome.discarded.len(),
                            outcome.discarded.join("\n  ")
                        ));
                    }
                    let structured = format!(
                        "{{\"restored_sha\":\"{}\",\"previous_tip\":\"{}\",\"saved_ref\":\"{}\",\"discarded_commits\":{}}}",
                        json_escape(sha),
                        json_escape(&outcome.previous_tip),
                        json_escape(&outcome.saved_ref),
                        outcome.discarded.len()
                    );
                    (false, msg, structured)
                }
                Err(e) => (
                    true,
                    format!(
                        "swarm_rollback failed: {}",
                        rollback_error_for_mcp(&e.to_string())
                    ),
                    "{}".to_owned(),
                ),
            }
        }
        _ => (true, format!("unknown tool: {name}"), "{}".to_owned()),
    }
}

/// Handle a single parsed JSON-RPC 2.0 request and return an optional JSON
/// response line (`None` for notifications).
pub fn handle_rpc_request(config: &McpConfig, req: &JsonVal) -> Option<String> {
    if !matches!(req, JsonVal::Obj(_)) {
        return Some(invalid_request_reply(
            "null",
            "request must be a JSON object",
        ));
    }
    let id = req.get("id");
    let params = req.get("params");

    // Notifications (no id) produce no reply.
    let id_json = id?.to_json_string();
    let method = match req.get("method") {
        Some(JsonVal::Str(m)) => m.as_str(),
        Some(_) => {
            return Some(invalid_request_reply(&id_json, "method must be a string"));
        }
        None => {
            return Some(invalid_request_reply(&id_json, "missing method field"));
        }
    };

    let result_json = match method {
        "initialize" => {
            let client_ver = params
                .and_then(|p| p.get("protocolVersion"))
                .and_then(JsonVal::as_str)
                .unwrap_or("2025-03-26");
            format!(
                "{{\"protocolVersion\":\"{}\",\"capabilities\":{{\"tools\":{{}},\"resources\":{{}}}},\"serverInfo\":{{\"name\":\"swarmspace\",\"version\":\"{}\"}}}}",
                json_escape(client_ver),
                json_escape(env!("CARGO_PKG_VERSION"))
            )
        }
        "ping" => "{}".to_owned(),
        "tools/list" => parse_json(tools_list_json())
            .map(|v| v.to_json_string())
            .unwrap_or_else(|_| "{\"tools\":[]}".to_owned()),
        "resources/list" => format!(
            "{{\"resources\":[{{\"uri\":\"{APP_RESOURCE_URI}\",\"name\":\"Swarm Blocks\",\"description\":\"Interactive live building-blocks view for Swarmspace runs\",\"mimeType\":\"{APP_MIME_TYPE}\",\"_meta\":{{\"ui\":{{\"prefersBorder\":false}}}}}}]}}"
        ),
        "resources/read" => {
            let uri = params
                .and_then(|p| p.get("uri"))
                .and_then(JsonVal::as_str)
                .unwrap_or("");
            if uri != APP_RESOURCE_URI {
                return Some(format!(
                    "{{\"jsonrpc\":\"2.0\",\"id\":{id_json},\"error\":{{\"code\":-32002,\"message\":\"unknown resource: {}\"}}}}",
                    json_escape(uri)
                ));
            }
            let html = resolve_app_html(config);
            format!(
                "{{\"contents\":[{{\"uri\":\"{APP_RESOURCE_URI}\",\"mimeType\":\"{APP_MIME_TYPE}\",\"text\":\"{}\",\"_meta\":{{\"ui\":{{\"prefersBorder\":false}}}}}}]}}",
                json_escape(&html)
            )
        }
        "tools/call" => {
            let tool_name = params
                .and_then(|p| p.get("name"))
                .and_then(JsonVal::as_str)
                .unwrap_or("");
            let empty_obj = JsonVal::Obj(BTreeMap::new());
            let args = params
                .and_then(|p| p.get("arguments"))
                .unwrap_or(&empty_obj);
            let (is_error, text, structured) = handle_tool_call(config, tool_name, args);
            format!(
                "{{\"content\":[{{\"type\":\"text\",\"text\":\"{}\"}}],\"structuredContent\":{},\"isError\":{is_error}}}",
                json_escape(&text),
                structured
            )
        }
        _ => {
            return Some(format!(
                "{{\"jsonrpc\":\"2.0\",\"id\":{id_json},\"error\":{{\"code\":-32601,\"message\":\"method not found: {}\"}}}}",
                json_escape(method)
            ));
        }
    };

    Some(format!(
        "{{\"jsonrpc\":\"2.0\",\"id\":{id_json},\"result\":{result_json}}}"
    ))
}

/// A JSON-RPC `-32600` (invalid request) error reply for `id_json`.
fn invalid_request_reply(id_json: &str, detail: &str) -> String {
    format!(
        "{{\"jsonrpc\":\"2.0\",\"id\":{id_json},\"error\":{{\"code\":-32600,\"message\":\"invalid request: {}\"}}}}",
        json_escape(detail)
    )
}

/// Run the stdio MCP server loop until EOF on stdin.
pub fn serve_mcp_stdio(config: McpConfig) -> io::Result<()> {
    prepare_data_dir(&config.data_dir)?;
    let stdin = io::stdin();
    serve_mcp_lines(&config, stdin.lock(), &mut io::stdout())
}

const MCP_WORKERS: usize = 4;
const MCP_QUEUE: usize = 32;
// Payload bytes before LF. Read one extra byte to distinguish an exact fit.
const MCP_MAX_FRAME: usize = 1024 * 1024;

// Keep control requests on the reader so even a saturated pool can be
// interrupted. Hold the output lock only for a complete, flushed frame.
fn serve_mcp_lines(
    config: &McpConfig,
    input: impl BufRead,
    out: &mut (impl Write + Send),
) -> io::Result<()> {
    let out = Mutex::new(out);
    let send = |response: String| {
        let mut writer = out.lock().unwrap();
        writeln!(writer, "{response}")?;
        writer.flush()
    };
    let (tx, rx) = mpsc::sync_channel(MCP_QUEUE);
    let jobs = Mutex::new(rx);
    std::thread::scope(|scope| {
        let mut workers = Vec::new();
        for _ in 0..MCP_WORKERS {
            workers.push(scope.spawn(|| -> io::Result<()> {
                loop {
                    // Release the receiver lock before executing the tool.
                    let job = jobs.lock().unwrap().recv();
                    let Ok(req) = job else { return Ok(()) };
                    if let Some(response) = handle_rpc_request(config, &req) {
                        send(response)?;
                    }
                }
            }));
        }
        // Dropping the sole sender on EOF or input error lets workers
        // drain all accepted jobs and exit before we return.
        let result = read_mcp_lines(config, input, tx, &send);
        for worker in workers {
            worker
                .join()
                .map_err(|_| io::Error::other("MCP worker panicked"))??;
        }
        result
    })
}

fn read_mcp_lines(
    config: &McpConfig,
    mut input: impl BufRead,
    tx: mpsc::SyncSender<JsonVal>,
    send: &impl Fn(String) -> io::Result<()>,
) -> io::Result<()> {
    let mut raw = Vec::new();
    loop {
        raw.clear();
        let mut frame = io::Read::take(&mut input, (MCP_MAX_FRAME + 1) as u64);
        if frame.read_until(b'\n', &mut raw)? == 0 {
            return Ok(());
        }
        if raw.len() > MCP_MAX_FRAME && raw.last() != Some(&b'\n') {
            // Reply before draining so a client waiting for an error before
            // terminating its frame cannot deadlock with the server.
            send(invalid_request_reply("null", "MCP request exceeds 1 MiB"))?;
            input.skip_until(b'\n')?;
            continue;
        }
        let decoded = String::from_utf8_lossy(&raw);
        let trimmed = decoded.trim();
        if trimmed.is_empty() {
            continue;
        }
        let parsed = if std::str::from_utf8(&raw).is_err() {
            Err("input line is not valid UTF-8".to_owned())
        } else {
            parse_json(trimmed)
        };
        let req = match parsed {
            Ok(req) => req,
            Err(err) => {
                send(format!(
                    "{{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{{\"code\":-32700,\"message\":\"parse error: {}\"}}}}",
                    json_escape(&err)
                ))?;
                continue;
            }
        };
        let tool = req
            .get("params")
            .and_then(|p| p.get("name"))
            .and_then(JsonVal::as_str);
        if req.get("method").and_then(JsonVal::as_str) == Some("tools/call")
            && !matches!(
                tool,
                Some("swarm_status" | "app_poll_run" | "app_kill_worker" | "swarm_open_blocks")
            )
        {
            if req.get("id").is_none() {
                continue;
            }
            if let Err(err) = tx.try_send(req) {
                let req = match err {
                    mpsc::TrySendError::Full(req) => req,
                    mpsc::TrySendError::Disconnected(_) => {
                        return Err(io::Error::other("MCP worker queue closed"))
                    }
                };
                let id = req.get("id").unwrap().to_json_string();
                send(format!(
                    r#"{{"jsonrpc":"2.0","id":{id},"error":{{"code":-32000,"message":"MCP tool queue full, retry later"}}}}"#
                ))?;
            }
        } else if let Some(response) = handle_rpc_request(config, &req) {
            send(response)?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_parser_handles_nested_mcp_request() {
        let raw = r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"swarm_list_runs","arguments":{"flag":true,"n":42,"arr":["a","b\"c"]}}}"#;
        let parsed = parse_json(raw).unwrap();
        assert_eq!(
            parsed.get("method").and_then(JsonVal::as_str),
            Some("tools/call")
        );
        assert_eq!(
            parsed
                .get("params")
                .and_then(|p| p.get("arguments"))
                .and_then(|a| a.get("n"))
                .and_then(JsonVal::as_u64),
            Some(42)
        );
    }

    #[test]
    fn unique_run_ids_do_not_repeat_within_one_second() {
        let stamp = 1_700_000_000;
        let ids: std::collections::BTreeSet<String> =
            (0..1000).map(|_| unique_run_id("swarm-", stamp)).collect();
        assert_eq!(ids.len(), 1000, "run ids repeated within one second");
        for id in &ids {
            assert!(id.starts_with("swarm-"), "bad start run id {id}");
            assert!(id.contains("1700000000"), "run id lost its timestamp: {id}");
        }
    }

    #[test]
    fn resume_run_ids_keep_their_prefix_and_stay_distinct() {
        let stamp = 1_700_000_000;
        let ids: std::collections::BTreeSet<String> = (0..1000)
            .map(|_| unique_run_id("swarm-resume-", stamp))
            .collect();
        assert_eq!(ids.len(), 1000, "resume run ids repeated within one second");
        for id in &ids {
            assert!(
                id.starts_with("swarm-resume-1700000000-"),
                "bad resume run id {id}"
            );
        }
        // A start id never collides with a resume id.
        assert!(!unique_run_id("swarm-", stamp).starts_with("swarm-resume-"));
    }

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("swarm-mcp-{tag}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn git_in(repo: &Path, args: &[&str]) -> String {
        crate::process::git(repo, args).unwrap()
    }

    /// A repo on its default branch with one commit adding `a.txt`.
    fn init_repo(root: &Path) -> PathBuf {
        let repo = root.join("repo");
        fs::create_dir_all(&repo).unwrap();
        git_in(&repo, &["init", "--quiet"]);
        git_in(&repo, &["config", "user.name", "Test"]);
        git_in(&repo, &["config", "user.email", "test@localhost"]);
        git_in(&repo, &["config", "commit.gpgsign", "false"]);
        fs::write(repo.join("a.txt"), "alpha\n").unwrap();
        git_in(&repo, &["add", "--all"]);
        git_in(&repo, &["commit", "--quiet", "-m", "base"]);
        repo
    }

    fn call(root: &Path, tool: &str, args: &str) -> (bool, String, JsonVal) {
        let config = McpConfig {
            data_dir: root.join("data"),
            app_html_path: None,
        };
        let (is_error, text, structured) =
            handle_tool_call(&config, tool, &parse_json(args).unwrap());
        (is_error, text, parse_json(&structured).unwrap())
    }

    /// Record `run_dir` the way `swarm_start` does, so tools accept it.
    fn track(root: &Path, run_dir: &Path) {
        append_tracked_run(
            &root.join("data"),
            &TrackedRun {
                run_id: "swarm-test".to_owned(),
                branch: "integration/demo".to_owned(),
                repo: String::new(),
                run_dir: run_dir.display().to_string(),
                pid: 0,
                started_unix: 1,
            },
        )
        .unwrap();
    }

    fn quoted(path: &Path) -> String {
        format!("\"{}\"", json_escape(&path.display().to_string()))
    }

    #[test]
    fn swarm_plan_analyzes_inline_tasks_with_dependencies() {
        let tmp = TempDir::new("plan");
        let repo = init_repo(&tmp.0);
        let args = format!(
            r#"{{"repo":{},"tasks":[{{"name":"schema","prompt":"Edit `a.txt`."}},{{"name":"api","prompt":"Use it.","depends_on":["schema"]}}]}}"#,
            quoted(&repo)
        );
        let (is_error, text, structured) = call(&tmp.0, "swarm_plan", &args);
        assert!(!is_error, "{text}");
        assert!(text.contains("Swarm plan for"));
        let waves = structured.get("waves").unwrap().to_json_string();
        assert_eq!(waves, r#"[["schema"],["api"]]"#);

        let (is_error, text, _) = call(&tmp.0, "swarm_plan", r#"{"repo":"/nowhere"}"#);
        assert!(is_error, "{text}");
    }

    #[test]
    fn swarm_plan_recommends_strict_landing_for_large_overlap_with_dependencies() {
        let tmp = TempDir::new("plan-overlap");
        let repo = init_repo(&tmp.0);
        let args = format!(
            r#"{{"repo":{},"tasks":[
                {{"name":"a","prompt":"Edit a.txt"}},
                {{"name":"b","prompt":"Edit a.txt","depends_on":["a"]}},
                {{"name":"c","prompt":"Edit a.txt"}},
                {{"name":"d","prompt":"Edit a.txt"}},
                {{"name":"e","prompt":"Edit a.txt"}}
            ]}}"#,
            quoted(&repo)
        );
        let (is_error, text, structured) = call(&tmp.0, "swarm_plan", &args);
        assert!(!is_error, "{text}");
        assert!(text.contains("--profile strict --land"), "{text}");
        assert_eq!(
            structured
                .get("recommended_run_args")
                .unwrap()
                .to_json_string(),
            r#"["--profile","strict","--land","--gate-lanes","1"]"#
        );
    }

    #[test]
    fn p0_mcp_effort_schema_and_task_files_agree() {
        for tool in ["swarm_start", "swarm_plan"] {
            let args = |value: &str| {
                parse_json(&format!(
                    r#"{{"repo":"/repo","tasks":[{{"name":"task","prompt":"work","effort":{value}}}]}}"#
                )).unwrap()
            };
            for level in ["low", "medium", "HIGH", "xhigh", "max"] {
                let input = args(&format!(r#""{level}""#));
                validate_tool_args(tool, &input).unwrap();
                let task = input.get("tasks").unwrap().as_arr().unwrap()[0]
                    .as_obj()
                    .unwrap();
                let rendered = render_task_file(task, "work", &[]).unwrap();
                let (meta, body) = crate::dag::parse_task_frontmatter(&rendered);
                assert_eq!(meta.effort, Some(level.to_ascii_lowercase()));
                assert_eq!(body.trim(), "work");
            }
            for bad in [r#""turbo""#, r#""""#, "3", "null", r#""high\nrunner: sh""#] {
                let input = args(bad);
                assert!(validate_tool_args(tool, &input)
                    .unwrap_err()
                    .contains("effort"));
                let task = input.get("tasks").unwrap().as_arr().unwrap()[0]
                    .as_obj()
                    .unwrap();
                assert!(render_task_file(task, "work", &[]).is_err());
            }
        }
    }

    #[test]
    fn p0_mcp_registry_rejects_injection_before_writes() {
        let tmp = TempDir::new("registry-fields");
        for extra in [
            r#""repo":"bad\tpath""#,
            r#""repo":"repo","branch":"bad\nrow""#,
            r#""repo":"repo","run_dir":"bad\rdir""#,
        ] {
            let args = format!(
                r#"{{{extra},"tasks":[{{"name":"a","prompt":"work"}}],"test_cmd":"true","runner":["true"]}}"#
            );
            let (failed, message, _) = call(&tmp.0, "swarm_start", &args);
            assert!(failed && message.contains("control character"), "{message}");
        }
        let mut run = TrackedRun::parse("test\tmain\trepo\t/run\t1\t2").unwrap();
        run.run_id.push('\t');
        assert!(append_tracked_run(&tmp.0.join("data"), &run).is_err());
        assert!(!tmp.0.join("data").exists());
        assert!(TrackedRun::parse("test\tmain\trepo\t/run\t1\t2\textra").is_none());
        assert!(TrackedRun::parse("test\tmain\trepo\t/run\tbad\t2").is_none());
    }

    #[test]
    fn p0_mcp_registry_rejects_links_unsafe_modes_and_large_files() {
        use std::os::unix::fs::symlink;
        let tmp = TempDir::new("registry-links");
        let dir = tmp.0.join("data");
        prepare_data_dir(&dir).unwrap();
        assert_eq!(fs::metadata(&dir).unwrap().mode() & 0o777, 0o700);
        let alias = tmp.0.join("alias");
        symlink(&dir, &alias).unwrap();
        assert!(prepare_data_dir(&alias).is_err());
        assert!(prepare_data_dir(&alias.join(".")).is_err());
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o777)).unwrap();
        assert!(prepare_data_dir(&dir).is_err());
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        let victim = tmp.0.join("victim");
        let row = "test\tmain\trepo\t/run\t1\t2";
        fs::write(&victim, row).unwrap();
        let run = TrackedRun::parse(row).unwrap();
        for path in [dir.join("runs.tsv.lock"), registry_path(&dir)] {
            symlink(&victim, &path).unwrap();
            assert!(append_tracked_run(&dir, &run).is_err());
            assert_eq!(fs::read_to_string(&victim).unwrap(), row);
            fs::remove_file(path).unwrap();
        }
        fs::File::create(registry_path(&dir))
            .unwrap()
            .set_len(MAX_REGISTRY_BYTES + 1)
            .unwrap();
        assert!(read_registry(&dir).is_err());
        assert!(append_tracked_run(&dir, &run).is_err());
    }

    #[test]
    fn p0_mcp_concurrent_writers_replace_registry_atomically() {
        let tmp = TempDir::new("registry-writers");
        let dir = tmp.0.join("data");
        let first = TrackedRun::parse("test\tmain\trepo\t/run\t1\t2").unwrap();
        append_tracked_run(&dir, &first).unwrap();
        let old = fs::File::open(registry_path(&dir)).unwrap();
        std::thread::scope(|scope| {
            for i in 0..8 {
                let dir = &dir;
                let run = TrackedRun {
                    run_id: format!("run-{i}"),
                    ..first.clone()
                };
                scope.spawn(move || append_tracked_run(dir, &run).unwrap());
            }
        });
        assert_ne!(
            old.metadata().unwrap().ino(),
            fs::metadata(registry_path(&dir)).unwrap().ino()
        );
        let ids: std::collections::BTreeSet<_> = read_registry(&dir)
            .unwrap()
            .lines()
            .map(|line| TrackedRun::parse(line).unwrap().run_id)
            .collect();
        assert_eq!(ids.len(), 9);
    }

    #[test]
    fn swarm_start_writes_frontmatter_that_dag_parses() {
        let tmp = TempDir::new("frontmatter");
        let tasks = parse_json(
            r#"[{"name":"schema","prompt":"Build schema."},
                {"name":"api","prompt":"Build API.","depends_on":["schema"],"model":"opus","runner":["claude","-p","it's here"]},
                {"name":"docs","prompt":"Write docs."},
                {"name":"ui","prompt":"---\nbudget_usd: 2\n---\nBuild UI.","depends_on":"api"}]"#,
        )
        .unwrap();
        let paths = write_task_files(tasks.as_arr().unwrap(), &tmp.0).unwrap();
        let metas = crate::dag::load_task_metas(&paths).unwrap();
        assert_eq!(metas[0].name.as_deref(), Some("schema"));
        assert_eq!(metas[1].depends_on, ["schema"]);
        assert_eq!(metas[1].model.as_deref(), Some("opus"));
        assert_eq!(
            metas[1].runner.as_ref().unwrap(),
            &["claude", "-p", "it's here"]
        );
        assert_eq!(fs::read_to_string(&paths[2]).unwrap(), "Write docs.");
        assert_eq!(metas[3].depends_on, ["api"]);
        assert_eq!(metas[3].budget_usd, Some(2.0));
        assert!(crate::dag::TaskDag::from_metas(&metas, &paths).is_ok());

        let injected =
            parse_json(r#"[{"name":"x","prompt":"p","model":"a\nrunner: sh"}]"#).unwrap();
        assert!(write_task_files(injected.as_arr().unwrap(), &tmp.0).is_err());
    }

    #[test]
    fn inline_tasks_reject_swapped_frontmatter_names() {
        let input = parse_json(
            r#"[{"name":"docs","prompt":"---\nname: schema\n---\nWrite docs."},
                {"name":"schema","prompt":"---\nname: docs\n---\nDefine schema."},
                {"name":"api","prompt":"Build API.","depends_on":["schema"]}]"#,
        )
        .unwrap();
        let error = check_inline_tasks(input.as_arr().unwrap()).unwrap_err();
        assert!(error.contains("tasks[0].name"), "{error}");
        assert!(
            error.contains("docs") && error.contains("schema"),
            "{error}"
        );
    }

    #[test]
    fn matching_frontmatter_names_preserve_inline_dependencies() {
        let tmp = TempDir::new("inline-matching-names");
        let input = parse_json(
            r#"[{"name":"docs","prompt":"---\nname: docs\n---\nWrite docs."},
                {"name":"schema","prompt":"---\nname: schema\n---\nDefine schema."},
                {"name":"api","prompt":"Build API.","depends_on":["schema"]}]"#,
        )
        .unwrap();
        let tasks = input.as_arr().unwrap();
        check_inline_tasks(tasks).unwrap();
        let paths = write_task_files(tasks, &tmp.0).unwrap();
        let metas = crate::dag::load_task_metas(&paths).unwrap();
        let dag = crate::dag::TaskDag::from_metas(&metas, &paths).unwrap();
        assert_eq!(dag.dependencies_of(2), &[1]);
    }

    #[test]
    fn inline_dependency_name_wins_over_generated_file_stem() {
        let tmp = TempDir::new("inline-stem-collision");
        let input = parse_json(
            r#"[{"name":"api docs","prompt":"Write docs."},
                {"name":"1-api-docs","prompt":"Define API."},
                {"name":"client","prompt":"Build client.","depends_on":["1-api-docs"]}]"#,
        )
        .unwrap();
        let tasks = input.as_arr().unwrap();
        check_inline_tasks(tasks).unwrap();
        let paths = write_task_files(tasks, &tmp.0).unwrap();
        let metas = crate::dag::load_task_metas(&paths).unwrap();
        assert_eq!(metas[0].name.as_deref(), Some("api docs"));
        let dag = crate::dag::TaskDag::from_metas(&metas, &paths).unwrap();
        assert_eq!(dag.dependencies_of(2), &[1]);
    }

    #[test]
    fn saved_task_resolves_plain_inline_prerequisite_by_name() {
        let tmp = TempDir::new("saved-task-dependency");
        let api = tmp.0.join("api.md");
        fs::write(&api, "---\ndepends_on: [schema]\n---\nBuild API.").unwrap();
        let tasks = [
            parse_json(r#"{"name":"schema","prompt":"Define schema."}"#).unwrap(),
            JsonVal::Str(api.display().to_string()),
        ];
        let paths = write_task_files(&tasks, &tmp.0).unwrap();
        let metas = crate::dag::load_task_metas(&paths).unwrap();
        let dag = crate::dag::TaskDag::from_metas(&metas, &paths).unwrap();
        assert_eq!(dag.dependencies_of(1), &[0]);
    }

    #[test]
    fn prompt_dependencies_resolve_inline_names_before_positional_aliases() {
        let tmp = TempDir::new("prompt-dependencies");
        let tasks = parse_json(
            r#"[{"name":"docs","prompt":"Write docs."},
                {"name":"agent-1","prompt":"Build schema."},
                {"name":"api","prompt":"---\ndepends_on: [agent-1]\n---\nBuild API."}]"#,
        )
        .unwrap();
        let paths = write_task_files(tasks.as_arr().unwrap(), &tmp.0).unwrap();
        let metas = crate::dag::load_task_metas(&paths).unwrap();
        let dag = crate::dag::TaskDag::from_metas(&metas, &paths).unwrap();
        assert_eq!(dag.dependencies_of(2), &[1]);
    }

    #[test]
    fn inline_task_accept_and_budget_round_trip() {
        let tmp = TempDir::new("inline-task-accept");
        let tasks = parse_json(
            r#"[{"name":"api","prompt":"Build API.","accept":"cargo test -p api 2>&1 | grep -q 'ok. [1-9]' && test -f \"a b.txt\"","budget_usd":1.5}]"#,
        )
        .unwrap();
        let paths = write_task_files(tasks.as_arr().unwrap(), &tmp.0).unwrap();
        let metas = crate::dag::load_task_metas(&paths).unwrap();
        assert_eq!(
            metas[0].accept.as_deref(),
            Some("cargo test -p api 2>&1 | grep -q 'ok. [1-9]' && test -f \"a b.txt\"")
        );
        assert_eq!(metas[0].budget_usd, Some(1.5));
    }

    #[test]
    fn inline_task_accept_alone_gets_frontmatter() {
        let tmp = TempDir::new("inline-task-accept-only");
        let tasks = parse_json(
            r#"[{"name":"lint","prompt":"Lint.","accept":"test -f README.md"},
                {"name":"plain","prompt":"Plain.","accept":"  "}]"#,
        )
        .unwrap();
        let paths = write_task_files(tasks.as_arr().unwrap(), &tmp.0).unwrap();
        let metas = crate::dag::load_task_metas(&paths).unwrap();
        assert_eq!(metas[0].name.as_deref(), Some("lint"));
        assert_eq!(metas[0].accept.as_deref(), Some("test -f README.md"));
        // A blank accept is the same as a missing one: no frontmatter is added.
        assert_eq!(fs::read_to_string(&paths[1]).unwrap(), "Plain.");
    }

    #[test]
    fn inline_task_accept_refuses_newlines_and_quoted_commands() {
        let tmp = TempDir::new("inline-task-accept-bad");
        let newline =
            parse_json(r#"[{"name":"bad","prompt":"p","accept":"make test\nrm -rf x"}]"#).unwrap();
        let err = write_task_files(newline.as_arr().unwrap(), &tmp.0).unwrap_err();
        assert!(err.contains("bad") && err.contains("accept"), "{err}");

        let quoted =
            parse_json(r#"[{"name":"quoted","prompt":"p","accept":"\"test -f a\""}]"#).unwrap();
        let err = write_task_files(quoted.as_arr().unwrap(), &tmp.0).unwrap_err();
        assert!(err.contains("quoted"), "{err}");
        assert!(
            err.contains("cannot be written as one frontmatter line"),
            "{err}"
        );
    }

    #[test]
    fn inline_task_accept_refuses_bad_budget() {
        let tmp = TempDir::new("inline-task-budget-bad");
        for raw in [
            r#"[{"name":"neg","prompt":"p","budget_usd":-1}]"#,
            r#"[{"name":"str","prompt":"p","budget_usd":"1.5"}]"#,
        ] {
            let tasks = parse_json(raw).unwrap();
            let err = write_task_files(tasks.as_arr().unwrap(), &tmp.0).unwrap_err();
            assert!(err.contains("budget_usd"), "{err}");
        }
    }

    #[test]
    fn inline_task_accept_refuses_prompt_frontmatter_conflict() {
        let tmp = TempDir::new("inline-task-accept-conflict");
        let tasks = parse_json(
            r#"[{"name":"dup","prompt":"---\naccept: test -f a\n---\nBody.","accept":"test -f b"}]"#,
        )
        .unwrap();
        let err = write_task_files(tasks.as_arr().unwrap(), &tmp.0).unwrap_err();
        assert!(err.contains("dup") && err.contains("accept"), "{err}");
    }

    #[test]
    fn inline_task_accept_is_listed_for_start_and_plan() {
        let tools = parse_json(tools_list_json()).unwrap();
        let list = tools.get("tools").and_then(JsonVal::as_arr).unwrap();
        for name in ["swarm_start", "swarm_plan"] {
            let tool = list
                .iter()
                .find(|t| t.get("name").and_then(JsonVal::as_str) == Some(name))
                .unwrap();
            let schema = tool.get("inputSchema").unwrap();
            let tasks = schema
                .get("properties")
                .and_then(|p| p.get("tasks"))
                .unwrap();
            let description = tasks.get("description").and_then(JsonVal::as_str).unwrap();
            assert!(description.contains("budget_usd"), "{name}: {description}");
            let item = tasks
                .get("items")
                .and_then(|i| i.get("oneOf"))
                .and_then(JsonVal::as_arr)
                .and_then(|one| one.get(1))
                .and_then(|o| o.get("properties"))
                .unwrap();
            assert!(item.get("accept").is_some(), "{name}");
            assert!(item.get("budget_usd").is_some(), "{name}");
        }
    }

    #[test]
    fn swarm_start_forwards_budget_and_affected_tests() {
        let args = parse_json(r#"{"max_cost_usd":2.5,"affected_tests":true}"#).unwrap();
        assert_eq!(
            optional_run_flags(&args).unwrap(),
            ["--max-cost-usd", "2.5", "--affected-tests"]
        );
        assert!(optional_run_flags(&parse_json("{}").unwrap())
            .unwrap()
            .is_empty());
        let bad = parse_json(r#"{"max_cost_usd":-1}"#).unwrap();
        assert!(optional_run_flags(&bad).is_err());
    }

    #[test]
    fn swarm_start_forwards_gate_cache_and_trunk_sync() {
        let args = parse_json(
            r#"{"gate_cache":true,"gate_cache_dir":"/tmp/gc","sync_trunk":"origin/main"}"#,
        )
        .unwrap();
        assert_eq!(
            optional_run_flags(&args).unwrap(),
            [
                "--gate-cache",
                "--gate-cache-dir",
                "/tmp/gc",
                "--sync-trunk",
                "origin/main"
            ]
        );
        let wrapped = parse_json(r#"{"gate_wrapper":"srt --settings s.json"}"#).unwrap();
        assert_eq!(
            optional_run_flags(&wrapped).unwrap(),
            ["--gate-wrapper", "srt --settings s.json"]
        );
        let off = parse_json(r#"{"gate_cache":false}"#).unwrap();
        assert!(optional_run_flags(&off).unwrap().is_empty());
        for bad in [r#"{"gate_cache_dir":""}"#, r#"{"sync_trunk":7}"#] {
            let args = parse_json(bad).unwrap();
            assert!(optional_run_flags(&args).is_err(), "{bad}");
        }
    }

    #[test]
    fn swarm_start_forwards_v02_flags() {
        let args = parse_json(
            r#"{"fast_test":"./verify fast","publish_policy":"ff-clean","protect_mode":"identity","max_builds":2,"max_train_size":4,"disk_floor_gb":10.5,"train":true,"exclusive_gate":true,"use_slots":false,"use_governor":false,"use_broker":false}"#,
        )
        .unwrap();
        assert_eq!(
            optional_run_flags(&args).unwrap(),
            vec![
                "--fast-test",
                "./verify fast",
                "--publish-policy",
                "ff-clean",
                "--protect-mode",
                "identity",
                "--max-builds",
                "2",
                "--max-train-size",
                "4",
                "--disk-floor-gb",
                "10.5",
                "--train",
                "--exclusive-gate",
                "--no-slots",
                "--no-governor",
                "--no-broker",
            ]
        );
    }

    #[test]
    fn positional_arguments_cannot_be_read_as_flags() {
        let tmp = TempDir::new("flags");
        let repo = init_repo(&tmp.0);
        for (key, value) in [
            ("repo", "--land"),
            ("branch", "--auto-merge"),
            ("run_dir", "--prune-workspaces"),
            ("test_cmd", "--no-slots"),
            ("branch", " -x"),
        ] {
            let mut fields = vec![
                ("repo", repo.display().to_string()),
                ("branch", "integration/x".to_owned()),
                ("run_dir", tmp.0.join("run-x").display().to_string()),
                ("test_cmd", "true".to_owned()),
            ];
            fields.retain(|(k, _)| *k != key);
            fields.push((key, value.to_owned()));
            let body: Vec<String> = fields
                .iter()
                .map(|(k, v)| format!("\"{k}\":\"{}\"", json_escape(v)))
                .collect();
            let args = format!(
                r#"{{{},"tasks":[{{"name":"a","prompt":"do it"}}],"runner":["true"]}}"#,
                body.join(",")
            );
            let (is_error, text, _) = call(&tmp.0, "swarm_start", &args);
            assert!(
                is_error && text.contains("must not start with '-'"),
                "{key}={value}: {text}"
            );
        }
        let args = format!(
            r#"{{"repo":{},"test_cmd":"true","tasks":["--land"],"runner":["true"]}}"#,
            quoted(&repo)
        );
        let (is_error, text, _) = call(&tmp.0, "swarm_start", &args);
        assert!(
            is_error && text.contains("task path must not start"),
            "{text}"
        );
        assert!(!tmp.0.join("run-x").exists());
        let args = format!(r#"{{"repo":{},"branch":"--force"}}"#, quoted(&repo));
        for tool in ["swarm_merge", "app_merge_run"] {
            let (is_error, text, _) = call(&tmp.0, tool, &args);
            assert!(
                is_error && text.contains("must not start with '-'"),
                "{text}"
            );
        }
    }

    #[test]
    fn app_worker_controls_act_on_agents_and_reject_unsafe_ids() {
        let tmp = TempDir::new("control");
        let run_dir = tmp.0.join("run");
        let agent_dir = run_dir.join("agent-1");
        fs::create_dir_all(&agent_dir).unwrap();

        let args = format!(
            r#"{{"run_dir":{},"agent":"agent-1","hint":"try again"}}"#,
            quoted(&run_dir)
        );
        // A directory this server never started is not acted on, however it
        // is spelled.
        let stray = tmp.0.join("stray");
        fs::create_dir_all(stray.join("agent-1")).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&stray, tmp.0.join("link")).unwrap();
        for tool in [
            "app_rescue_worker",
            "app_kill_worker",
            "app_poll_run",
            "swarm_status",
            "swarm_pr",
            "swarm_resume",
            "app_set_worker",
        ] {
            for dir in [
                run_dir.clone(),
                stray.clone(),
                tmp.0.join("link"),
                tmp.0.join("data/../stray"),
                tmp.0.join("missing"),
            ] {
                // Each tool gets only the arguments it takes.
                let extra = match tool {
                    "app_rescue_worker" | "app_kill_worker" => r#","agent":"agent-1""#,
                    "app_set_worker" => r#","worker":"x","version":"1""#,
                    _ => "",
                };
                let args = format!(r#"{{"run_dir":{}{extra}}}"#, quoted(&dir));
                let (is_error, text, _) = call(&tmp.0, tool, &args);
                assert!(
                    is_error && text.contains("not a run this server started"),
                    "{tool} {}: {text}",
                    dir.display()
                );
            }
        }
        assert!(!crate::control::is_worker_killed(&stray.join("agent-1")));
        assert!(!crate::control::is_worker_killed(&agent_dir));
        assert_eq!(crate::control::consume_rescue_request(&agent_dir), None);
        track(&tmp.0, &run_dir);
        let (is_error, text, reply) = call(&tmp.0, "app_rescue_worker", &args);
        assert!(!is_error, "{text}");
        assert_eq!(
            reply.get("rescue_requested").and_then(JsonVal::as_bool),
            Some(true)
        );
        assert_eq!(
            crate::control::consume_rescue_request(&agent_dir).as_deref(),
            Some("try again")
        );

        // A kill takes no hint.
        let (is_error, text, _) = call(&tmp.0, "app_kill_worker", &args);
        assert!(
            is_error && text.contains("unknown argument \"hint\""),
            "{text}"
        );
        assert!(!crate::control::is_worker_killed(&agent_dir));
        let args = format!(r#"{{"run_dir":{},"agent":"agent-1"}}"#, quoted(&run_dir));
        let (is_error, text, reply) = call(&tmp.0, "app_kill_worker", &args);
        assert!(!is_error, "{text}");
        assert_eq!(reply.get("killed").and_then(JsonVal::as_bool), Some(true));
        assert_eq!(
            reply.get("agent").and_then(JsonVal::as_str),
            Some("agent-1")
        );
        assert_eq!(
            reply.get("message").and_then(JsonVal::as_str),
            Some(text.as_str())
        );
        assert!(crate::control::is_worker_killed(&agent_dir));

        for tool in ["app_kill_worker", "app_rescue_worker"] {
            for agent in ["..", "../run", "agent-1/..", "a b"] {
                let args = format!(r#"{{"run_dir":{},"agent":"{agent}"}}"#, quoted(&run_dir));
                let (is_error, text, _) = call(&tmp.0, tool, &args);
                assert!(
                    is_error && text.contains("invalid agent id"),
                    "{tool} {agent}: {text}"
                );
            }
            let (is_error, _, _) = call(&tmp.0, tool, r#"{"agent":"agent-1"}"#);
            assert!(is_error, "{tool}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn swarm_goal_writes_tasks_from_the_planner() {
        let tmp = TempDir::new("goal");
        let repo = init_repo(&tmp.0);
        let reply = tmp.0.join("reply.json");
        fs::write(
            &reply,
            r#"[{"name":"schema","prompt":"Edit `a.txt`."},{"name":"api","prompt":"Use it.","depends_on":["schema"]}]"#,
        )
        .unwrap();
        let args = format!(
            r#"{{"repo":{},"goal":"Ship it","runner":["cat",{}]}}"#,
            quoted(&repo),
            quoted(&reply)
        );
        let (is_error, text, plan) = call(&tmp.0, "swarm_goal", &args);
        assert!(!is_error, "{text}");
        assert!(text.contains("Sliced into 2 tasks"), "{text}");
        let out_dir = plan.get("out_dir").and_then(JsonVal::as_str).unwrap();
        assert!(Path::new(out_dir).starts_with(tmp.0.join("data").join("goals")));
        assert_eq!(fs::read_dir(out_dir).unwrap().count(), 2);

        let args = format!(r#"{{"repo":{},"goal":"x","max_tasks":0}}"#, quoted(&repo));
        let (is_error, text, _) = call(&tmp.0, "swarm_goal", &args);
        assert!(is_error && text.contains("max_tasks"), "{text}");
    }

    #[test]
    fn swarm_goal_single_task_skips_the_planner() {
        let tmp = TempDir::new("direct-goal");
        let repo = init_repo(&tmp.0);
        let args = format!(
            r#"{{"repo":{},"goal":"Edit a.txt","max_tasks":1,"runner":["false"]}}"#,
            quoted(&repo)
        );
        let (is_error, text, plan) = call(&tmp.0, "swarm_goal", &args);
        assert!(!is_error, "{text}");
        let tasks = plan.get("tasks").and_then(JsonVal::as_arr).unwrap();
        assert_eq!(tasks.len(), 1);
        assert_eq!(
            tasks[0].get("prompt").and_then(JsonVal::as_str),
            Some("Edit a.txt")
        );
    }

    #[test]
    fn app_block_diff_shows_commits_and_rejects_unsafe_refs() {
        let tmp = TempDir::new("diff");
        let repo = init_repo(&tmp.0);
        let sha = git_in(&repo, &["rev-parse", "HEAD"]);
        let args = format!(r#"{{"repo":{},"commit":"{sha}"}}"#, quoted(&repo));
        let (is_error, text, structured) = call(&tmp.0, "app_block_diff", &args);
        assert!(!is_error, "{text}");
        let diff = structured.get("diff").and_then(JsonVal::as_str).unwrap();
        assert!(diff.contains("+alpha"));

        // A commit missing from `repo` is read from the run's object store.
        let run_dir = tmp.0.join("run");
        fs::create_dir_all(&run_dir).unwrap();
        track(&tmp.0, &run_dir);
        git_in(
            &run_dir,
            &[
                "clone",
                "--quiet",
                "--bare",
                repo.to_str().unwrap(),
                "objects.git",
            ],
        );
        let empty = tmp.0.join("empty");
        fs::create_dir_all(&empty).unwrap();
        git_in(&empty, &["init", "--quiet"]);
        let args = format!(
            r#"{{"repo":{},"commit":"{sha}","run_dir":{}}}"#,
            quoted(&empty),
            quoted(&run_dir)
        );
        let (is_error, text, _) = call(&tmp.0, "app_block_diff", &args);
        assert!(!is_error, "{text}");

        for unsafe_ref in ["--exec=touch pwned", "-p", "HEAD", "abcd;ls", "abc"] {
            let args = format!(r#"{{"repo":{},"commit":"{unsafe_ref}"}}"#, quoted(&repo));
            let (is_error, text, _) = call(&tmp.0, "app_block_diff", &args);
            assert!(
                is_error && text.contains("hexadecimal"),
                "{unsafe_ref}: {text}"
            );
        }
    }

    #[test]
    fn app_block_diff_truncates_large_diffs() {
        let tmp = TempDir::new("clip");
        let repo = init_repo(&tmp.0);
        fs::write(repo.join("big.txt"), "é\n".repeat(MAX_DIFF_BYTES)).unwrap();
        git_in(&repo, &["add", "--all"]);
        git_in(&repo, &["commit", "--quiet", "-m", "big"]);
        let sha = git_in(&repo, &["rev-parse", "HEAD"]);
        let args = format!(r#"{{"repo":{},"commit":"{sha}"}}"#, quoted(&repo));
        let (is_error, text, _) = call(&tmp.0, "app_block_diff", &args);
        assert!(!is_error, "{text}");
        assert!(text.contains("[diff truncated"));
        assert!(text.len() <= MAX_DIFF_BYTES);
    }

    #[test]
    fn merge_surfaces_rollback_ref_and_pr_reports_it() {
        let tmp = TempDir::new("merge");
        let repo = init_repo(&tmp.0);
        let base = git_in(&repo, &["rev-parse", "HEAD"]);
        let target = git_in(&repo, &["symbolic-ref", "--short", "HEAD"]);
        git_in(&repo, &["checkout", "--quiet", "-b", "integration/demo"]);
        fs::write(repo.join("b.txt"), "beta\n").unwrap();
        git_in(&repo, &["add", "--all"]);
        git_in(&repo, &["commit", "--quiet", "-m", "feature"]);
        let tip = git_in(&repo, &["rev-parse", "HEAD"]);
        git_in(&repo, &["checkout", "--quiet", &target]);

        let run_dir = tmp.0.join("run");
        fs::create_dir_all(&run_dir).unwrap();
        track(&tmp.0, &run_dir);
        crate::lifecycle::save_run_manifest(
            &run_dir,
            &crate::lifecycle::RunManifest {
                repo: repo.clone(),
                branch: "integration/demo".to_owned(),
                base: base.clone(),
                test: "true".to_owned(),
                runner: vec!["sh".to_owned()],
                tasks: vec!["one.md".to_owned()],
            },
        )
        .unwrap();
        fs::write(
            run_dir.join("results.tsv"),
            format!("agent-1\taccepted\t0.1\t1.0\t0.0\t0.1\t0.1\t{tip}\t-\t0.0\n# published\trefs/heads/integration/demo\t{tip}\n"),
        )
        .unwrap();

        let poll = format!(r#"{{"run_dir":{}}}"#, quoted(&run_dir));
        let (_, _, before) = call(&tmp.0, "app_poll_run", &poll);
        assert!(before.get("rollback_ref").is_none());

        let args = format!(
            r#"{{"repo":{},"branch":"integration/demo","base":"{base}","run_dir":{}}}"#,
            quoted(&repo),
            quoted(&run_dir)
        );
        let (is_error, text, merged) = call(&tmp.0, "app_merge_run", &args);
        assert!(!is_error, "{text}");
        let expected = "refs/swarm/pre-merge/integration-demo";
        assert_eq!(merged.get("merged").and_then(JsonVal::as_bool), Some(true));
        assert_eq!(
            merged.get("rollback_ref").and_then(JsonVal::as_str),
            Some(expected)
        );

        let (_, _, after) = call(&tmp.0, "app_poll_run", &poll);
        assert!(after.get("runs").and_then(JsonVal::as_arr).is_some());
        assert_eq!(
            after.get("rollback_ref").and_then(JsonVal::as_str),
            Some(expected)
        );

        // This legacy publication lacks gate and goal evidence.
        let (is_error, text, status) = call(&tmp.0, "swarm_status", &poll);
        assert!(!is_error, "{text}");
        assert_eq!(
            status.get("goal_verdict").and_then(JsonVal::as_str),
            Some("unverified")
        );
        let (is_error, text, report) = call(&tmp.0, "swarm_pr", &poll);
        assert!(!is_error, "{text}");
        assert_eq!(report.get("goal_verdict"), status.get("goal_verdict"));
        assert!(text.contains(expected));
        assert_eq!(report.get("landed").and_then(JsonVal::as_u64), Some(1));
        assert_eq!(report.get("opened").and_then(JsonVal::as_bool), Some(false));
        assert_eq!(report.get("pr_url"), Some(&JsonVal::Null));
        assert_reporting_agreement(&tmp, &repo, &run_dir);
        assert_eq!(
            crate::inspection::public_run_status(&repo, &run_dir)
                .unwrap()
                .get("destination")
                .unwrap()
                .get("state")
                .and_then(JsonVal::as_str),
            Some("merged")
        );

        let (is_error, _, _) = call(&tmp.0, "swarm_pr", "{}");
        assert!(is_error);

        fs::write(run_dir.join("summary.json"), "{}").unwrap();
        let rollback = format!(
            r#"{{"repo":{},"rollback_ref":"{expected}"}}"#,
            quoted(&repo)
        );
        let (error, text, _) = call(&tmp.0, "swarm_rollback", &rollback);
        assert!(!error, "{text}");
        let (error, text, _) = call(&tmp.0, "swarm_status", &poll);
        assert!(
            !error && text.contains("Rolled back") && text.contains("refs/swarm/pre-rollback/"),
            "{text}"
        );
        let (_, _, pr) = call(&tmp.0, "swarm_pr", &poll);
        assert_eq!(pr.get("rollback_ref"), Some(&JsonVal::Null));
        assert_reporting_agreement(&tmp, &repo, &run_dir);
        assert_eq!(
            crate::inspection::public_run_status(&repo, &run_dir)
                .unwrap()
                .get("destination")
                .unwrap()
                .get("state")
                .and_then(JsonVal::as_str),
            Some("rolled_back")
        );
    }

    #[test]
    fn mcp_initialize_lists_tools_and_reads_ui_resource() {
        let cfg = McpConfig {
            data_dir: std::env::temp_dir().join(format!("swarm-mcp-unit-{}", std::process::id())),
            app_html_path: None,
        };
        let init = parse_json(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}"#).unwrap();
        let init_resp = handle_rpc_request(&cfg, &init).unwrap();
        assert!(init_resp.contains("\"resources\":{}"));
        assert!(init_resp.contains("\"tools\":{}"));

        let list = parse_json(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#).unwrap();
        let list_resp = handle_rpc_request(&cfg, &list).unwrap();
        assert!(list_resp.contains("swarm_open_blocks"));
        assert!(list_resp.contains("app_poll_run"));
        assert!(list_resp.contains("swarm_resume"));
        assert!(list_resp.contains("swarm_plan"));
        assert!(list_resp.contains("swarm_pr"));
        assert!(list_resp.contains("app_block_diff"));
        assert!(list_resp.contains("app_merge_run"));
        assert!(list_resp.contains("app_rollback_run"));
        assert!(list_resp.contains("swarm_goal"));
        assert!(list_resp.contains("swarm_verify"));
        assert!(list_resp.contains("swarm_init"));
        assert!(list_resp.contains("swarm_calibrate"));
        assert!(list_resp.contains("swarm_slots"));
        assert!(list_resp.contains("swarm_land_staged"));
        assert!(list_resp.contains("swarm_broker_status"));
        assert!(list_resp.contains("allow_test_changes"));
        assert!(list_resp.contains("app_kill_worker"));
        assert!(list_resp.contains("app_rescue_worker"));
        assert!(list_resp.contains("com.google.antigravity/ui"));
        let list_val = parse_json(&list_resp).unwrap();
        let listed_tools = list_val
            .get("result")
            .and_then(|r| r.get("tools"))
            .and_then(JsonVal::as_arr)
            .unwrap();
        let public_count = listed_tools
            .iter()
            .filter_map(|t| t.get("name").and_then(JsonVal::as_str))
            .filter(|name| name.starts_with("swarm_"))
            .count();
        assert_eq!(public_count, 16, "{list_resp}");

        let read = parse_json(
            r#"{"jsonrpc":"2.0","id":3,"method":"resources/read","params":{"uri":"ui://swarmspace/blocks.html"}}"#,
        )
        .unwrap();
        let read_resp = handle_rpc_request(&cfg, &read).unwrap();
        assert!(read_resp.contains("text/html;profile=mcp-app"));
        assert!(read_resp.contains("Swarm Blocks"));

        // Verify allow_test_changes renders cleanly into task frontmatter.
        let tasks = parse_json(
            r#"[{"name":"rework","prompt":"Update gameplay.","allow_test_changes":["Tests/OldTests.swift"]}]"#,
        )
        .unwrap();
        let task_dir = cfg.data_dir.join("allow-test-check");
        fs::create_dir_all(&task_dir).unwrap();
        let written = write_task_files(tasks.as_arr().unwrap(), &task_dir).unwrap();
        let content = fs::read_to_string(&written[0]).unwrap();
        assert!(
            content.contains("allow_test_changes: [Tests/OldTests.swift]"),
            "{content}"
        );

        // Verify swarm_broker_status returns cleanly when socket does not exist.
        let sock_missing = cfg.data_dir.join("missing-broker.sock");
        let (is_err, text, structured) = call(
            &cfg.data_dir,
            "swarm_broker_status",
            &format!(r#"{{"socket_path":"{}"}}"#, sock_missing.display()),
        );
        assert!(!is_err, "{text}");
        assert_eq!(
            structured.get("running").and_then(JsonVal::as_bool),
            Some(false)
        );

        let _ = fs::remove_dir_all(&cfg.data_dir);
    }

    fn rpc_config() -> McpConfig {
        McpConfig {
            data_dir: PathBuf::from("unused"),
            app_html_path: None,
        }
    }

    #[test]
    fn rpc_request_that_is_not_an_object_gets_invalid_request() {
        for raw in ["[1,2]", "42"] {
            let req = parse_json(raw).unwrap();
            let resp = handle_rpc_request(&rpc_config(), &req).expect("a reply");
            assert!(resp.contains("\"id\":null"), "{resp}");
            assert!(resp.contains("\"code\":-32600"), "{resp}");
        }
    }

    #[test]
    fn rpc_request_without_method_gets_invalid_request() {
        let req = parse_json(r#"{"jsonrpc":"2.0","id":7}"#).unwrap();
        let resp = handle_rpc_request(&rpc_config(), &req).expect("a reply");
        assert!(resp.contains("\"id\":7"), "{resp}");
        assert!(resp.contains("\"code\":-32600"), "{resp}");
        assert!(resp.contains("missing method field"), "{resp}");
        assert!(!resp.contains("method not found"), "{resp}");
    }

    #[test]
    fn p1_mcp_full_queue_still_serves_control_requests() {
        // No consumer: every background submission must get a busy reply.
        let (tx, _rx) = mpsc::sync_channel(0);
        let input = br#"{"id":1,"method":"tools/call","params":{"name":"swarm_verify"}}
{"id":2,"method":"ping"}
{"id":3,"method":"tools/call","params":{"name":"swarm_status","arguments":{"invalid":true}}}
{"id":4,"method":"tools/call","params":{"name":"app_poll_run","arguments":{"invalid":true}}}
{"id":5,"method":"tools/call","params":{"name":"app_kill_worker"}}
{"method":"tools/call","params":{"name":"swarm_verify"}}
"#;
        let replies = std::cell::RefCell::new(Vec::new());
        read_mcp_lines(&rpc_config(), &input[..], tx, &|line| {
            replies.borrow_mut().push(parse_json(&line).unwrap());
            Ok(())
        })
        .unwrap();
        let replies = replies.into_inner();
        assert_eq!(replies.len(), 5);
        assert_eq!(
            replies[0]
                .get("error")
                .unwrap()
                .get("code")
                .and_then(JsonVal::as_i64),
            Some(-32000)
        );
        for reply in &replies[1..] {
            assert!(reply.get("result").is_some(), "{reply:?}");
        }
    }

    #[test]
    fn p1_mcp_concurrent_responses_are_complete_and_drained_at_eof() {
        let mut input = String::new();
        for id in 0..MCP_QUEUE {
            input.push_str(&format!(
                r#"{{"id":{id},"method":"tools/call","params":{{"name":"unknown_{id}"}}}}"#
            ));
            input.push('\n');
        }
        let mut out = Vec::new();
        serve_mcp_lines(&rpc_config(), input.as_bytes(), &mut out).unwrap();
        let mut ids = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|line| {
                let reply = parse_json(line).unwrap();
                assert_eq!(
                    reply
                        .get("result")
                        .unwrap()
                        .get("isError")
                        .and_then(JsonVal::as_bool),
                    Some(true)
                );
                reply.get("id").unwrap().as_u64().unwrap()
            })
            .collect::<Vec<_>>();
        ids.sort_unstable();
        assert_eq!(ids, (0..MCP_QUEUE as u64).collect::<Vec<_>>());
    }

    #[test]
    fn p1_mcp_ping_passes_blocked_broker_and_malformed_reply_is_contained() {
        use std::os::unix::net::{UnixListener, UnixStream};
        let dir = if std::env::var_os("SWARM_SANDBOX").is_some() {
            let relative = PathBuf::from(format!("swm-rpc-{}", std::process::id()));
            fs::DirBuilder::new().mode(0o700).create(&relative).unwrap();
            TempDir(relative)
        } else {
            TempDir::new("rpc")
        };
        let path = dir.0.join("s");
        let listener = UnixListener::bind(&path).unwrap();
        let input = format!(
            r#"{{"id":1,"method":"tools/call","params":{{"name":"swarm_broker_status","arguments":{{"socket_path":{}}}}}}}
{{"id":2,"method":"ping"}}
"#,
            quoted(&path)
        );
        let (mut writer, reader) = UnixStream::pair().unwrap();
        reader
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        std::thread::scope(|scope| {
            scope.spawn(move || {
                serve_mcp_lines(&rpc_config(), input.as_bytes(), &mut writer).unwrap()
            });
            drop(listener.accept().unwrap()); // BrokerClient reachability probe
            let (mut stream, _) = listener.accept().unwrap();
            let mut command = String::new();
            io::BufReader::new(&stream).read_line(&mut command).unwrap();
            assert_eq!(command, "STATUS\n");
            let mut lines = io::BufReader::new(reader).lines();
            let ping = parse_json(&lines.next().unwrap().unwrap()).unwrap();
            assert_eq!(ping.get("id").unwrap().as_u64(), Some(2));
            stream.write_all(b"{},\"injected\":true\n").unwrap();
            let reply = parse_json(&lines.next().unwrap().unwrap()).unwrap();
            let result = reply.get("result").unwrap();
            assert_eq!(result.get("isError").unwrap().as_bool(), Some(true));
            assert!(result.get("injected").is_none());
            assert!(lines.next().is_none());
        });
    }

    #[test]
    fn p1_mcp_goal_branch_cannot_merge_without_run_dir() {
        let tmp = TempDir::new("goal-guard");
        let (repo, run, _, _) = published_run(&tmp, 1);
        save_manifest_extra(&run, "goal_session", "integration/demo").unwrap();
        for branch in ["integration/demo", "refs/heads/integration/demo"] {
            let args = format!(r#"{{"repo":{},"branch":"{branch}"}}"#, quoted(&repo));
            let (error, text, _) = call(&tmp.0, "swarm_merge", &args);
            assert!(error && text.contains("branch-only"), "{text}");
        }
        git_in(
            &repo,
            &["show-ref", "--verify", "refs/heads/integration/demo"],
        );
    }

    #[test]
    fn stdio_limits_frames_and_resynchronizes_at_the_next_newline() {
        let ping = br#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#;
        let mut input = ping.to_vec();
        input.resize(MCP_MAX_FRAME, b' ');
        input.push(b'\n');
        input.extend(std::iter::repeat_n(b'x', MCP_MAX_FRAME + 1));
        input.extend(ping); // This suffix still belongs to the rejected frame.
        input.push(b'\n');
        input.extend(ping);
        input.push(b'\n');
        input.extend(std::iter::repeat_n(b' ', MCP_MAX_FRAME * 2)); // EOF without LF
        let mut output = Vec::new();
        serve_mcp_lines(
            &rpc_config(),
            io::BufReader::with_capacity(997, &input[..]),
            &mut output,
        )
        .unwrap();
        let text = String::from_utf8(output).unwrap();
        let lines: Vec<_> = text.lines().collect();
        assert_eq!(lines.len(), 4, "{text}");
        for i in [0, 2] {
            assert!(lines[i].contains(r#""id":2,"result":{}"#), "{text}");
            assert!(
                lines[i + 1].contains(r#""id":null,"error":{"code":-32600"#),
                "{text}"
            );
        }
    }

    #[test]
    fn stdio_loop_answers_non_utf8_line_and_keeps_serving() {
        let input: &[u8] = b"\xff\xfe\n{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\"}\n";
        let mut out: Vec<u8> = Vec::new();
        serve_mcp_lines(&rpc_config(), input, &mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        let replies: Vec<&str> = text.lines().collect();
        assert_eq!(replies.len(), 2, "{text}");
        assert!(replies[0].contains("\"code\":-32700"), "{}", replies[0]);
        assert!(replies[0].contains("\"id\":null"), "{}", replies[0]);
        assert!(replies[1].contains("\"id\":2"), "{}", replies[1]);
        assert!(replies[1].contains("\"result\":{}"), "{}", replies[1]);
    }

    #[test]
    fn swarm_start_reports_repo_config_load_error() {
        let dir = TempDir::new("start-bad-config");
        let repo = dir.0.join("repo");
        fs::create_dir_all(&repo).unwrap();
        fs::write(
            repo.join("swarm.toml"),
            "[gate\nfull_cmd = \"unterminated\n",
        )
        .unwrap();
        let args = format!(
            r#"{{"repo":"{}","tasks":[{{"name":"a","prompt":"b"}}]}}"#,
            repo.display()
        );
        let (is_error, text, _) = call(&dir.0, "swarm_start", &args);
        assert!(is_error, "{text}");
        assert!(text.contains("invalid TOML"), "{text}");
        assert!(text.contains("swarm.toml"), "{text}");
        assert!(!text.contains("missing required argument"), "{text}");
    }

    fn flags_for(args: &str, cfg: Option<&SwarmConfig>) -> Result<Vec<String>, String> {
        start_run_flags(&parse_json(args).unwrap(), cfg)
    }

    #[test]
    fn swarm_start_refuses_values_swarm_run_would_reject() {
        for (args, key) in [
            (r#"{"jobs":0}"#, "jobs"),
            (r#"{"jobs":2.5}"#, "jobs"),
            (r#"{"jobs":"3"}"#, "jobs"),
            (r#"{"timeout":0}"#, "timeout"),
            (r#"{"test_timeout":0}"#, "test_timeout"),
            (r#"{"test_timeout":-4}"#, "test_timeout"),
            (r#"{"profile":"turbo"}"#, "profile"),
            (r#"{"profile":3}"#, "profile"),
            (r#"{"final_check":7}"#, "final_check"),
            (r#"{"post_merge":true}"#, "post_merge"),
        ] {
            let error = flags_for(args, None).unwrap_err();
            assert!(error.starts_with(key), "{args}: {error}");
        }
        // Blank hooks and a blank profile mean "not given".
        assert_eq!(
            flags_for(
                r#"{"final_check":"","post_merge":"  ","profile":"","jobs":3}"#,
                None
            )
            .unwrap(),
            [
                "--profile",
                "fast",
                "--timeout",
                "360",
                "--test-timeout",
                "240",
                "--jobs",
                "3"
            ]
        );
        assert_eq!(
            flags_for(
                r#"{"profile":"safe","timeout":50,"test_timeout":9,"final_check":"make check","post_merge":"make deploy"}"#,
                None
            )
            .unwrap(),
            [
                "--profile",
                "safe",
                "--timeout",
                "50",
                "--test-timeout",
                "9",
                "--final-check",
                "make check",
                "--post-merge",
                "make deploy"
            ]
        );
    }

    #[test]
    fn swarm_start_refuses_a_bad_value_before_it_writes_anything() {
        let tmp = TempDir::new("start-refused");
        let repo = init_repo(&tmp.0);
        for (extra, key) in [
            (r#""jobs":0"#, "jobs"),
            (r#""profile":"turbo""#, "profile"),
            (r#""protect_mode":"strict""#, "protect_mode"),
        ] {
            let args = format!(
                r#"{{"repo":{},"test_cmd":"true","tasks":[{{"name":"a","prompt":"do it"}}],"runner":["true"],{extra}}}"#,
                quoted(&repo)
            );
            let (is_error, text, _) = call(&tmp.0, "swarm_start", &args);
            assert!(is_error && text.contains(key), "{extra}: {text}");
            assert!(text.starts_with("swarm_start: "), "{text}");
        }
        assert!(!tmp.0.join("data").exists(), "a refused start left files");
    }

    #[test]
    fn swarm_start_always_bounds_a_worker() {
        // No swarm.toml: the documented 360 seconds.
        assert_eq!(default_worker_timeout_secs(None), 360);
        // With swarm.toml `swarm run` has no worker timeout of its own, so one
        // is still passed: four gate timeouts, and never under 30 minutes.
        let mut cfg = SwarmConfig::default();
        cfg.gate.timeout_s = 300;
        assert_eq!(flags_for("{}", Some(&cfg)).unwrap(), ["--timeout", "1800"]);
        cfg.gate.timeout_s = 900;
        assert_eq!(flags_for("{}", Some(&cfg)).unwrap(), ["--timeout", "3600"]);
        cfg.gate.timeout_s = u64::MAX;
        assert_eq!(default_worker_timeout_secs(Some(&cfg)), u64::MAX);
        // An explicit value still wins, and the gate timeout stays swarm.toml's.
        assert_eq!(
            flags_for(r#"{"timeout":75}"#, Some(&cfg)).unwrap(),
            ["--timeout", "75"]
        );
        let tools = parse_json(tools_list_json()).unwrap();
        let listed = tools.get("tools").and_then(JsonVal::as_arr).unwrap();
        let start = listed
            .iter()
            .find(|t| t.get("name").and_then(JsonVal::as_str) == Some("swarm_start"))
            .unwrap();
        let described = start
            .get("inputSchema")
            .and_then(|s| s.get("properties")?.get("timeout")?.get("description"))
            .and_then(JsonVal::as_str)
            .unwrap();
        assert!(described.contains("1800"), "{described}");
    }

    #[test]
    fn swarm_start_protect_mode_needs_protected_paths() {
        for mode in ["lines", "semantic", "strict"] {
            let alone = format!(r#"{{"protect_mode":"{mode}"}}"#);
            let error = flags_for(&alone, None).unwrap_err();
            assert!(
                error.contains("protect_mode") && error.contains("needs protect"),
                "{error}"
            );
            // swarm.toml supplies a mode but never the paths.
            assert!(flags_for(&alone, Some(&SwarmConfig::default())).is_err());
            let fast = format!(r#"{{"protect_mode":"{mode}","profile":"fast"}}"#);
            assert!(flags_for(&fast, None).is_err(), "{fast}");
            for ok in [
                format!(r#"{{"protect_mode":"{mode}","protect":"tests"}}"#),
                format!(r#"{{"protect_mode":"{mode}","profile":"safe"}}"#),
                format!(r#"{{"protect_mode":"{mode}","profile":"strict"}}"#),
            ] {
                assert!(flags_for(&ok, None).is_ok(), "{ok}");
            }
        }
        // identity compares test identities and needs no paths.
        assert!(flags_for(r#"{"protect_mode":"identity"}"#, None).is_ok());
        let args = parse_json(r#"{"protect":"tests","protect_mode":"strict"}"#).unwrap();
        assert_eq!(
            optional_run_flags(&args).unwrap(),
            ["--protect", "tests", "--protect-mode", "strict"]
        );
        assert!(optional_run_flags(&parse_json(r#"{"protect":""}"#).unwrap()).is_err());
        let tools = parse_json(tools_list_json()).unwrap();
        let listed = tools.get("tools").and_then(JsonVal::as_arr).unwrap();
        let start = listed
            .iter()
            .find(|t| t.get("name").and_then(JsonVal::as_str) == Some("swarm_start"))
            .unwrap();
        let properties = start.get("inputSchema").and_then(|s| s.get("properties"));
        assert!(properties.and_then(|p| p.get("protect")).is_some());
    }

    #[test]
    fn swarm_land_staged_chooses_among_several_tips_by_ref() {
        let tmp = TempDir::new("land-staged-ref");
        let repo = init_repo(&tmp.0);
        let branch = git_in(&repo, &["symbolic-ref", "--short", "HEAD"]);
        let mut tips = Vec::new();
        for run in ["run-a", "run-b"] {
            git_in(&repo, &["checkout", "--quiet", "-b", run, &branch]);
            fs::write(repo.join(format!("{run}.txt")), "work\n").unwrap();
            git_in(&repo, &["add", "--all"]);
            git_in(&repo, &["commit", "--quiet", "-m", run]);
            let sha = git_in(&repo, &["rev-parse", "HEAD"]);
            let staged = format!("refs/swarm/staged-runs/{run}/{branch}");
            git_in(&repo, &["update-ref", &staged, &sha]);
            tips.push((staged, sha));
        }
        git_in(&repo, &["checkout", "--quiet", &branch]);
        let base = format!("{{\"repo\":{}", quoted(&repo));

        // Nothing is picked silently, and the error names this tool's argument.
        let (is_error, text, _) = call(&tmp.0, "swarm_land_staged", &format!("{base}}}"));
        assert!(is_error, "{text}");
        assert!(text.contains("`ref` argument"), "{text}");
        assert!(!text.contains("--ref"), "{text}");
        assert!(
            text.contains(&tips[0].0) && text.contains(&tips[1].0),
            "{text}"
        );

        for bad in [r#""""#, r#""-x""#, "7"] {
            let (is_error, text, _) = call(
                &tmp.0,
                "swarm_land_staged",
                &format!("{base},\"ref\":{bad}}}"),
            );
            assert!(is_error && text.contains("ref must be"), "{bad}: {text}");
        }
        let (is_error, text, _) = call(
            &tmp.0,
            "swarm_land_staged",
            &format!("{base},\"ref\":\"refs/heads/run-a\"}}"),
        );
        assert!(is_error && text.contains("not a staged tip"), "{text}");

        let (is_error, text, structured) = call(
            &tmp.0,
            "swarm_land_staged",
            &format!("{base},\"ref\":\"{}\"}}", tips[0].0),
        );
        assert!(!is_error, "{text}");
        assert_eq!(git_in(&repo, &["rev-parse", &branch]), tips[0].1);
        // The tip left behind is reported, by name.
        assert!(
            text.contains("still wait") && text.contains(&tips[1].0),
            "{text}"
        );
        let remaining = structured
            .get("remaining")
            .and_then(JsonVal::as_arr)
            .unwrap();
        assert_eq!(remaining.len(), 1, "{text}");
        assert_eq!(
            remaining[0].get("ref").and_then(JsonVal::as_str),
            Some(tips[1].0.as_str())
        );
        assert_eq!(
            remaining[0].get("tip_sha").and_then(JsonVal::as_str),
            Some(tips[1].1.as_str())
        );
    }

    /// A directory in the real `/tmp`, removed on drop.
    struct TmpRun(PathBuf);

    impl TmpRun {
        fn new(tag: &str) -> Self {
            let dir = PathBuf::from(format!("/tmp/swarm-mcp-{tag}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir(&dir).unwrap();
            fs::write(dir.join("events.jsonl"), "").unwrap();
            fs::write(dir.join("results.tsv"), "").unwrap();
            Self(dir)
        }
    }

    impl Drop for TmpRun {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_run_directory_that_only_exists_in_tmp_is_listed_but_never_trusted() {
        let tmp = TempDir::new("tmp-discovery");
        let planted = TmpRun::new("planted");
        let dir = planted.0.display().to_string();
        let config = McpConfig {
            data_dir: tmp.0.join("data"),
            app_html_path: None,
        };
        assert!(confine_run_dir(&config, &dir).is_err());
        for tool in ["swarm_status", "app_poll_run", "swarm_resume", "swarm_pr"] {
            let (is_error, text, _) = call(
                &tmp.0,
                tool,
                &format!("{{\"run_dir\":{}}}", quoted(&planted.0)),
            );
            assert!(
                is_error && text.contains("not a run this server"),
                "{tool}: {text}"
            );
        }
        // It is not the default run either, however recently it was touched.
        let (_, text, structured) = call(&tmp.0, "swarm_status", "{}");
        assert!(!text.contains(&dir), "{text}");
        let listed = structured.get("runs").and_then(JsonVal::as_arr);
        assert!(
            listed.is_none_or(|runs| runs
                .iter()
                .all(|r| r.get("run_dir").and_then(JsonVal::as_str) != Some(dir.as_str()))),
            "{text}"
        );
        // It is still shown, marked as not usable.
        let (_, text, listed) = call(&tmp.0, "swarm_list_runs", "{}");
        assert!(listed.get("runs").and_then(JsonVal::as_arr).is_some());
        assert!(listed.get("state").is_none());
        let line = text.lines().find(|line| line.contains(&dir)).unwrap();
        assert!(line.contains("untracked"), "{line}");
    }

    #[test]
    fn tmp_discovery_skips_tracked_shared_and_linked_directories() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = TempDir::new("tmp-discovery-rules");
        let root = tmp.0.join("root");
        for name in ["swarm-mine", "swarm-tracked", "swarm-shared", "other"] {
            fs::create_dir_all(root.join(name)).unwrap();
            fs::write(root.join(name).join("results.tsv"), "").unwrap();
            fs::set_permissions(root.join(name), fs::Permissions::from_mode(0o755)).unwrap();
        }
        fs::create_dir_all(root.join("swarm-empty")).unwrap();
        fs::set_permissions(root.join("swarm-shared"), fs::Permissions::from_mode(0o777)).unwrap();
        std::os::unix::fs::symlink(root.join("swarm-mine"), root.join("swarm-link")).unwrap();
        // The tracked run is recorded under a different spelling of its path.
        let tracked = vec![TrackedRun {
            run_id: "t".to_owned(),
            branch: "b".to_owned(),
            repo: String::new(),
            run_dir: root.join("other/../swarm-tracked").display().to_string(),
            pid: 0,
            started_unix: 1,
        }];
        let found: Vec<String> = discover_untracked_runs(&root, &tracked)
            .into_iter()
            .map(|run| run.run_id)
            .collect();
        assert_eq!(found, ["swarm-mine"]);
    }

    #[test]
    fn swarm_start_gives_the_test_command_as_an_option() {
        let run_dir = Path::new("/tmp/run-x");
        assert_eq!(
            run_command_head("/repo", "integration/x", run_dir, Some("tasks/check.md")),
            [
                "run",
                "/repo",
                "integration/x",
                "/tmp/run-x",
                "--test",
                "tasks/check.md"
            ]
        );
        // Without one, `swarm run` reads [gate] full_cmd itself.
        assert_eq!(
            run_command_head("/repo", "integration/x", run_dir, None),
            ["run", "/repo", "integration/x", "/tmp/run-x"]
        );
    }

    #[test]
    fn swarm_start_refuses_what_swarm_run_refuses_before_it_writes_anything() {
        let tmp = TempDir::new("start-request");
        let repo = init_repo(&tmp.0);
        let plain = tmp.0.join("plain-dir");
        fs::create_dir_all(&plain).unwrap();
        let taken = tmp.0.join("taken");
        fs::create_dir_all(&taken).unwrap();
        let start = |repo: &Path, extra: &str| {
            let args = format!(
                r#"{{"repo":{},"test_cmd":"true","tasks":[{{"name":"a","prompt":"do it"}}],"runner":["true"]{extra}}}"#,
                quoted(repo)
            );
            call(&tmp.0, "swarm_start", &args)
        };
        let free = format!(r#","run_dir":{}"#, quoted(&tmp.0.join("run")));
        for (repo, extra, expected) in [
            (&plain, free.clone(), "plain-dir"),
            (&tmp.0.join("absent"), free.clone(), "absent"),
            (
                &repo,
                format!(r#"{free},"branch":"bad..name""#),
                "not a valid branch name",
            ),
            (
                &repo,
                format!(r#","run_dir":{}"#, quoted(&taken)),
                "already exists",
            ),
            (
                &repo,
                format!(r#"{free},"post_merge":"make deploy","auto_merge":false"#),
                "post_merge needs auto_merge",
            ),
            // The repository does not set swarm.autoMergeMain.
            (
                &repo,
                format!(r#"{free},"post_merge":"make deploy""#),
                "post_merge needs auto_merge",
            ),
        ] {
            let (is_error, text, _) = start(repo, &extra);
            assert!(is_error && text.contains(expected), "{extra}: {text}");
            assert!(text.starts_with("swarm_start: "), "{text}");
            assert!(text.contains("no run was created"), "{text}");
        }
        assert!(!tmp.0.join("data").exists(), "a refused start left files");
        assert!(!tmp.0.join("run").exists());

        // The same hook is accepted once a merge is asked for, and a blank
        // hook is no hook.
        let run_dir = tmp.0.join("run");
        let repo_text = repo.display().to_string();
        let missing = parse_json(r#"{"auto_merge":true}"#).unwrap();
        let err = check_start_request(&repo_text, "true", "integration/x", &run_dir, &missing)
            .unwrap_err();
        assert!(err.contains("final_check"), "{err}");
        for args in [
            r#"{"post_merge":"make deploy","auto_merge":true,"final_check":"make smoke"}"#,
            r#"{"post_merge":"  "}"#,
            "{}",
        ] {
            let args = parse_json(args).unwrap();
            check_start_request(&repo_text, "true", "integration/x", &run_dir, &args).unwrap();
        }
    }

    #[test]
    fn swarm_resume_refuses_a_hook_that_no_merge_would_run() {
        let tmp = TempDir::new("resume-request");
        let repo = init_repo(&tmp.0);
        let base = git_in(&repo, &["rev-parse", "HEAD"]);
        let run_dir = tmp.0.join("run");
        fs::create_dir_all(&run_dir).unwrap();
        track(&tmp.0, &run_dir);
        crate::lifecycle::save_run_manifest(
            &run_dir,
            &crate::lifecycle::RunManifest {
                repo: repo.clone(),
                branch: "integration/demo".to_owned(),
                base: base.clone(),
                test: "true".to_owned(),
                runner: vec!["sh".to_owned()],
                tasks: vec!["one.md".to_owned()],
            },
        )
        .unwrap();
        fs::write(
            run_dir.join("results.tsv"),
            format!("agent-1\taccepted\t0.1\t1.0\t0.0\t0.1\t0.1\t{base}\t-\t0.0\n"),
        )
        .unwrap();
        for extra in [
            r#""post_merge":"make deploy""#,
            r#""post_merge":"make deploy","auto_merge":false"#,
        ] {
            let args = format!(r#"{{"run_dir":{},{extra}}}"#, quoted(&run_dir));
            let (is_error, text, _) = call(&tmp.0, "swarm_resume", &args);
            assert!(is_error, "{extra}: {text}");
            assert!(text.starts_with("swarm_resume: post_merge needs"), "{text}");
            assert!(text.contains("nothing was resumed"), "{text}");
        }
        let args = format!(r#"{{"run_dir":{},"final_check":7}}"#, quoted(&run_dir));
        let (is_error, text, _) = call(&tmp.0, "swarm_resume", &args);
        assert!(is_error && text.contains("final_check must be"), "{text}");
        // Refused before a log was opened or a resumed run tracked.
        assert!(!tmp.0.join("data").join("logs").exists());
        let registry = fs::read_to_string(registry_path(&tmp.0.join("data"))).unwrap();
        assert_eq!(registry.lines().count(), 1, "{registry}");

        let missing = parse_json(r#"{"auto_merge":true,"final_check":" "}"#).unwrap();
        let err = check_resume_request(&run_dir, &repo, &missing).unwrap_err();
        assert!(err.contains("final_check"), "{err}");
        for args in [
            r#"{"post_merge":"make deploy","auto_merge":true,"final_check":"make smoke"}"#,
            r#"{"post_merge":"","final_check":" "}"#,
            "{}",
        ] {
            check_resume_request(&run_dir, &repo, &parse_json(args).unwrap()).unwrap();
        }
    }

    #[test]
    fn swarm_rollback_drops_later_commits_only_when_told_to() {
        let tmp = TempDir::new("rollback-later");
        let repo = init_repo(&tmp.0);
        let base = git_in(&repo, &["rev-parse", "HEAD"]);
        let target = git_in(&repo, &["symbolic-ref", "--short", "HEAD"]);
        git_in(&repo, &["checkout", "--quiet", "-b", "integration/demo"]);
        fs::write(repo.join("b.txt"), "beta\n").unwrap();
        git_in(&repo, &["add", "--all"]);
        git_in(&repo, &["commit", "--quiet", "-m", "feature"]);
        git_in(&repo, &["checkout", "--quiet", &target]);
        let args = format!(
            r#"{{"repo":{},"branch":"integration/demo","base":"{base}"}}"#,
            quoted(&repo)
        );
        let (is_error, text, merged) = call(&tmp.0, "swarm_merge", &args);
        assert!(!is_error, "{text}");
        let rollback_ref = merged
            .get("rollback_ref")
            .and_then(JsonVal::as_str)
            .unwrap();

        fs::write(repo.join("later.txt"), "later\n").unwrap();
        git_in(&repo, &["add", "--all"]);
        git_in(&repo, &["commit", "--quiet", "-m", "work after the merge"]);
        let later = git_in(&repo, &["rev-parse", "HEAD"]);

        let rollback = |extra: &str| {
            let args = format!(
                r#"{{"repo":{},"rollback_ref":"{rollback_ref}"{extra}}}"#,
                quoted(&repo)
            );
            call(&tmp.0, "swarm_rollback", &args)
        };
        // The refusal names the tool parameter, not the command-line flag.
        for extra in ["", r#","discard_later_commits":false"#] {
            let (is_error, text, _) = rollback(extra);
            assert!(is_error, "{text}");
            assert!(text.contains("work after the merge"), "{text}");
            assert!(text.contains("discard_later_commits set to true"), "{text}");
            assert!(!text.contains("--discard-later-commits"), "{text}");
            assert!(!text.contains("`swarm rollback`"), "{text}");
            assert_eq!(git_in(&repo, &["rev-parse", "HEAD"]), later);
        }
        let (is_error, text, _) = rollback(r#","discard_later_commits":"yes""#);
        assert!(is_error && text.contains("must be true or false"), "{text}");
        assert_eq!(git_in(&repo, &["rev-parse", "HEAD"]), later);

        let (is_error, text, done) = rollback(r#","discard_later_commits":true"#);
        assert!(!is_error, "{text}");
        assert!(text.contains("work after the merge"), "{text}");
        assert_eq!(git_in(&repo, &["rev-parse", "HEAD"]), base);
        assert_eq!(
            done.get("restored_sha").and_then(JsonVal::as_str),
            Some(base.as_str())
        );
        assert_eq!(
            done.get("previous_tip").and_then(JsonVal::as_str),
            Some(later.as_str())
        );
        assert_eq!(
            done.get("discarded_commits").and_then(JsonVal::as_u64),
            Some(1)
        );
        let saved = done.get("saved_ref").and_then(JsonVal::as_str).unwrap();
        assert!(saved.starts_with("refs/swarm/pre-rollback/"), "{saved}");
        assert!(tools_list_json().contains("\"discard_later_commits\""));
    }

    /// `swarm_start` arguments that are valid apart from `extra`.
    fn start_args(repo: &Path, extra: &str) -> String {
        format!(
            r#"{{"repo":{},"test_cmd":"true","tasks":[{{"name":"a","prompt":"do it"}}]{extra}}}"#,
            quoted(repo)
        )
    }

    #[test]
    fn a_runner_that_is_not_a_command_line_never_falls_back_to_the_default_runner() {
        let tmp = TempDir::new("runner-type");
        let repo = init_repo(&tmp.0);
        for bad in [
            r#""sh""#,
            "null",
            "[]",
            "[1,2]",
            r#"[""]"#,
            "true",
            r#"{"argv":["sh"]}"#,
        ] {
            let args = start_args(&repo, &format!(r#","runner":{bad}"#));
            let (is_error, text, _) = call(&tmp.0, "swarm_start", &args);
            assert!(is_error, "runner {bad}: {text}");
            assert!(text.starts_with("swarm_start: runner"), "{bad}: {text}");
            assert!(!text.contains("Started"), "{bad}: {text}");

            let args = format!(
                r#"{{"repo":{},"goal":"Ship it","runner":{bad}}}"#,
                quoted(&repo)
            );
            let (is_error, text, _) = call(&tmp.0, "swarm_goal", &args);
            assert!(
                is_error && text.starts_with("swarm_goal: runner"),
                "{bad}: {text}"
            );
        }
        // The same holds for the runner of one inline task.
        let args = format!(
            r#"{{"repo":{},"test_cmd":"true","runner":["true"],"tasks":[{{"name":"a","prompt":"p","runner":[]}}]}}"#,
            quoted(&repo)
        );
        let (is_error, text, _) = call(&tmp.0, "swarm_start", &args);
        assert!(is_error && text.contains("tasks[0].runner"), "{text}");
        // Nothing was written or started for any of them.
        assert!(!tmp.0.join("data").exists(), "a refused start left files");
    }

    #[test]
    fn arguments_of_the_wrong_type_and_unknown_arguments_are_refused_by_name() {
        let tmp = TempDir::new("arg-types");
        let repo = init_repo(&tmp.0);
        let repo_text = quoted(&repo);
        let start = |extra: &str| start_args(&repo, &format!(r#","runner":["true"]{extra}"#));
        for (tool, args, expected) in [
            (
                "swarm_start",
                start(r#","auto_merge":"yes""#),
                "auto_merge must be true or false",
            ),
            (
                "swarm_start",
                start(r#","unknown_arg":true"#),
                "unknown argument \"unknown_arg\"",
            ),
            (
                "swarm_start",
                start(r#","jobs":"3""#),
                "jobs must be a whole number",
            ),
            (
                "swarm_start",
                format!(r#"{{"repo":{repo_text},"tasks":"notalist"}}"#),
                "tasks must be an array",
            ),
            (
                "swarm_start",
                r#"{"repo":42,"tasks":["a.md"]}"#.to_owned(),
                "repo must be a string",
            ),
            (
                "swarm_start",
                format!(r#"{{"repo":{repo_text}}}"#),
                "missing required argument: tasks",
            ),
            (
                "swarm_calibrate",
                format!(r#"{{"repo":{repo_text},"full_cmd":"true","budget_s":"long"}}"#),
                "budget_s must be a whole number",
            ),
            (
                "swarm_slots",
                format!(r#"{{"repo":{repo_text},"action":"prune","max_gb":"big"}}"#),
                "max_gb must be a number",
            ),
            (
                "swarm_slots",
                format!(r#"{{"repo":{repo_text},"action":"wipe"}}"#),
                "action must be status, prune or reset",
            ),
            (
                "swarm_status",
                r#"{"run_dir":42}"#.to_owned(),
                "run_dir must be a string",
            ),
            (
                "swarm_open_blocks",
                r#"{"run_dir":42}"#.to_owned(),
                "run_dir must be a string",
            ),
            (
                "swarm_list_runs",
                r#"{"limit":5}"#.to_owned(),
                "unknown argument \"limit\"",
            ),
            (
                "swarm_merge",
                format!(r#"{{"repo":{repo_text},"branch":"x","prune_workspaces":"no"}}"#),
                "prune_workspaces must be true or false",
            ),
        ] {
            let (is_error, text, _) = call(&tmp.0, tool, &args);
            assert!(is_error, "{tool} {args}: {text}");
            assert!(
                text.starts_with(&format!("{tool}: ")) && text.contains(expected),
                "{tool} {args}: {text}"
            );
        }
        // The calibration that was refused wrote no configuration.
        assert!(!repo.join("swarm.toml").exists());
        assert!(!repo.join(".swarm").exists());
        assert!(!tmp.0.join("data").exists(), "a refused call left files");
        // `null` still means "not given".
        assert!(
            validate_tool_args("swarm_status", &parse_json(r#"{"run_dir":null}"#).unwrap()).is_ok()
        );
        // Every published schema is one the checker reads.
        let tools = parse_json(tools_list_json()).unwrap();
        let listed = tools.get("tools").and_then(JsonVal::as_arr).unwrap();
        assert_eq!(tool_schemas().len(), listed.len());
        for schema in tool_schemas().values() {
            assert_eq!(schema.get("type").and_then(JsonVal::as_str), Some("object"));
            assert!(schema.get("properties").and_then(JsonVal::as_obj).is_some());
        }
    }

    #[test]
    fn inline_tasks_need_unique_usable_names_and_only_known_keys() {
        let tmp = TempDir::new("inline-task-names");
        let repo = init_repo(&tmp.0);
        for (tasks, expected) in [
            (
                r#"[{"prompt":"x"}]"#,
                "missing required argument: tasks[0].name",
            ),
            (
                r#"[{"name":"  ","prompt":"x"}]"#,
                "tasks[0].name must not be empty",
            ),
            (
                r#"[{"name":"t"}]"#,
                "missing required argument: tasks[0].prompt",
            ),
            (
                r#"[{"name":"t","prompt":" "}]"#,
                "tasks[0].prompt must not be empty",
            ),
            (
                r#"[{"name":"t","prompt":"x"},{"name":"t","prompt":"y"}]"#,
                "tasks[1].name \"t\" is already the name of an earlier task",
            ),
            (
                r#"[{"name":"a b/../c","prompt":"x"}]"#,
                "is not a usable task name",
            ),
            (
                r#"[{"name":"t","prompt":"x","depends_on":"t2"}]"#,
                "tasks[0].depends_on must be an array of strings",
            ),
            (
                r#"[{"name":"t","prompt":"x","bogus_key":1}]"#,
                "unknown argument \"tasks[0].bogus_key\"",
            ),
            (r#"[7]"#, "tasks[0] must be a string or an object"),
        ] {
            for tool in ["swarm_start", "swarm_plan"] {
                let args = format!(
                    r#"{{"repo":{},"test_cmd":"true","runner":["true"],"tasks":{tasks}}}"#,
                    quoted(&repo)
                );
                let args = if tool == "swarm_plan" {
                    format!(r#"{{"repo":{},"tasks":{tasks}}}"#, quoted(&repo))
                } else {
                    args
                };
                let (is_error, text, _) = call(&tmp.0, tool, &args);
                assert!(
                    is_error && text.contains(expected),
                    "{tool} {tasks}: {text}"
                );
                assert!(text.starts_with(&format!("{tool}: ")), "{text}");
            }
        }
        assert!(!tmp.0.join("data").exists(), "a refused start left files");
    }

    #[test]
    fn a_bad_enum_value_is_named_in_tool_wording_before_other_checks() {
        let tmp = TempDir::new("enum-values");
        let repo = init_repo(&tmp.0);
        for (extra, expected) in [
            (
                r#","protect_mode":"paranoid""#,
                "protect_mode must be lines, semantic, strict or identity, got \"paranoid\"",
            ),
            (
                r#","protect":"tests","protect_mode":"paranoid""#,
                "protect_mode must be lines, semantic, strict or identity, got \"paranoid\"",
            ),
            (
                r#","publish_policy":"yolo""#,
                "publish_policy must be ff-clean, stage-ref or detach-blocked, got \"yolo\"",
            ),
            (
                r#","profile":"turbo""#,
                "profile must be fast, safe, strict or proof, got \"turbo\"",
            ),
            (
                r#","union_mode":"magic""#,
                "union_mode must be off, all, append-only or structural, got \"magic\"",
            ),
            (
                r#","ssi_mode":"paranoid""#,
                "ssi_mode must be off, escalate or strict, got \"paranoid\"",
            ),
            (
                r#","mutation_gate":"block""#,
                "mutation_gate must be off, report or enforce, got \"block\"",
            ),
        ] {
            let args = start_args(&repo, &format!(r#","runner":["true"]{extra}"#));
            let (is_error, text, _) = call(&tmp.0, "swarm_start", &args);
            assert!(is_error && text.contains(expected), "{extra}: {text}");
            assert!(text.starts_with("swarm_start: "), "{text}");
            // No command-line wording reaches a tool caller.
            assert!(!text.contains("usage:") && !text.contains("--"), "{text}");
            assert!(!text.contains("needs protect"), "{text}");
        }
        assert!(!tmp.0.join("data").exists(), "a refused start left files");
    }

    #[test]
    fn a_chosen_data_directory_holds_the_run_directories() {
        let tmp = TempDir::new("data-dir-runs");
        let chosen = McpConfig {
            data_dir: tmp.0.join("data"),
            app_html_path: None,
        };
        assert_eq!(chosen.runs_root(), tmp.0.join("data").join("runs"));
        // A run directory there is one the other tools accept.
        let run_dir = chosen.runs_root().join("swarm-1-2-0");
        fs::create_dir_all(&run_dir).unwrap();
        confine_run_dir(&chosen, &run_dir.display().to_string()).unwrap();
        assert!(tools_list_json().contains("<data-dir>/runs"));
    }

    /// A tracked run directory with a manifest of `tasks` task files on a
    /// repository branch `integration/demo`, one commit ahead of the base.
    fn published_run(tmp: &TempDir, tasks: usize) -> (PathBuf, PathBuf, String, String) {
        let repo = init_repo(&tmp.0);
        let base = git_in(&repo, &["rev-parse", "HEAD"]);
        let target = git_in(&repo, &["symbolic-ref", "--short", "HEAD"]);
        git_in(&repo, &["checkout", "--quiet", "-b", "integration/demo"]);
        fs::write(repo.join("b.txt"), "beta\n").unwrap();
        git_in(&repo, &["add", "--all"]);
        git_in(&repo, &["commit", "--quiet", "-m", "feature"]);
        let tip = git_in(&repo, &["rev-parse", "HEAD"]);
        git_in(&repo, &["checkout", "--quiet", &target]);
        let run_dir = tmp.0.join("run");
        fs::create_dir_all(&run_dir).unwrap();
        track(&tmp.0, &run_dir);
        crate::lifecycle::save_run_manifest(
            &run_dir,
            &crate::lifecycle::RunManifest {
                repo: repo.clone(),
                branch: "integration/demo".to_owned(),
                base: base.clone(),
                test: "true".to_owned(),
                runner: vec!["sh".to_owned()],
                tasks: (1..=tasks).map(|n| format!("task-{n}.md")).collect(),
            },
        )
        .unwrap();
        let mut results = format!("agent-1\taccepted\t0.1\t1.0\t0.0\t0.1\t0.1\t{tip}\t-\t0.0\n");
        for n in 2..=tasks {
            results.push_str(&format!(
                "agent-{n}\tworker_failed\t0.1\t1.0\t0.0\t0.1\t0.1\t-\t-\t0.0\n"
            ));
        }
        results.push_str(&format!(
            "# published\trefs/heads/integration/demo\t{tip}\n"
        ));
        fs::write(run_dir.join("results.tsv"), results).unwrap();
        (repo, run_dir, base, target)
    }

    fn assert_reporting_agreement(tmp: &TempDir, repo: &Path, run: &Path) {
        let inspected = crate::inspection::inspect(repo, &[run.to_path_buf()]).unwrap();
        let expected = inspected.runs[0].status_json();
        let review = crate::review::recommend(inspected, &[]).unwrap().json();
        let review_run = &review
            .get("inspection")
            .unwrap()
            .get("runs")
            .unwrap()
            .as_arr()
            .unwrap()[0];
        for key in [
            "goal_verdict",
            "goal_verdict_reasons",
            "outcome_checks_passed",
            "destination",
            "next_steps",
        ] {
            assert_eq!(review_run.get(key), expected.get(key), "next: {key}");
        }
        let poll = format!(r#"{{"run_dir":{}}}"#, quoted(run));
        let (_, _, status) = call(&tmp.0, "swarm_status", &poll);
        let projected = status
            .get("state")
            .unwrap()
            .get("dashboard")
            .unwrap()
            .get("status")
            .unwrap();
        assert_eq!(projected, &expected);
        assert_eq!(status.get("goal_verdict"), expected.get("goal_verdict"));
        let (_, _, pr) = call(&tmp.0, "swarm_pr", &poll);
        assert_eq!(pr.get("status"), Some(&expected));
        assert_eq!(pr.get("goal_verdict"), expected.get("goal_verdict"));
        let blocks = parse_json(&crate::blocks::load_run_state_json(run).unwrap()).unwrap();
        assert_eq!(
            blocks.get("dashboard").unwrap().get("status"),
            Some(&expected)
        );
    }

    #[test]
    fn status_says_a_partial_run_is_partial_and_how_to_retry_it() {
        let tmp = TempDir::new("status-partial");
        let (repo, run_dir, _, _) = published_run(&tmp, 3);
        fs::write(
            run_dir.join("summary.json"),
            r#"{"branch": "integration/demo", "landed": 1, "submitted": 1, "conflicts": 0, "rejected": 2}"#,
        )
        .unwrap();
        let poll = format!(r#"{{"run_dir":{}}}"#, quoted(&run_dir));
        let (is_error, text, _) = call(&tmp.0, "swarm_status", &poll);
        assert!(!is_error, "{text}");
        assert!(text.contains("(finished)"), "{text}");
        assert!(
            text.contains("PARTIAL: 1 of 3 task(s) are complete; 2 did not land"),
            "{text}"
        );
        assert!(text.contains("Call swarm_resume with run_dir"), "{text}");
        assert!(text.contains("landed=1 submitted=1 rejected=2"), "{text}");
        // The summary is not pasted into the sentence as raw JSON.
        assert!(!text.contains("{\"branch\""), "{text}");
        assert_reporting_agreement(&tmp, &repo, &run_dir);
        crate::lifecycle::save_manifest_extra(&run_dir, "auto_merge_result", "acceptance_failed")
            .unwrap();
        assert_reporting_agreement(&tmp, &repo, &run_dir);
        assert_eq!(
            crate::inspection::public_run_status(&repo, &run_dir)
                .unwrap()
                .get("goal_verdict")
                .and_then(JsonVal::as_str),
            Some("failed")
        );

        // A run whose tasks all landed is not called partial.
        let done = TempDir::new("status-complete");
        let (_repo, run_dir, _, _) = published_run(&done, 1);
        fs::write(
            run_dir.join("summary.json"),
            r#"{"landed": 1, "submitted": 1, "conflicts": 0, "rejected": 0}"#,
        )
        .unwrap();
        let poll = format!(r#"{{"run_dir":{}}}"#, quoted(&run_dir));
        let (is_error, text, _) = call(&done.0, "swarm_status", &poll);
        assert!(!is_error, "{text}");
        assert!(text.contains("All 1 task(s) are complete"), "{text}");
        assert!(
            !text.contains("PARTIAL") && !text.contains("swarm_resume"),
            "{text}"
        );
    }

    #[test]
    fn a_run_whose_baseline_failed_says_so_in_status_list_and_resume() {
        let tmp = TempDir::new("baseline-failed");
        // What `swarm run` leaves when the test command fails on the starting
        // commit: a run directory with an empty base.log and no manifest.
        let run_dir = tmp.0.join("run");
        fs::create_dir_all(&run_dir).unwrap();
        fs::write(run_dir.join("base.log"), "").unwrap();
        fs::write(run_dir.join("mcp-exit.txt"), "status=exit status: 1\n").unwrap();
        // Newest of all, so the list shows it whatever else is registered.
        append_tracked_run(
            &tmp.0.join("data"),
            &TrackedRun {
                run_id: "swarm-test".to_owned(),
                branch: "integration/demo".to_owned(),
                repo: String::new(),
                run_dir: run_dir.display().to_string(),
                pid: 0,
                started_unix: u64::MAX / 2,
            },
        )
        .unwrap();
        let logs = tmp.0.join("data").join("logs");
        fs::create_dir_all(&logs).unwrap();
        fs::write(
            logs.join("swarm-test.log"),
            "swarm: baseline failed: the test command 'false' failed on the starting commit 0123456789ab (exit 1) before any task ran. It runs in a clean checkout of that commit.\n",
        )
        .unwrap();
        let poll = format!(r#"{{"run_dir":{}}}"#, quoted(&run_dir));

        let (is_error, text, _) = call(&tmp.0, "swarm_status", &poll);
        assert!(!is_error, "{text}");
        assert!(text.contains("never started (exit status: 1)"), "{text}");
        assert!(
            text.contains("baseline failed: the test command 'false' failed"),
            "{text}"
        );
        assert!(text.contains("call swarm_start again"), "{text}");
        assert!(text.contains("swarm-test.log"), "{text}");
        assert!(!text.contains("base.log or MCP run log"), "{text}");

        let (_, text, listed) = call(&tmp.0, "swarm_list_runs", "{}");
        assert!(listed.get("runs").and_then(JsonVal::as_arr).is_some());
        assert!(listed.get("state").is_none());
        let line = text
            .lines()
            .find(|line| line.contains("swarm-test"))
            .unwrap();
        assert!(
            line.contains("[never started: baseline failed: the test command 'false' failed on the starting commit 0123456789ab (exit 1)]"),
            "{line}"
        );
        assert!(!line.contains("unknown"), "{line}");

        let (is_error, text, _) = call(&tmp.0, "swarm_resume", &poll);
        assert!(is_error, "{text}");
        assert!(text.contains("never started"), "{text}");
        assert!(text.contains("call swarm_start again"), "{text}");
        assert!(text.contains("baseline failed"), "{text}");
        assert!(!text.contains("os error"), "{text}");

        // Without a log the exit is still reported, and no file is invented.
        fs::remove_file(logs.join("swarm-test.log")).unwrap();
        let (_, text, _) = call(&tmp.0, "swarm_status", &poll);
        assert!(text.contains("exited early (exit status: 1)"), "{text}");
        assert!(!text.contains("base.log"), "{text}");
        let (is_error, text, _) = call(&tmp.0, "swarm_resume", &poll);
        assert!(is_error && text.contains("never started"), "{text}");
    }

    #[test]
    fn swarm_merge_names_what_is_wrong_with_the_repository_or_branch() {
        let tmp = TempDir::new("merge-request");
        let repo = init_repo(&tmp.0);
        let current = git_in(&repo, &["symbolic-ref", "--short", "HEAD"]);
        let head = git_in(&repo, &["rev-parse", "HEAD"]);
        let plain = tmp.0.join("plain-dir");
        fs::create_dir_all(&plain).unwrap();
        for tool in ["swarm_merge", "app_merge_run"] {
            for (repo, branch, expected) in [
                (&repo, "no/such", "branch 'no/such' does not exist"),
                (&plain, "x", "is not a Git repository"),
                (&tmp.0.join("absent"), "x", "is not a directory"),
                (&repo, current.as_str(), "into itself"),
            ] {
                let args = format!(r#"{{"repo":{},"branch":"{branch}"}}"#, quoted(repo));
                let (is_error, text, _) = call(&tmp.0, tool, &args);
                assert!(is_error && text.contains(expected), "{branch}: {text}");
                assert!(text.starts_with(&format!("{tool}: ")), "{text}");
                assert!(text.contains("othing was merged"), "{text}");
                // No failed git command is quoted.
                assert!(
                    !text.contains("rev-parse") && !text.contains("fatal:"),
                    "{text}"
                );
            }
        }
        assert_eq!(git_in(&repo, &["rev-parse", "HEAD"]), head);
        assert!(!tmp.0.join("data").exists(), "a refused merge left files");

        let args = format!(
            r#"{{"repo":{},"rollback_ref":"refs/swarm/pre-merge/x"}}"#,
            quoted(&plain)
        );
        let (is_error, text, _) = call(&tmp.0, "swarm_rollback", &args);
        assert!(
            is_error && text.contains("is not a Git repository"),
            "{text}"
        );
    }

    #[test]
    fn swarm_merge_warns_when_the_run_is_only_partly_done() {
        let tmp = TempDir::new("merge-partial");
        let (repo, run_dir, base, _) = published_run(&tmp, 3);
        let args = format!(
            r#"{{"repo":{},"branch":"integration/demo","base":"{base}","run_dir":{}}}"#,
            quoted(&repo),
            quoted(&run_dir)
        );
        let (is_error, text, merged) = call(&tmp.0, "swarm_merge", &args);
        assert!(!is_error, "{text}");
        assert!(text.starts_with("Merged `integration/demo`"), "{text}");
        assert!(
            text.contains("Warning: this run is only partly done. 2 of its 3 task(s) did not land"),
            "{text}"
        );
        assert!(text.contains("swarm_resume"), "{text}");
        assert_eq!(
            merged.get("tasks_not_landed").and_then(JsonVal::as_u64),
            Some(2)
        );
    }

    #[test]
    fn swarm_merge_says_the_merge_stayed_when_only_the_hook_failed() {
        let tmp = TempDir::new("merge-hook");
        let (repo, _run_dir, base, target) = published_run(&tmp, 1);
        let tip = git_in(&repo, &["rev-parse", "integration/demo"]);
        let args = format!(
            r#"{{"repo":{},"branch":"integration/demo","base":"{base}","post_merge":"exit 5"}}"#,
            quoted(&repo)
        );
        let (is_error, text, reply) = call(&tmp.0, "swarm_merge", &args);
        assert!(is_error, "{text}");
        assert!(text.contains("the merge succeeded"), "{text}");
        assert!(text.contains("post_merge hook then failed"), "{text}");
        assert!(
            text.contains(&format!("IS merged into `{target}`")),
            "{text}"
        );
        assert!(
            text.contains("refs/swarm/pre-merge/integration-demo"),
            "{text}"
        );
        assert!(!text.contains("swarm_merge failed"), "{text}");
        assert_eq!(reply.get("merged").and_then(JsonVal::as_bool), Some(true));
        assert_eq!(
            reply.get("post_merge_failed").and_then(JsonVal::as_bool),
            Some(true)
        );
        assert_eq!(
            reply.get("rollback_ref").and_then(JsonVal::as_str),
            Some("refs/swarm/pre-merge/integration-demo")
        );
        // The reply is true: the branch is merged and gone.
        assert_eq!(git_in(&repo, &["rev-parse", "HEAD"]), tip);
        assert_ne!(tip, base);
    }

    #[test]
    fn swarm_pr_says_when_the_run_is_still_running() {
        let tmp = TempDir::new("pr-running");
        let (_repo, run_dir, _, _) = published_run(&tmp, 1);
        // group_running excludes our own group. Use a live group leader
        // like the children spawned by swarm_start and swarm_resume.
        let mut child = Command::new("cat")
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        append_tracked_run(
            &tmp.0.join("data"),
            &TrackedRun {
                run_id: "swarm-live".to_owned(),
                branch: "integration/demo".to_owned(),
                repo: String::new(),
                run_dir: run_dir.display().to_string(),
                pid: child.id(),
                started_unix: 2,
            },
        )
        .unwrap();
        let args = format!(r#"{{"run_dir":{},"open":true}}"#, quoted(&run_dir));
        let (is_error, text, _) = call(&tmp.0, "swarm_pr", &args);
        assert!(is_error && text.contains("still running"), "{text}");
        assert!(text.contains("no pull request was opened"), "{text}");

        let args = format!(r#"{{"run_dir":{}}}"#, quoted(&run_dir));
        let (is_error, text, report) = call(&tmp.0, "swarm_pr", &args);
        assert!(!is_error, "{text}");
        assert!(
            text.starts_with(&format!("Run {} is still RUNNING", run_dir.display())),
            "{text}"
        );
        assert_eq!(report.get("running").and_then(JsonVal::as_bool), Some(true));
        child.wait().unwrap(); // closes stdin so cat exits
    }

    #[test]
    fn swarm_goal_describes_what_a_planner_must_print() {
        let tools = parse_json(tools_list_json()).unwrap();
        let listed = tools.get("tools").and_then(JsonVal::as_arr).unwrap();
        let goal = listed
            .iter()
            .find(|t| t.get("name").and_then(JsonVal::as_str) == Some("swarm_goal"))
            .unwrap();
        let description = goal.get("description").and_then(JsonVal::as_str).unwrap();
        for part in ["=== TASK: <slug> ===", "{\"tasks\":", "stdin", "depends_on"] {
            assert!(description.contains(part), "{part}: {description}");
        }
    }

    #[test]
    fn removed_shard_queue_is_rejected_by_handler_and_absent_from_schema() {
        assert!(!include_str!("tools.json").contains("shard_queue"));
        for value in ["null", "\"off\"", "\"module\""] {
            let args = parse_json(&format!("{{\"shard_queue\":{value}}}")).unwrap();
            let schema_err = validate_tool_args("swarm_start", &args).unwrap_err();
            assert!(schema_err.contains("shard_queue") && schema_err.contains("--gate-lanes"));
            let err = optional_run_flags(&args).unwrap_err();
            assert!(
                err.contains("shard_queue") && err.contains("--gate-lanes"),
                "{err}"
            );
        }
    }

    #[test]
    fn swarm_start_v03_schema_validation_and_flag_forwarding() {
        let tmp = TempDir::new("start-v03");
        let repo = init_repo(&tmp.0);

        // `proof` profile is accepted and enables protected paths like safe/strict.
        assert_eq!(
            flags_for(r#"{"profile":"proof"}"#, None).unwrap(),
            [
                "--profile",
                "proof",
                "--timeout",
                "360",
                "--test-timeout",
                "240"
            ]
        );
        assert!(flags_for(r#"{"profile":"proof","protect_mode":"strict"}"#, None).is_ok());

        let args = parse_json(
            r#"{"union_mode":"structural","ssi_mode":"strict","mutation_gate":"enforce","mutation_budget":12,"mutation_min_kill":90,"eager_workers":true,"reuse_landed_baseline":true,"restore_failed_edits":true}"#,
        )
        .unwrap();
        assert_eq!(
            optional_run_flags(&args).unwrap(),
            vec![
                "--union=structural",
                "--ssi=strict",
                "--mutation-gate",
                "enforce",
                "--mutation-budget",
                "12",
                "--mutation-min-kill",
                "90",
                "--eager-workers",
                "--reuse-landed-baseline",
                "--restore-failed-edits",
            ]
        );

        // Bad numeric / type values are rejected naming `swarm_start` and the bad argument.
        for (extra, expected) in [
            (r#","mutation_budget":0"#, "mutation_budget"),
            (
                r#","mutation_budget":"4""#,
                "mutation_budget must be a whole number",
            ),
            (r#","mutation_min_kill":101"#, "mutation_min_kill"),
            (r#","mutation_min_kill":-5"#, "mutation_min_kill"),
            (
                r#","eager_workers":"yes""#,
                "eager_workers must be true or false",
            ),
            (
                r#","reuse_landed_baseline":1"#,
                "reuse_landed_baseline must be true or false",
            ),
            (
                r#","restore_failed_edits":"true""#,
                "restore_failed_edits must be true or false",
            ),
        ] {
            let call_args = start_args(&repo, &format!(r#","runner":["true"]{extra}"#));
            let (is_error, text, _) = call(&tmp.0, "swarm_start", &call_args);
            assert!(is_error && text.contains(expected), "{extra}: {text}");
            assert!(text.starts_with("swarm_start: "), "{extra}: {text}");
        }
        assert!(!tmp.0.join("data").exists(), "refused start left files");
    }

    #[test]
    fn swarm_goal_auto_route_and_contract_first() {
        let tmp = TempDir::new("goal-v03");
        let repo = init_repo(&tmp.0);
        fs::create_dir_all(repo.join("src")).unwrap();
        fs::write(
            repo.join("src/alpha.rs"),
            "pub fn alpha(x: i32) -> i32 { x + 1 }\n",
        )
        .unwrap();
        fs::write(
            repo.join("src/beta.rs"),
            "pub fn beta(y: i32) -> i32 { y * 2 }\n",
        )
        .unwrap();
        git_in(&repo, &["add", "--all"]);
        git_in(&repo, &["commit", "--quiet", "-m", "add alpha and beta"]);

        // Zero-token static routing skips the failing sentinel planner `["false"]`.
        let out_auto = tmp.0.join("out-auto");
        let args = format!(
            r#"{{"repo":{},"goal":"Update src/alpha.rs and src/beta.rs independently","max_tasks":2,"out_dir":{},"auto_route":true,"runner":["false"]}}"#,
            quoted(&repo),
            quoted(&out_auto)
        );
        let (is_error, text, plan) = call(&tmp.0, "swarm_goal", &args);
        assert!(!is_error, "{text}");
        let tasks = plan.get("tasks").and_then(JsonVal::as_arr).unwrap();
        assert_eq!(tasks.len(), 2, "{text}");

        // Adding `contract_first: true` prepends a Wave-0 `contract` stub task.
        let out_contract = tmp.0.join("out-contract");
        let args = format!(
            r#"{{"repo":{},"goal":"Update src/alpha.rs and src/beta.rs independently","max_tasks":2,"out_dir":{},"auto_route":true,"contract_first":true,"runner":["false"]}}"#,
            quoted(&repo),
            quoted(&out_contract)
        );
        let (is_error, text, plan) = call(&tmp.0, "swarm_goal", &args);
        assert!(!is_error, "{text}");
        let tasks = plan.get("tasks").and_then(JsonVal::as_arr).unwrap();
        assert_eq!(tasks.len(), 3, "{text}");
        assert_eq!(
            tasks[0].get("name").and_then(JsonVal::as_str),
            Some("contract")
        );
        for task in &tasks[1..] {
            let deps = task.get("depends_on").and_then(JsonVal::as_arr).unwrap();
            assert!(
                deps.iter().any(|d| d.as_str() == Some("contract")),
                "{task:?}"
            );
        }

        // Bad boolean types are rejected against schema.
        let bad = format!(
            r#"{{"repo":{},"goal":"x","auto_route":"yes"}}"#,
            quoted(&repo)
        );
        let (is_error, text, _) = call(&tmp.0, "swarm_goal", &bad);
        assert!(
            is_error && text.contains("auto_route must be true or false"),
            "{text}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn swarm_verify_mutation_proof_and_differential_compare() {
        let tmp = TempDir::new("verify-v03");
        let repo = init_repo(&tmp.0);
        fs::create_dir_all(repo.join("src")).unwrap();
        fs::write(repo.join("src/calc.rs"), "// baseline\n").unwrap();
        git_in(&repo, &["add", "--all"]);
        git_in(&repo, &["commit", "--quiet", "-m", "calc base"]);
        let base = git_in(&repo, &["rev-parse", "HEAD"]);

        fs::write(
            repo.join("src/calc.rs"),
            "pub fn in_range(x: i32, limit: i32) -> bool {\n    x <= limit\n}\n",
        )
        .unwrap();
        git_in(&repo, &["add", "--all"]);
        git_in(&repo, &["commit", "--quiet", "-m", "add in_range"]);
        let head = git_in(&repo, &["rev-parse", "HEAD"]);

        // 1. Weak test suite -> baseline passes, mutant survives, passed=false.
        let weak_args = format!(
            r#"{{"repo":{},"range":"{base}..{head}","test_cmd":"grep -q 'in_range' src/calc.rs","mutation_budget":4,"min_kill_pct":100}}"#,
            quoted(&repo)
        );
        let (is_error, text, res) = call(&tmp.0, "swarm_verify", &weak_args);
        assert!(!is_error, "{text}");
        assert_eq!(
            res.get("test_passed").and_then(JsonVal::as_bool),
            Some(true)
        );
        assert_eq!(res.get("passed").and_then(JsonVal::as_bool), Some(false));
        assert_eq!(
            res.get("mutation")
                .and_then(|m| m.get("survived"))
                .and_then(JsonVal::as_u64),
            Some(1)
        );
        assert!(text.contains("verdict: FAIL"), "{text}");

        // 2. Strong test suite -> mutant killed, passed=true.
        let strong_cmd = "grep -q 'x <= limit' src/calc.rs";
        let strong_args = format!(
            r#"{{"repo":{},"range":"{base}..{head}","test_cmd":"{}","mutation_budget":4,"min_kill_pct":100}}"#,
            quoted(&repo),
            json_escape(strong_cmd)
        );
        let (is_error, text, res) = call(&tmp.0, "swarm_verify", &strong_args);
        assert!(!is_error, "{text}");
        assert_eq!(res.get("passed").and_then(JsonVal::as_bool), Some(true));
        assert_eq!(
            res.get("mutation")
                .and_then(|m| m.get("kill_rate_pct"))
                .and_then(JsonVal::as_u64),
            Some(100)
        );

        // 3. Verify via tracked run_dir uses manifest base, verified_tip, and test.
        let run_dir = tmp.0.join("tracked-run");
        fs::create_dir_all(&run_dir).unwrap();
        track(&tmp.0, &run_dir);
        crate::lifecycle::save_run_manifest(
            &run_dir,
            &crate::lifecycle::RunManifest {
                repo: repo.clone(),
                branch: "integration/demo".to_owned(),
                base: base.clone(),
                test: strong_cmd.to_owned(),
                runner: vec!["sh".to_owned()],
                tasks: vec!["t1.md".to_owned()],
            },
        )
        .unwrap();
        fs::write(
            run_dir.join("results.tsv"),
            format!(
                "agent-1\taccepted\t0.1\t0.1\t0.0\t0.1\t0.1\t{head}\t-\t0.0\n# published\trefs/heads/integration/demo\t{head}\tverified_tip={head}\n"
            ),
        )
        .unwrap();
        let run_args = format!(
            r#"{{"repo":{},"run_dir":{},"min_kill_pct":100}}"#,
            quoted(&repo),
            quoted(&run_dir)
        );
        let (is_error, text, res) = call(&tmp.0, "swarm_verify", &run_args);
        assert!(!is_error, "{text}");
        assert_eq!(res.get("passed").and_then(JsonVal::as_bool), Some(true));

        // 4. Differential compare mode catches boundary divergence.
        let target = git_in(&repo, &["symbolic-ref", "--short", "HEAD"]);
        git_in(&repo, &["checkout", "--quiet", "-b", "cand-safe"]);
        fs::write(
            repo.join("probe.sh"),
            "#!/bin/sh\nif [ \"$SWARM_PROBE_INPUT\" = \"-9223372036854775808\" ]; then echo safe; else echo ok:$SWARM_PROBE_INPUT; fi\n",
        )
        .unwrap();
        git_in(&repo, &["add", "--all"]);
        git_in(&repo, &["commit", "--quiet", "-m", "safe"]);
        git_in(&repo, &["checkout", "--quiet", &target]);
        git_in(&repo, &["checkout", "--quiet", "-b", "cand-bug"]);
        fs::write(
            repo.join("probe.sh"),
            "#!/bin/sh\nif [ \"$SWARM_PROBE_INPUT\" = \"-9223372036854775808\" ]; then echo overflow >&2; exit 2; else echo ok:$SWARM_PROBE_INPUT; fi\n",
        )
        .unwrap();
        git_in(&repo, &["add", "--all"]);
        git_in(&repo, &["commit", "--quiet", "-m", "bug"]);
        git_in(&repo, &["checkout", "--quiet", &target]);

        let cmp_args = format!(
            r#"{{"repo":{},"compare":["cand-safe","cand-bug"],"probe_cmd":"sh probe.sh","probe_inputs":["42","-9223372036854775808"]}}"#,
            quoted(&repo)
        );
        let (is_error, text, report) = call(&tmp.0, "swarm_verify", &cmp_args);
        assert!(!is_error, "{text}");
        assert_eq!(report.get("probes_run").and_then(JsonVal::as_u64), Some(2));
        assert_eq!(report.get("agreements").and_then(JsonVal::as_u64), Some(1));
        let disagreements = report
            .get("disagreements")
            .and_then(JsonVal::as_arr)
            .unwrap();
        assert_eq!(disagreements.len(), 1, "{text}");
        assert_eq!(
            disagreements[0].get("input").and_then(JsonVal::as_str),
            Some("-9223372036854775808")
        );

        // 5. Bad-arg rejections name `swarm_verify` and the bad argument.
        let repo_q = quoted(&repo);
        for (bad_args, expected) in [
            (
                format!(r#"{{"repo":{repo_q},"compare":["only-one"],"probe_cmd":"true"}}"#),
                "compare must be an array of exactly 2",
            ),
            (
                format!(r#"{{"repo":{repo_q},"compare":["cand-safe",""],"probe_cmd":"true"}}"#),
                "compare[1]",
            ),
            (
                format!(r#"{{"repo":{repo_q},"compare":["-bad","cand-safe"],"probe_cmd":"true"}}"#),
                "compare revisions must not start with '-'",
            ),
            (
                format!(r#"{{"repo":{repo_q},"compare":["cand-safe","cand-bug"]}}"#),
                "compare requires probe_cmd",
            ),
            (
                format!(
                    r#"{{"repo":{repo_q},"compare":["cand-safe","cand-bug"],"probe_cmd":"true","range":"HEAD~1..HEAD"}}"#
                ),
                "compare cannot be combined",
            ),
            (
                format!(r#"{{"repo":{repo_q},"probe_cmd":"true"}}"#),
                "probe_cmd and probe_inputs require compare",
            ),
            (
                format!(r#"{{"repo":{repo_q},"range":"notarange","test_cmd":"true"}}"#),
                "range must be",
            ),
            (
                format!(r#"{{"repo":{repo_q},"range":"a...b","test_cmd":"true"}}"#),
                "range must be",
            ),
            (
                format!(r#"{{"repo":{repo_q},"mutation_budget":0,"test_cmd":"true"}}"#),
                "mutation_budget",
            ),
            (
                format!(r#"{{"repo":{repo_q},"min_kill_pct":101,"test_cmd":"true"}}"#),
                "min_kill_pct",
            ),
            (
                format!(r#"{{"repo":{repo_q},"range":"HEAD~1..HEAD"}}"#),
                "missing test_cmd",
            ),
            (
                format!(r#"{{"repo":{repo_q},"bogus":1}}"#),
                "unknown argument \"bogus\"",
            ),
        ] {
            let (is_error, text, _) = call(&tmp.0, "swarm_verify", &bad_args);
            assert!(is_error && text.contains(expected), "{bad_args}: {text}");
            assert!(text.starts_with("swarm_verify: "), "{bad_args}: {text}");
        }
    }

    #[test]
    fn swarm_status_includes_mutation_proof_and_semantic_metrics() {
        let tmp = TempDir::new("status-v03-proof");
        let (_repo, run_dir, base, _) = published_run(&tmp, 1);
        let head = git_in(&tmp.0.join("repo"), &["rev-parse", "integration/demo"]);
        fs::write(
            run_dir.join("summary.json"),
            r#"{"landed": 1, "submitted": 1, "conflicts": 0, "rejected": 0, "ssi_hazards": 2, "structural_merges": 3, "monotone_landings": 1}"#,
        )
        .unwrap();
        let cert = crate::mutation::MutationReport {
            base,
            head,
            total_generated: 4,
            tested: 4,
            killed: 3,
            survived: 1,
            timed_out: 0,
            uncompiled: 0,
            errors: 0,
            kill_rate_pct: 75,
            outcomes: Vec::new(),
        };
        crate::mutation::save_proof_certificate(&run_dir, &cert).unwrap();

        let poll = format!(r#"{{"run_dir":{}}}"#, quoted(&run_dir));
        let (is_error, text, structured) = call(&tmp.0, "swarm_status", &poll);
        assert!(!is_error, "{text}");
        assert!(text.contains("ssi_hazards=2"), "{text}");
        assert!(text.contains("structural_merges=3"), "{text}");
        assert!(text.contains("monotone_landings=1"), "{text}");
        assert!(text.contains("Mutation proof: 75% kill rate"), "{text}");
        let proof = structured
            .get("mutation_proof")
            .expect("mutation_proof present");
        assert_eq!(
            proof.get("kill_rate_pct").and_then(JsonVal::as_u64),
            Some(75)
        );
        assert_eq!(proof.get("killed").and_then(JsonVal::as_u64), Some(3));
        assert_eq!(proof.get("survived").and_then(JsonVal::as_u64), Some(1));
    }

    #[test]
    fn swarm_init_tool_detects_cargo_repo_and_rejects_missing_repo() {
        let tmp = TempDir::new("mcp-init");
        let repo = tmp.0.join("cargo-repo");
        fs::create_dir(&repo).unwrap();
        fs::write(repo.join("Cargo.toml"), "[package]\nname = \"demo\"\n").unwrap();

        let ok_args = format!(r#"{{"repo":{}}}"#, quoted(&repo));
        let (is_error, text, structured) = call(&tmp.0, "swarm_init", &ok_args);
        assert!(!is_error, "{text}");
        assert!(text.contains("Repository ecosystem: cargo"), "{text}");
        assert_eq!(
            structured.get("ecosystem").and_then(JsonVal::as_str),
            Some("cargo")
        );

        let missing = tmp.0.join("does-not-exist");
        let bad_args = format!(r#"{{"repo":{}}}"#, quoted(&missing));
        let (is_error, text, _) = call(&tmp.0, "swarm_init", &bad_args);
        assert!(is_error);
        assert!(text.contains("not a directory"), "{text}");
    }
}
