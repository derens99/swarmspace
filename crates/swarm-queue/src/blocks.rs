//! Read-only Blocks state and self-contained page generation shared by the queue and viewers.
use crate::control;
use crate::cost::{json_cost, RunCosts};
use crate::dag::parse_task_frontmatter;
use crate::intent::extract_task_summary;
use crate::json::{json_escape, parse_json, JsonVal};
use crate::process::git;
use crate::run_record::{
    load_manifest_extra, load_resume_tasks, load_run_disposition, load_run_manifest,
};
use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

const LOG_TAIL_LINES: usize = 3;
pub(crate) const LOG_TAIL_MAX_CHARS: usize = 160;
/// How much of the end of an agent log is read to show its last lines. The
/// log is the worker's own output and is read on every poll.
pub(crate) const LOG_TAIL_BYTES: u64 = 64 * 1024;
/// Largest prompt, label or one-line log read from an agent directory.
pub(crate) const MAX_AGENT_FILE_BYTES: u64 = 1 << 20;

/// What `<run-dir>/agent-*/` says about one agent.
#[derive(Clone, Debug, Default)]
pub(crate) struct AgentInfo {
    pub(crate) summary: String,
    pub(crate) worker: String,
    working: bool,
    /// What `summary` would be had the frontmatter not been stripped. Events
    /// recorded that way are rewritten to `summary`.
    raw_summary: Option<String>,
    depends_on: Vec<String>,
    files: Vec<String>,
    logs: Vec<String>,
    pub(crate) log_tail: Vec<String>,
}

/// Plain text only. Structured runner output can include private tool
/// arguments or model reasoning and is never a dashboard fallback.
pub(crate) fn tail_log(text: &str) -> Vec<String> {
    let lines = || text.lines().rev().map(str::trim).filter(|l| !l.is_empty());
    let is_json = |l: &&str| l.starts_with('{') || l.starts_with("[{");
    let tail: Vec<&str> = lines()
        .filter(|l| !is_json(l))
        .take(LOG_TAIL_LINES)
        .collect();
    tail.iter().rev().map(|l| clip_line(l)).collect()
}

/// The most of the end of an agent log that is read when its last lines are
/// too long for [`LOG_TAIL_BYTES`] to hold [`LOG_TAIL_LINES`] of them.
pub(crate) const LOG_TAIL_MAX_BYTES: u64 = 1 << 20;

/// The end of the regular file at `path`, starting at a line boundary when
/// the file is longer than what is read. [`LOG_TAIL_BYTES`] are read; when
/// that holds fewer than [`LOG_TAIL_LINES`] whole lines the read is widened,
/// up to [`LOG_TAIL_MAX_BYTES`]. If even that holds no whole line, the end of
/// the last line is also omitted to avoid showing partial JSON. Empty when there is no
/// regular file there. Lossy: a live log may end partway through a UTF-8
/// character.
pub(crate) fn read_log_tail(path: &Path) -> String {
    use std::io::{Seek, SeekFrom};
    let Ok(mut file) = crate::worker_git::open_regular_no_follow(path) else {
        return String::new();
    };
    let len = file.metadata().map_or(0, |meta| meta.len());
    let mut window = LOG_TAIL_BYTES;
    loop {
        let start = len.saturating_sub(window);
        if file.seek(SeekFrom::Start(start)).is_err() {
            return String::new();
        }
        let mut bytes = Vec::new();
        // The file may still grow: never read past the window.
        if (&mut file).take(window).read_to_end(&mut bytes).is_err() {
            return String::new();
        }
        if start == 0 {
            return String::from_utf8_lossy(&bytes).into_owned();
        }
        // The window opens partway through a line: drop that fragment.
        let whole = match bytes.iter().position(|b| *b == b'\n') {
            Some(newline) => &bytes[newline + 1..],
            None => &[],
        };
        let lines = whole
            .split(|b| *b == b'\n')
            .filter(|line| !line.trim_ascii().is_empty())
            .count();
        if lines >= LOG_TAIL_LINES {
            return String::from_utf8_lossy(whole).into_owned();
        }
        if window >= LOG_TAIL_MAX_BYTES {
            // Never pass an unidentified fragment to the plain text filter.
            return String::from_utf8_lossy(whole).into_owned();
        }
        window = (window * 2).min(LOG_TAIL_MAX_BYTES);
    }
}

fn clip_line(line: &str) -> String {
    let mut chars = line.chars().map(|c| if c.is_control() { ' ' } else { c });
    let mut out: String = chars.by_ref().take(LOG_TAIL_MAX_CHARS).collect();
    if chars.next().is_some() {
        out.pop();
        out.push('…');
    }
    out
}

fn json_string_array(items: &[String]) -> String {
    let quoted: Vec<String> = items
        .iter()
        .map(|item| format!("\"{}\"", json_escape(item)))
        .collect();
    format!("[{}]", quoted.join(","))
}

pub(crate) fn inspect_agent_dirs(
    run_dir: &Path,
    include_runner_output: bool,
) -> BTreeMap<String, AgentInfo> {
    let mut out = BTreeMap::new();
    let Ok(entries) = fs::read_dir(run_dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with("agent-") || !entry.path().is_dir() {
            continue;
        }
        let ws = entry.path();
        // The agent directory is writable by the worker: only regular files
        // are shown, never what a symlink left there points to.
        // nor more than a bounded amount of what the worker wrote.
        let read_bounded = |name: &str| {
            crate::worker_git::read_no_follow(&ws.join(name), MAX_AGENT_FILE_BYTES)
                .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        };
        let read = |name: &str| read_bounded(name).unwrap_or_default();
        let prompt_text = if include_runner_output {
            read("prompt.md")
        } else {
            String::new()
        };
        let mut summary = String::new();
        let mut raw_summary = None;
        let mut depends_on = Vec::new();
        if !prompt_text.is_empty() {
            let task = prompt_text
                .split_once("# Your task")
                .map_or(prompt_text.as_str(), |(_, after)| after)
                .trim_start();
            let (meta, body) = parse_task_frontmatter(task);
            summary = extract_task_summary(&body);
            if body.len() != task.len() {
                raw_summary = Some(extract_task_summary(task));
            }
            depends_on = meta.depends_on;
        }

        let mut files = Vec::new();
        let tree = ws.join("tree");
        // The checkout belongs to the worker, and so does its `.git/config`.
        // Its files are only ever inspected through the coordinator's own Git
        // directory for it; a checkout without one is not inspected at all.
        let shadowed = fs::symlink_metadata(&tree).is_ok_and(|meta| meta.is_dir())
            && crate::worker_git::redirect_for(&tree).is_some();
        if shadowed {
            let status = git(
                &tree,
                &[
                    "--no-optional-locks",
                    "status",
                    "--porcelain",
                    "--ignore-submodules=all",
                ],
            );
            if let Ok(status) = status {
                for line in status.lines() {
                    if line.len() > 3 {
                        let f = line[3..].trim();
                        if !f.starts_with(".swarm/") && !f.is_empty() {
                            files.push(f.to_owned());
                        }
                    }
                }
            }
        }

        let mut logs = Vec::new();
        let mut log_tail = Vec::new();
        if include_runner_output {
            for log_name in ["protect.log", "worker-error.log"] {
                if let Ok(body) = read_bounded(log_name) {
                    let first = body.lines().next().unwrap_or("").trim();
                    if !first.is_empty() {
                        logs.push(format!("{log_name}: {first}"));
                    }
                }
            }
            log_tail = tail_log(&read_log_tail(&ws.join("agent.log")));
        }
        out.insert(
            name,
            AgentInfo {
                worker: read("worker-label"),
                working: control::read_worker_pid(&ws)
                    .is_some_and(swarm_workspace::runner_group_alive),
                summary,
                raw_summary,
                depends_on,
                files,
                logs,
                log_tail,
            },
        );
    }
    out
}

/// Read `<run-dir>` and serialize a unified JSON snapshot consumed by the
/// Swarm Blocks HTML visualizer.
pub fn load_run_state_json(run_dir: &Path) -> io::Result<String> {
    let canonical = run_dir.canonicalize().ok();
    let run_dir = canonical.as_deref().unwrap_or(run_dir);
    let run_name = run_dir
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| run_dir.display().to_string());

    let disposition = load_run_disposition(run_dir)?;
    let publication = disposition.publication.as_ref().map_or_else(
        || "null".to_owned(),
        |p| {
            format!(
                "{{\"status\":\"{}\",\"ref_name\":\"{}\",\"tip\":\"{}\",\"reason\":\"{}\"}}",
                json_escape(&p.status),
                json_escape(&p.ref_name),
                json_escape(&p.tip),
                json_escape(&p.reason),
            )
        },
    );
    let manifest = load_run_manifest(run_dir).ok();
    let dashboard = crate::dashboard::snapshot(run_dir, manifest.as_ref(), &disposition);
    let tasks = manifest
        .as_ref()
        .and_then(|manifest| load_resume_tasks(run_dir, manifest).ok());
    let can_resume = tasks.as_ref().map(|tasks| {
        tasks.has_pending() && crate::lifecycle::check_resume_compatibility(run_dir).is_ok()
    });
    // These files end up inside a page. Nothing from them is passed through
    // as text: each is parsed and written out again, and anything that is not
    // a JSON object is dropped.
    let object_file = |name: &str| {
        fs::read_to_string(run_dir.join(name))
            .ok()
            .and_then(|text| json_object(&text))
            .unwrap_or_else(|| "null".to_owned())
    };
    let mut summary_val = fs::read_to_string(run_dir.join("summary.json"))
        .ok()
        .and_then(|text| parse_json_object(&text))
        .unwrap_or(JsonVal::Null);
    // Recompute collaboration from coordinator records. Older or externally
    // edited summaries are never a source of collaboration payloads.
    if let JsonVal::Obj(fields) = &mut summary_val {
        fields.remove("collaboration");
    }
    let accept_raw = object_file("accept.json");
    let cost_raw = object_file("cost.json");

    let mut events_raw: Vec<String> = Vec::new();
    let mut ev_ssi_hazards = 0usize;
    let mut ev_structural_merges = 0usize;
    let mut task_killed = 0usize;
    let mut task_survived = 0usize;
    let mut audit_killed = 0usize;
    let mut audit_survived = 0usize;
    if let Ok(ev_text) = fs::read_to_string(run_dir.join("events.jsonl")) {
        for val in ev_text.lines().filter_map(parse_json_object) {
            match val.get("event").and_then(JsonVal::as_str) {
                Some("ssi_hazard") => ev_ssi_hazards += 1,
                Some("structural_merge") => {
                    if val
                        .get("resolved_hunks")
                        .and_then(JsonVal::as_u64)
                        .is_some_and(|n| n > 0)
                    {
                        ev_structural_merges += 1;
                    }
                }
                Some("mutation_verdict") => {
                    let killed = val
                        .get("killed")
                        .and_then(JsonVal::as_u64)
                        .and_then(|n| usize::try_from(n).ok())
                        .unwrap_or(0);
                    let survived = val
                        .get("survived")
                        .and_then(JsonVal::as_u64)
                        .and_then(|n| usize::try_from(n).ok())
                        .unwrap_or(0);
                    // Task verdicts accumulate. The run audit covers the same changes.
                    match val.get("scope").and_then(JsonVal::as_str) {
                        Some("run" | "") | None => {
                            audit_killed = audit_killed.max(killed);
                            audit_survived = audit_survived.max(survived);
                        }
                        Some(_) => {
                            task_killed = task_killed.saturating_add(killed);
                            task_survived = task_survived.saturating_add(survived);
                        }
                    }
                }
                _ => {}
            }
            events_raw.push(val.to_json_string());
        }
    }

    let mutation_proof = crate::mutation::load_proof_certificate(run_dir);
    let mut semantic_metrics =
        crate::inspection::semantic_metrics_from_summary(&summary_val, mutation_proof.as_ref());
    if matches!(summary_val, JsonVal::Null) {
        semantic_metrics.ssi_hazards = semantic_metrics.ssi_hazards.max(ev_ssi_hazards);
        semantic_metrics.structural_merges =
            semantic_metrics.structural_merges.max(ev_structural_merges);
        semantic_metrics.mutants_killed = semantic_metrics
            .mutants_killed
            .max(task_killed)
            .max(audit_killed);
        semantic_metrics.mutants_survived = semantic_metrics
            .mutants_survived
            .max(task_survived)
            .max(audit_survived);
    }
    let mutation_proof_raw =
        crate::inspection::mutation_proof_json(mutation_proof.as_ref(), true).to_json_string();
    let semantic_metrics_raw = semantic_metrics.json().to_json_string();

    // Worker transcripts and prompts can contain delivered mail, including
    // mail echoed back by a live runner.
    let has_mail = fs::symlink_metadata(run_dir.join("communication")).is_ok();
    let agent_dirs = inspect_agent_dirs(run_dir, !has_mail);
    for info in agent_dirs.values() {
        let Some(raw) = &info.raw_summary else {
            continue;
        };
        let from = format!("\"summary\":\"{}\"", json_escape(raw));
        let to = format!("\"summary\":\"{}\"", json_escape(&info.summary));
        for event in &mut events_raw {
            *event = event.replace(&from, &to);
        }
    }
    let rollback_ref = load_manifest_extra(run_dir, "rollback_ref")
        .filter(|r| !r.is_empty())
        .map_or_else(|| "null".to_owned(), |r| format!("\"{}\"", json_escape(&r)));

    let costs = RunCosts::read(run_dir, &disposition)?;
    let collaboration = crate::dashboard::collaboration(
        run_dir,
        manifest.as_ref(),
        tasks.as_ref(),
        &disposition,
        &summary_val,
        costs.total,
    );
    if let JsonVal::Obj(fields) = &mut summary_val {
        if !matches!(collaboration, JsonVal::Null) {
            fields.insert("collaboration".into(), collaboration.clone());
        }
    }

    let rows_json: Vec<String> = disposition.row_order
        .iter()
        .map(|agent| {
            let r = &disposition.rows[agent];
            let info = agent_dirs.get(&r.agent).cloned().unwrap_or_default();
            format!(
                "{{\"agent\":\"{}\",\"outcome\":\"{}\",\"checkout_s\":{:.3},\"agent_s\":{:.3},\"queue_s\":{:.3},\"merge_s\":{:.3},\"test_s\":{:.3},\"commit\":\"{}\",\"resolution\":\"{}\",\"repair_s\":{:.3},\"detail\":\"{}\",\"summary\":\"{}\",\"depends_on\":{},\"files\":{},\"logs\":{},\"cost_usd\":{},\"log_tail\":{}}}",
                json_escape(&r.agent),
                json_escape(&r.outcome),
                r.checkout_s,
                r.agent_s,
                r.queue_s,
                r.merge_s,
                r.test_s,
                json_escape(&r.commit),
                json_escape(&r.resolution),
                r.repair_s,
                json_escape(&r.detail),
                json_escape(&info.summary),
                json_string_array(&info.depends_on),
                json_string_array(&info.files),
                json_string_array(&info.logs),
                json_cost(costs.agent(agent)),
                json_string_array(&info.log_tail)
            )
        })
        .collect();

    let live_agents_json: Vec<String> = agent_dirs
        .iter()
        .map(|(agent, info)| {
            format!(
                "{{\"agent\":\"{}\",\"worker\":\"{}\",\"working\":{},\"summary\":\"{}\",\"depends_on\":{},\"files\":{},\"logs\":{},\"cost_usd\":{},\"log_tail\":{}}}",
                json_escape(agent),json_escape(&info.worker), info.working,
                json_escape(&info.summary),
                json_string_array(&info.depends_on),
                json_string_array(&info.files),
                json_string_array(&info.logs),
                json_cost(costs.agent(agent)),
                json_string_array(&info.log_tail)
            )
        })
        .collect();

    Ok(format!(
        "{{\"run_name\":\"{}\",\"base\":\"{}\",\"publication\":{},\"can_resume\":{},\"summary\":{},\"accept\":{},\"cost\":{},\"rollback_ref\":{},\"total_cost_usd\":{},\"rows\":[{}],\"live_agents\":[{}],\"events\":[{}],\"dashboard\":{},\"mutation_proof\":{},\"semantic_metrics\":{},\"collaboration\":{}}}",
        json_escape(&run_name),
        json_escape(&disposition.base),
        publication,
        can_resume.map_or_else(|| "null".to_owned(), |value| value.to_string()),
        summary_val.to_json_string(),
        accept_raw,
        cost_raw,
        rollback_ref,
        json_cost(costs.total),
        rows_json.join(","),
        live_agents_json.join(","),
        events_raw.join(","),
        dashboard.to_json_string(),
        mutation_proof_raw,
        semantic_metrics_raw,
        collaboration.to_json_string()
    ))
}

/// Parse one JSON object of a sane size. Nothing else may be spliced into the run state.
fn parse_json_object(text: &str) -> Option<JsonVal> {
    let text = text.trim();
    if text.len() > MAX_EMBEDDED_JSON || !text.starts_with('{') {
        return None;
    }
    match parse_json(text) {
        Ok(value @ JsonVal::Obj(_)) => Some(value),
        _ => None,
    }
}

/// `text` re-serialized by this crate's own JSON writer, if it is one JSON
/// object of a sane size. Nothing else may be spliced into the run state.
fn json_object(text: &str) -> Option<String> {
    parse_json_object(text).map(|value| value.to_json_string())
}

/// Largest single JSON record (a summary file or one event line) embedded.
const MAX_EMBEDDED_JSON: usize = 4 << 20;

/// JSON text made safe to place inside `<script type="application/json">`:
/// no `<`, `>` or `&` survives, so nothing in it can close the element or open
/// markup, and the two line separators that JSON allows raw are escaped too.
/// In valid JSON these characters occur only inside strings, where the
/// `\uXXXX` form means the same thing.
pub(crate) fn embed_json(json: &str) -> String {
    let mut out = String::with_capacity(json.len() + 64);
    for c in json.chars() {
        match c {
            '<' => out.push_str("\\u003c"),
            '>' => out.push_str("\\u003e"),
            '&' => out.push_str("\\u0026"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            c => out.push(c),
        }
    }
    out
}

/// Render a standalone, zero-dependency HTML page visualizing the swarm run as
/// interlocking building blocks.
pub fn render_viz_html(run_dir: &Path, live_poll_ms: Option<u64>) -> io::Result<String> {
    Ok(render_html(run_dir, live_poll_ms, false)?.body)
}

/// `live_serve` enables the control buttons, which need the HTTP API of
/// `serve_viz`.
pub(crate) fn render_html(
    run_dir: &Path,
    live_poll_ms: Option<u64>,
    live_serve: bool,
) -> io::Result<Response> {
    let initial_json = load_run_state_json(run_dir)?;
    let nonce = new_token()?;
    let uses_api = live_serve || live_poll_ms.unwrap_or_default() > 0;
    let connect = if uses_api { "'self'" } else { "'none'" };
    // Inline styles support the timeline and agent colours. Only scripts
    // bearing this page's nonce may execute, even on a file: export.
    let csp = format!(
        "default-src 'none'; script-src 'nonce-{nonce}'; style-src 'unsafe-inline'; \
         connect-src {connect}; base-uri 'none'; form-action 'none'; object-src 'none'"
    );
    let poll_val = live_poll_ms
        .map(|ms| ms.to_string())
        .unwrap_or_else(|| "0".to_owned());
    let body = VIZ_HTML_TEMPLATE
        .replace(
            "__TOKEN_SCRIPT__",
            if uses_api { LIVE_TOKEN_SCRIPT } else { "" },
        )
        .replace("__CSP__", &csp)
        .replace("__NONCE__", &nonce)
        .replace("__BLOCKS_HTML__", include_str!("blocks.html"))
        .replace("__BLOCKS_CSS__", include_str!("blocks.css"))
        .replace("__BLOCKS_JS__", include_str!("blocks.js"))
        .replace("__BLOCKS_HTTP__", include_str!("blocks-http.js"))
        .replace("__OVERVIEW_CSS__", include_str!("dashboard.css"))
        .replace("__OVERVIEW_JS__", include_str!("dashboard.js"))
        .replace("__POLL_MS__", &poll_val)
        .replace("__LIVE_FLAG__", if live_serve { "true" } else { "false" })
        // The run state is data, never script: it sits in a JSON data block
        // that the page reads with `JSON.parse`.
        .replace("__INITIAL_DATA__", &embed_json(&initial_json));
    Ok(Response {
        status: "200 OK",
        content_type: "text/html; charset=utf-8",
        csp,
        body,
    })
}

/// Write a standalone interactive HTML visualization for `run_dir` to `out_path`.
pub fn write_viz_html(run_dir: &Path, out_path: &Path) -> io::Result<PathBuf> {
    let html = render_viz_html(run_dir, None)?;
    if let Some(parent) = out_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    swarm_workspace::write_atomic(out_path, html.as_bytes())?;
    Ok(out_path.to_path_buf())
}

/// 128 random bits from the operating system, in hex. There is no fallback:
/// without real randomness the control plane does not start.
pub(crate) fn new_token() -> io::Result<String> {
    let mut bytes = [0u8; 16];
    fs::File::open("/dev/urandom")
        .and_then(|mut source| source.read_exact(&mut bytes))
        .map_err(|error| {
            io::Error::other(format!(
                "cannot read /dev/urandom for the access token or script nonce: {error}"
            ))
        })?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

pub(crate) struct Response {
    pub(crate) status: &'static str,
    pub(crate) content_type: &'static str,
    pub(crate) csp: String,
    pub(crate) body: String,
}

// Remove the credential before parsing the potentially large state block.
const LIVE_TOKEN_SCRIPT: &str = r#"<script nonce="__NONCE__">
const SWARM_TOKEN = (() => {
  const url = new URL(location.href);
  const token = url.searchParams.get("token") || "";
  if (url.searchParams.has("token")) {
    url.searchParams.delete("token");
    history.replaceState(history.state, "", url.href);
  }
  return token;
})();
</script>"#;

const VIZ_HTML_TEMPLATE: &str = r##"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8" />
<meta http-equiv="Content-Security-Policy" content="__CSP__" />
<meta name="referrer" content="no-referrer" />
__TOKEN_SCRIPT__
<meta name="viewport" content="width=device-width, initial-scale=1" />
<title>Swarm Blocks — Agent Construction View</title>
<style>
__BLOCKS_CSS__
__OVERVIEW_CSS__
</style>
</head>
<body>
__BLOCKS_HTML__
<script type="application/json" id="swarm-data">__INITIAL_DATA__</script>
<script nonce="__NONCE__">
__OVERVIEW_JS__
__BLOCKS_JS__
__BLOCKS_HTTP__
</script>
</body>
</html>
"##;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_mutation_metrics_sum_tasks_and_take_the_max_with_the_run_audit() {
        let dir =
            std::env::temp_dir().join(format!("swarm-blocks-mutations-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let events = r#"{"event":"mutation_verdict","scope":"first","killed":3,"survived":2}
{"event":"mutation_verdict","scope":"second","killed":4,"survived":1}
"#;
        let metrics = |log: &str| {
            fs::write(dir.join("events.jsonl"), log).unwrap();
            let state = parse_json(&load_run_state_json(&dir).unwrap()).unwrap();
            let metrics = state.get("semantic_metrics").unwrap();
            (
                metrics.get("mutants_killed").and_then(JsonVal::as_u64),
                metrics.get("mutants_survived").and_then(JsonVal::as_u64),
            )
        };
        assert_eq!(metrics(events), (Some(7), Some(3)));
        let audit = r#"{"event":"mutation_verdict","scope":"run","killed":9,"survived":1}"#;
        assert_eq!(metrics(&format!("{events}{audit}")), (Some(9), Some(3)));
        fs::remove_dir_all(dir).unwrap();
    }
}
