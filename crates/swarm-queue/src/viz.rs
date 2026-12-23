//! Building-blocks visualizer (`swarm viz`) for live and completed swarm runs.
//!
//! Reads `<run-dir>/events.jsonl` (when present) together with `results.tsv`,
//! `summary.json`, and optional benchmark files
//! (`accept.json`, `cost.json`), producing either a self-contained HTML file or
//! a live auto-refreshing HTTP dashboard powered solely by `std::net`.

use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
#[cfg(test)]
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;
use swarm_workspace::disk::{slot_is_locked, try_lock_slot, FlockGuard};

use crate::control;
use crate::json::json_escape;
use crate::json::{parse_json, JsonVal};
use crate::lifecycle::{
    auto_merge_branch_retested, load_manifest_extra, load_run_manifest, manual_merge_branch,
    pending_tasks_for_resume, rollback_merge,
};
use crate::process::RunContext;
use crate::util::now_unix;
use crate::util::unique_run_id;
#[cfg(test)]
use crate::{intent::extract_task_summary, process::git};

#[cfg(test)]
use crate::blocks::{
    embed_json, inspect_agent_dirs, read_log_tail, tail_log, LOG_TAIL_BYTES, LOG_TAIL_MAX_BYTES,
    LOG_TAIL_MAX_CHARS, MAX_AGENT_FILE_BYTES,
};
pub use crate::blocks::{load_run_state_json, render_viz_html, write_viz_html};
use crate::blocks::{new_token, render_html, Response};

/// Serve a live auto-refreshing building-blocks visualizer for `run_dir` on
/// `127.0.0.1:<port>`.
///
/// The server can merge, roll back and kill, so every request must present a
/// random token made for this launch. It is printed once, inside the URL to
/// open; other local processes and pages from other origins do not have it.
pub fn serve_viz(run_dir: &Path, port: u16) -> io::Result<()> {
    let listener = TcpListener::bind(("127.0.0.1", port))?;
    let auth = Arc::new(Auth {
        token: new_token()?,
        port: listener.local_addr()?.port(),
    });
    println!(
        "Swarm Blocks live view: http://127.0.0.1:{}/?token={}  (watching {})",
        auth.port,
        auth.token,
        run_dir.display()
    );
    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        let run_dir = run_dir.to_path_buf();
        let auth = Arc::clone(&auth);
        // One thread each, so an idle connection or a slow merge does not
        // stall polling.
        thread::spawn(move || {
            let _ = handle_http_client(stream, &run_dir, &auth);
        });
    }
    Ok(())
}

/// What a request must match to be served.
struct Auth {
    token: String,
    port: u16,
}

/// Compare without stopping at the first difference.
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

const MAX_HEAD_BYTES: u64 = 16 * 1024;
const MAX_BODY_BYTES: usize = 64 * 1024;
const MAX_DIFF_BYTES: usize = 200 * 1024;
const SOCKET_TIMEOUT: Duration = Duration::from_secs(10);
const MERGE_TIMEOUT: Duration = Duration::from_secs(240);

/// Held while changing the repository, so merges and rollbacks never overlap.
static REPO_LOCK: Mutex<()> = Mutex::new(());

struct Request {
    method: String,
    path: String,
    query: String,
    host: Option<String>,
    origin: Option<String>,
    token: Option<String>,
    content_type: Option<String>,
    body: Vec<u8>,
}

impl Response {
    fn json(status: &'static str, body: String) -> Self {
        Self {
            status,
            content_type: "application/json; charset=utf-8",
            csp: "default-src 'none'".into(),
            body,
        }
    }

    fn error(status: &'static str, message: &str) -> Self {
        Self::json(
            status,
            format!("{{\"error\":\"{}\"}}", json_escape(message)),
        )
    }

    fn from_io_error(err: &io::Error) -> Self {
        let status = match err.kind() {
            io::ErrorKind::InvalidInput => "400 Bad Request",
            io::ErrorKind::NotFound => "404 Not Found",
            _ => "500 Internal Server Error",
        };
        Self::error(status, &err.to_string())
    }
}

/// Parse one request. The inner `Err` is a response rejecting it.
fn read_request(reader: &mut impl BufRead) -> io::Result<Result<Request, Response>> {
    let bad = |message| Ok(Err(Response::error("400 Bad Request", message)));
    let mut head = Read::take(&mut *reader, MAX_HEAD_BYTES);
    let mut line = String::new();
    head.read_line(&mut line)?;
    let mut parts = line.split_whitespace();
    let (Some(method), Some(target)) = (parts.next(), parts.next()) else {
        return bad("malformed request line");
    };
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let mut request = Request {
        method: method.to_owned(),
        path: path.to_owned(),
        query: query.to_owned(),
        host: None,
        origin: None,
        token: None,
        content_type: None,
        body: Vec::new(),
    };
    let mut length = 0usize;
    loop {
        let mut header = String::new();
        if head.read_line(&mut header)? == 0 {
            // End of stream, unless the size limit cut the headers off.
            if head.limit() == 0 {
                return bad("request headers too large");
            }
            break;
        }
        let header = header.trim_end();
        if header.is_empty() {
            break;
        }
        let Some((name, value)) = header.split_once(':') else {
            continue;
        };
        let value = value.trim();
        if name.eq_ignore_ascii_case("content-length") {
            match value.parse() {
                Ok(n) => length = n,
                Err(_) => return bad("invalid Content-Length"),
            }
        } else if name.eq_ignore_ascii_case("host") {
            request.host = Some(value.to_owned());
        } else if name.eq_ignore_ascii_case("origin") {
            request.origin = Some(value.to_owned());
        } else if name.eq_ignore_ascii_case("x-swarm-token") {
            request.token = Some(value.to_owned());
        } else if name.eq_ignore_ascii_case("content-type") {
            request.content_type = Some(value.to_owned());
        }
    }
    if length > MAX_BODY_BYTES {
        // Drain a bounded amount so the client can read the reply instead of
        // seeing the connection reset.
        let drain = length.min(4 * MAX_BODY_BYTES) as u64;
        io::copy(&mut Read::take(&mut *reader, drain), &mut io::sink())?;
        return Ok(Err(Response::error(
            "413 Payload Too Large",
            "request body exceeds 64 KB",
        )));
    }
    request.body = vec![0; length];
    reader.read_exact(&mut request.body)?;
    Ok(Ok(request))
}

/// Whether `authority` is exactly this server: a loopback name and its port.
fn is_served_authority(authority: &str, port: u16) -> bool {
    ["localhost", "127.0.0.1", "[::1]"]
        .iter()
        .any(|host| authority.eq_ignore_ascii_case(&format!("{host}:{port}")))
}

fn handle_http_client(mut stream: TcpStream, run_dir: &Path, auth: &Auth) -> io::Result<()> {
    stream.set_read_timeout(Some(SOCKET_TIMEOUT))?;
    stream.set_write_timeout(Some(SOCKET_TIMEOUT))?;
    let mut reader = BufReader::new(stream.try_clone()?);
    if reader.fill_buf()?.is_empty() {
        return Ok(());
    }
    let response = match read_request(&mut reader)? {
        Ok(request) => match authorize(&request, auth) {
            Ok(()) => route(&request, run_dir),
            Err(rejection) => rejection,
        },
        Err(rejection) => rejection,
    };
    let head = format!(
        "HTTP/1.1 {}\r\nContent-Type: {}\r\nContent-Security-Policy: {}; frame-ancestors 'none'\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nX-Frame-Options: DENY\r\nX-Content-Type-Options: nosniff\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        response.status,
        response.content_type,
        response.csp,
        response.body.len()
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(response.body.as_bytes())?;
    stream.flush()
}

/// Every route, reads included, passes through here first.
fn authorize(request: &Request, auth: &Auth) -> Result<(), Response> {
    // A foreign Host means DNS rebinding: a remote page resolving to loopback.
    let Some(host) = request.host.as_deref() else {
        return Err(Response::error("403 Forbidden", "missing Host header"));
    };
    if !is_served_authority(host, auth.port) {
        return Err(Response::error(
            "403 Forbidden",
            "Host is not this server's address",
        ));
    }
    // A browser names the page that sent the request. Only this server's own
    // page may: another port on localhost is another origin.
    if let Some(origin) = request.origin.as_deref() {
        let same = origin
            .strip_prefix("http://")
            .is_some_and(|authority| authority.eq_ignore_ascii_case(host));
        if !same {
            return Err(Response::error(
                "403 Forbidden",
                "Origin is not this server's own page",
            ));
        }
    }
    // The token travels in a header. Only the page itself may also be opened
    // with it in the URL, which is how the page learns it.
    let page = request.method == "GET" && matches!(request.path.as_str(), "/" | "/index.html");
    let from_query = request
        .query
        .split('&')
        .find_map(|pair| pair.strip_prefix("token="))
        .filter(|_| page);
    let presented = request.token.as_deref().or(from_query).unwrap_or("");
    if !constant_time_eq(presented.as_bytes(), auth.token.as_bytes()) {
        return Err(Response::error(
            "401 Unauthorized",
            "missing or wrong access token: open the URL printed by `swarm viz --serve`",
        ));
    }
    if request.method == "POST" {
        let json = request.content_type.as_deref().is_some_and(|value| {
            value
                .split(';')
                .next()
                .is_some_and(|kind| kind.trim().eq_ignore_ascii_case("application/json"))
        });
        if !json {
            return Err(Response::error(
                "415 Unsupported Media Type",
                "POST requires Content-Type: application/json",
            ));
        }
    }
    Ok(())
}

fn route(request: &Request, run_dir: &Path) -> Response {
    let body = &request.body;
    let result = match (request.method.as_str(), request.path.as_str()) {
        ("GET", "/data.json") => {
            load_run_state_json(run_dir).map(|json| Response::json("200 OK", json))
        }
        ("GET", "/" | "/index.html") => render_html(run_dir, Some(1000), true),
        ("GET", "/api/diff") => api_diff(&request.query, run_dir),
        ("POST", "/api/worker") => parse_body(body).and_then(|b| {
            crate::autopilot::select_worker(
                run_dir,
                required_field(&b, "worker")?,
                required_field(&b, "version")?,
            )?;
            Ok(ok_message("Worker saved for the next Autopilot run"))
        }),
        ("POST", "/api/merge") => api_merge(run_dir),
        ("POST", "/api/rollback") => parse_body(body).and_then(|b| api_rollback(&b, run_dir)),
        ("POST", "/api/kill") => parse_body(body).and_then(|b| {
            let agent = required_field(&b, "agent")?;
            control::kill_worker(run_dir, agent).map(|message| ok_message(&message))
        }),
        ("POST", "/api/rescue") => parse_body(body).and_then(|b| {
            let agent = required_field(&b, "agent")?;
            let hint = b.get("hint").and_then(JsonVal::as_str);
            control::request_rescue(run_dir, agent, hint).map(|message| ok_message(&message))
        }),
        ("POST", "/api/resume") => Ok(api_resume(run_dir)),
        (
            _,
            "/" | "/index.html" | "/data.json" | "/api/diff" | "/api/merge" | "/api/rollback"
            | "/api/kill" | "/api/rescue" | "/api/resume" | "/api/worker",
        ) => Ok(Response::error(
            "405 Method Not Allowed",
            "method not allowed",
        )),
        _ => Ok(Response::error("404 Not Found", "not found")),
    };
    result.unwrap_or_else(|err| Response::from_io_error(&err))
}

fn invalid_input(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

/// The JSON object in a request body. An empty body is an empty object.
fn parse_body(body: &[u8]) -> io::Result<JsonVal> {
    let text = std::str::from_utf8(body).map_err(|_| invalid_input("body is not UTF-8"))?;
    let text = if text.trim().is_empty() { "{}" } else { text };
    match parse_json(text) {
        Ok(value @ JsonVal::Obj(_)) => Ok(value),
        _ => Err(invalid_input("body must be a JSON object")),
    }
}

fn required_field<'a>(body: &'a JsonVal, key: &str) -> io::Result<&'a str> {
    body.get(key)
        .and_then(JsonVal::as_str)
        .ok_or_else(|| invalid_input(format!("missing string field: {key}")))
}

fn ok_message(message: &str) -> Response {
    Response::json(
        "200 OK",
        format!("{{\"ok\":true,\"message\":\"{}\"}}", json_escape(message)),
    )
}

fn api_diff(query: &str, run_dir: &Path) -> io::Result<Response> {
    let commit = query
        .split('&')
        .find_map(|pair| pair.strip_prefix("commit="))
        .ok_or_else(|| invalid_input("missing query parameter: commit"))?;
    let manifest = load_run_manifest(run_dir)?;
    let diff = control::read_block_diff(&manifest.repo, Some(run_dir), commit, MAX_DIFF_BYTES)?;
    Ok(Response::json(
        "200 OK",
        format!(
            "{{\"commit\":\"{}\",\"diff\":\"{}\"}}",
            json_escape(commit),
            json_escape(&diff)
        ),
    ))
}

/// Merge the run's branch, verified first with the run's own test command.
fn api_merge(run_dir: &Path) -> io::Result<Response> {
    let manifest = load_run_manifest(run_dir)?;
    let _guard = REPO_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    crate::dashboard::guard_merge(run_dir)?;
    let ctx = RunContext::isolated(true);
    // The test command is the gate, not an outcome check: its rerun must not
    // leave `final-check.log`, which reports read as a passed final check.
    let test = manifest.test.trim();
    let outcome = if test.is_empty() {
        manual_merge_branch(
            &manifest.repo,
            &manifest.branch,
            &manifest.base,
            None,
            None,
            run_dir,
            Some(MERGE_TIMEOUT),
            &ctx,
        )
    } else {
        auto_merge_branch_retested(
            &manifest.repo,
            &manifest.branch,
            &manifest.base,
            test,
            run_dir,
            Some(MERGE_TIMEOUT),
            &ctx,
        )
    }?;
    Ok(Response::json(
        "200 OK",
        format!(
            "{{\"merged\":true,\"target_branch\":\"{}\",\"rollback_ref\":\"{}\",\"merged_tip\":\"{}\"}}",
            json_escape(&outcome.target_branch),
            json_escape(&outcome.rollback_ref),
            json_escape(&outcome.merged_tip)
        ),
    ))
}

fn api_rollback(body: &JsonVal, run_dir: &Path) -> io::Result<Response> {
    let rollback_ref = match body.get("rollback_ref") {
        Some(_) => required_field(body, "rollback_ref")?.to_owned(),
        None => load_manifest_extra(run_dir, "rollback_ref")
            .ok_or_else(|| invalid_input("no rollback_ref recorded for this run"))?,
    };
    // The HTTP API accepts only full checkpoint names, never CLI shorthand.
    let slug = rollback_ref
        .strip_prefix("refs/swarm/pre-merge/")
        .or_else(|| rollback_ref.strip_prefix("refs/swarm/pre-publish/"));
    if !slug.is_some_and(|s| {
        !s.is_empty()
            && !s.starts_with('.')
            && !s.ends_with('.')
            && !s.ends_with(".lock")
            && !s.contains("..")
            && s.bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
    }) {
        return Err(invalid_input(
            "rollback_ref must name a checkpoint under refs/swarm/pre-merge/ or refs/swarm/pre-publish/",
        ));
    }
    let manifest = load_run_manifest(run_dir)?;
    let _guard = REPO_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if crate::activity::live(run_dir, 0) {
        return Err(invalid_input("wait for the run to finish before rollback"));
    }
    let restored = rollback_merge(&manifest.repo, &rollback_ref)?;
    Ok(Response::json(
        "200 OK",
        format!(
            "{{\"rolled_back\":true,\"rollback_ref\":\"{}\",\"restored_tip\":\"{}\"}}",
            json_escape(&rollback_ref),
            json_escape(&restored)
        ),
    ))
}

/// What `POST /api/resume` would start, decided without starting anything.
struct ResumePlan {
    /// The run directory, without a trailing slash.
    run_dir: String,
    /// The directory `swarm resume` writes into.
    resume_dir: String,
    branch: String,
    pending: usize,
}

/// Works out whether `run_dir` can resume. The error names the run directory
/// and says why it cannot.
fn plan_resume(run_dir: &Path) -> Result<ResumePlan, String> {
    // A trailing slash would nest the `-resume` directory inside the old run.
    let text = run_dir.to_string_lossy();
    let run = text.trim_end_matches('/');
    let run_path = Path::new(run);
    let manifest = load_run_manifest(run_path).map_err(|e| format!("cannot resume {run}: {e}"))?;
    crate::lifecycle::check_resume_compatibility(run_path).map_err(|e| e.to_string())?;
    let pending = pending_tasks_for_resume(run_path, &manifest)
        .map_err(|e| format!("cannot resume {run}: {e}"))?;
    if pending.is_empty() {
        return Err(format!(
            "cannot resume {run}: nothing to resume, no task is pending"
        ));
    }
    Ok(ResumePlan {
        run_dir: run.to_owned(),
        resume_dir: format!("{run}-resume"),
        branch: format!("{}-resume", manifest.branch),
        pending: pending.len(),
    })
}

// Reserve across dashboard processes, including the interval before the CLI
// takes its own .activity-resume lock. The reaper owns this until child exit.
fn reserve_resume(run_dir: &Path) -> Result<FlockGuard, String> {
    let dir = run_dir.join(".activity-viz-resume");
    let guard = fs::create_dir(&dir)
        .or_else(|err| {
            if err.kind() == io::ErrorKind::AlreadyExists && dir.symlink_metadata()?.is_dir() {
                Ok(())
            } else {
                Err(err)
            }
        })
        .and_then(|()| try_lock_slot(&dir))
        .map_err(|e| format!("cannot reserve resume for {}: {e}", run_dir.display()))?
        .ok_or_else(|| format!("resume already running for {}", run_dir.display()))?;
    if crate::activity::live(run_dir, 0) || slot_is_locked(&run_dir.join(".activity-resume")) {
        return Err(format!(
            "cannot resume {} while it is still active",
            run_dir.display()
        ));
    }
    Ok(guard)
}

/// Starts `swarm resume <run-dir>` detached, with its output in a log under the
/// MCP tool's default log directory. A thread reaps the child when it exits.
fn spawn_resume(run_dir: &str, reservation: FlockGuard) -> io::Result<()> {
    let exe = std::env::current_exe()?;
    let log_dir = crate::config::mcp_data_dir().join("logs");
    fs::create_dir_all(&log_dir)?;
    let log_path = log_dir.join(format!(
        "{}.log",
        unique_run_id("swarm-resume-", now_unix())
    ));
    let log = fs::File::create_new(&log_path)?;
    let mut child = Command::new(exe)
        .args(["resume", run_dir])
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log)
        .spawn()?;
    thread::spawn(move || {
        let _ = child.wait();
        drop(reservation);
    });
    Ok(())
}

/// Starts the run's resume and answers with the directory and branch it uses.
fn api_resume(run_dir: &Path) -> Response {
    let _guard = REPO_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let reservation = match reserve_resume(run_dir) {
        Ok(guard) => guard,
        Err(message) => return Response::error("409 Conflict", &message),
    };
    let plan = match plan_resume(run_dir) {
        Ok(plan) => plan,
        Err(message) => return Response::error("409 Conflict", &message),
    };
    if Path::new(&plan.resume_dir).symlink_metadata().is_ok() {
        return Response::error(
            "409 Conflict",
            &format!("resume destination {} already exists", plan.resume_dir),
        );
    }
    if let Err(e) = spawn_resume(&plan.run_dir, reservation) {
        return Response::error(
            "500 Internal Server Error",
            &format!("failed to start swarm resume for {}: {e}", plan.run_dir),
        );
    }
    Response::json(
        "200 OK",
        format!(
            "{{\"resumed\":true,\"run_dir\":\"{}\",\"branch\":\"{}\",\"pending\":{}}}",
            json_escape(&plan.resume_dir),
            json_escape(&plan.branch),
            plan.pending
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::EventLog;

    #[test]
    fn viz_loads_events_and_renders_html() {
        let dir = std::env::temp_dir().join(format!("swarm-viz-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let log = EventLog::open(&dir);
        log.run_start(
            "integration/demo",
            "abc12345",
            "land",
            &[("agent-1".into(), "Add loyalty discount".into())],
        );
        log.block_landed(
            "agent-1",
            "def67890",
            "land",
            "Add loyalty discount",
            &["billing/calc.py".into()],
            4.2,
            0.3,
        );
        log.run_finished("integration/demo", "def67890", 1, 1, 5.0);

        let html = render_viz_html(&dir, None).unwrap();
        assert!(html.contains("Swarm Blocks"));
        assert!(html.contains("Add loyalty discount"));
        assert!(html.contains("billing/calc.py"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn viz_renders_quarantine_and_blueprint_for_rejected_rows() {
        let dir = std::env::temp_dir().join(format!("swarm-viz-reject-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("results.tsv"),
            "agent-2\ttest_failed\t0.1\t2.0\t0.0\t0.1\t0.4\t-\t-\t0.0\n",
        )
        .unwrap();

        let log = EventLog::open(&dir);
        log.guard_verdict("agent-2", "protect", false, "edited </script> fixture");
        log.block_rejected("agent-2", "test_failed", "gate exited 1");

        let html = render_viz_html(&dir, None).unwrap();
        assert!(html.contains("Quarantined / Blocked"));
        assert!(html.contains("id=\"quarantine\""));
        assert!(html.contains("brick rejected"));
        assert!(html.contains("File-Overlap Blueprint"));
        assert!(html.contains("id=\"blueprint\""));
        assert!(html.contains("\"outcome\":\"test_failed\""));
        assert!(html.contains("gate exited 1"));
        // Rejection text must not terminate the data block early.
        assert!(html.contains(r"edited \u003c/script\u003e fixture"));
        assert_eq!(html.matches("</script>").count(), 2);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn viz_parses_costs_and_log_tail_from_agent_logs() {
        let dir = std::env::temp_dir().join(format!("swarm-viz-cost-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("agent-1")).unwrap();
        fs::create_dir_all(dir.join("agent-2")).unwrap();
        fs::write(
            dir.join("agent-1/agent.log"),
            "first\nsecond\n\n{\"total_cost_usd\": 0.25}\nthird\nfourth\n{\"total_cost_usd\":0.5}\n",
        )
        .unwrap();
        fs::write(
            dir.join("agent-2/agent.log"),
            "{\"type\":\"result\",\"total_cost_usd\":1.5}\n",
        )
        .unwrap();
        fs::write(
            dir.join("results.tsv"),
            "agent-1\taccepted\t0.1\t2.0\t0.0\t0.1\t0.4\t-\t-\t0.0\n",
        )
        .unwrap();

        let json = load_run_state_json(&dir).unwrap();
        assert!(json.contains("\"total_cost_usd\":2.250000,\"rows\""));
        // agent-1 appears in both `rows` and `live_agents`.
        let first = "\"cost_usd\":0.750000,\"log_tail\":[\"second\",\"third\",\"fourth\"]";
        assert_eq!(json.matches(first).count(), 2);
        assert!(json.contains("\"cost_usd\":1.500000"));

        fs::write(dir.join("cost.json"), "{\"total_usd\": 9.5}").unwrap();
        let json = load_run_state_json(&dir).unwrap();
        assert!(json.contains("\"total_cost_usd\":9.500000,\"rows\""));
        assert!(json.contains("\"cost_usd\":0.750000"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn viz_strips_frontmatter_and_surfaces_depends_on_and_rollback_ref() {
        let dir = std::env::temp_dir().join(format!("swarm-viz-deps-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("agent-1")).unwrap();
        let task = "---\nname: api\ndepends_on: [schema, auth]\n---\nImplement the API.\n";
        fs::write(
            dir.join("agent-1/prompt.md"),
            format!("Land your work.\n\n# Your task\n{task}"),
        )
        .unwrap();
        fs::write(
            dir.join("results.tsv"),
            "agent-1\tdependency_failed\t0.0\t0.0\t0.0\t0.0\t0.0\t-\t-\t0.0\n",
        )
        .unwrap();
        EventLog::open(&dir).run_start(
            "integration/demo",
            "abc12345",
            "land",
            &[("agent-1".into(), extract_task_summary(task))],
        );

        let json = load_run_state_json(&dir).unwrap();
        assert!(json.contains("\"rollback_ref\":null"));
        let deps = "\"summary\":\"Implement the API.\",\"depends_on\":[\"schema\",\"auth\"]";
        // Both `rows` and `live_agents`.
        assert_eq!(json.matches(deps).count(), 2);
        assert!(!json.contains("---"));

        crate::lifecycle::save_manifest_extra(&dir, "rollback_ref", "refs/swarm/pre-merge/demo")
            .unwrap();
        let json = load_run_state_json(&dir).unwrap();
        assert!(json.contains("\"rollback_ref\":\"refs/swarm/pre-merge/demo\""));

        let html = render_viz_html(&dir, None).unwrap();
        assert!(html.contains("budget_exceeded"));
        assert!(html.contains("dependency failed"));
        let _ = fs::remove_dir_all(&dir);
    }

    /// Send one raw request through `handle_http_client`.
    fn exchange(run_dir: &Path, request: &str) -> (String, String) {
        let (head, body) = exchange_with_headers(run_dir, request);
        (head.lines().next().unwrap().to_owned(), body)
    }

    fn exchange_with_headers(run_dir: &Path, request: &str) -> (String, String) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (server, _) = listener.accept().unwrap();
        let mut writer = client.try_clone().unwrap();
        let request = request.to_owned();
        // Concurrently, in case the request outgrows the socket buffer.
        let send = thread::spawn(move || writer.write_all(request.as_bytes()));
        handle_http_client(server, run_dir, &test_auth()).unwrap();
        send.join().unwrap().unwrap();
        let mut reply = String::new();
        client.read_to_string(&mut reply).unwrap();
        let (head, body) = reply.split_once("\r\n\r\n").unwrap();
        (head.to_owned(), body.to_owned())
    }

    const TOKEN: &str = "0123456789abcdef0123456789abcdef";

    fn test_auth() -> Auth {
        Auth {
            token: TOKEN.to_owned(),
            port: 7878,
        }
    }

    fn get(run_dir: &Path, target: &str) -> (String, String) {
        exchange(
            run_dir,
            &format!(
                "GET {target} HTTP/1.1\r\nHost: 127.0.0.1:7878\r\nX-Swarm-Token: {TOKEN}\r\n\r\n"
            ),
        )
    }

    /// A POST from a page at `origin`, addressed to that origin's own host
    /// when it is this server and to `localhost:7878` otherwise.
    fn post(run_dir: &Path, target: &str, origin: &str, body: &str) -> (String, String) {
        post_with(run_dir, target, origin, body, TOKEN, "application/json")
    }

    fn post_with(
        run_dir: &Path,
        target: &str,
        origin: &str,
        body: &str,
        token: &str,
        content_type: &str,
    ) -> (String, String) {
        let host = origin
            .strip_prefix("http://")
            .filter(|authority| is_served_authority(authority, 7878))
            .unwrap_or("localhost:7878");
        exchange(
            run_dir,
            &format!(
                "POST {target} HTTP/1.1\r\nHost: {host}\r\nOrigin: {origin}\r\nX-Swarm-Token: {token}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            ),
        )
    }

    const LOCAL: &str = "http://localhost:7878";

    /// A one-commit repository and a run directory whose manifest points at it.
    fn http_fixture(tag: &str) -> (PathBuf, PathBuf, String) {
        let root = std::env::temp_dir().join(format!("swarm-viz-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let repo = root.join("repo");
        let run = root.join("run");
        fs::create_dir_all(&repo).unwrap();
        fs::create_dir_all(run.join("agent-1")).unwrap();
        git(&repo, &["init", "--quiet", "-b", "main"]).unwrap();
        fs::write(repo.join("a.txt"), "base\n").unwrap();
        git(&repo, &["add", "--all"]).unwrap();
        git(&repo, &["commit", "--quiet", "-m", "base"]).unwrap();
        let base = git(&repo, &["rev-parse", "HEAD"]).unwrap();
        crate::lifecycle::save_run_manifest(
            &run,
            &crate::lifecycle::RunManifest {
                repo,
                branch: "integration/demo".into(),
                base: base.clone(),
                test: "test -f b.txt".into(),
                runner: Vec::new(),
                tasks: Vec::new(),
            },
        )
        .unwrap();
        (root, run, base)
    }

    const APP_HTML: &str = include_str!("../../../plugins/antigravity/app/dist/blocks-app.html");

    #[test]
    fn p2_viz_run_data_cannot_expand_shared_template_markers() {
        let (root, run, _) = http_fixture("template-markers");
        let detail = "__BLOCKS_JS____BLOCKS_HTML____BLOCKS_HTTP____LIVE_FLAG__</script>";
        fs::write(
            run.join("events.jsonl"),
            format!(r#"{{"t_ms":1,"event":"guard_verdict","detail":"{detail}"}}"#),
        )
        .unwrap();
        let page = render_viz_html(&run, None).unwrap();
        let (_, data) = page.split_once(r#"id="swarm-data">"#).unwrap();
        let (data, _) = data.split_once("</script>").unwrap();
        assert!(data.contains(&embed_json(detail)));
        let state = parse_json(data).unwrap();
        let events = state.get("events").and_then(JsonVal::as_arr).unwrap();
        assert_eq!(
            events[0].get("detail").and_then(JsonVal::as_str),
            Some(detail)
        );
        assert_eq!(page.matches("</script>").count(), 2);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn p2_viz_shared_assets_ship_once_in_both_surfaces() {
        let (root, run, _) = http_fixture("shared-assets");
        let page = render_viz_html(&run, None).unwrap();
        for html in [page.as_str(), APP_HTML] {
            for asset in [
                include_str!("blocks.html"),
                include_str!("blocks.css"),
                include_str!("blocks.js"),
                include_str!("dashboard.js"),
                include_str!("dashboard.css"),
            ] {
                assert_eq!(
                    html.matches(asset).count(),
                    1,
                    "missing or duplicated asset"
                );
            }
            for entry in [
                "function buildModel(",
                "function renderSemanticEvents(",
                "function mountBlocks(",
            ] {
                assert_eq!(html.matches(entry).count(), 1, "{entry}");
            }
        }
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn p2_viz_transports_keep_credentials_and_host_calls_separate() {
        let (root, run, _) = http_fixture("transport");
        let exported = render_viz_html(&run, None).unwrap();
        let live = render_html(&run, Some(1000), true).unwrap().body;
        for page in [&exported, &live] {
            page_nonce(page);
            assert!(page.contains("writable: __LIVE_SERVE__"));
            assert!(!page.contains("callServerTool"));
            assert!(!page.contains("toggle-aux-pane"));
        }
        assert!(exported.contains("const POLL_MS = 0;"));
        assert!(exported.contains("__LIVE_SERVE__ = false"));
        assert!(!exported.contains("const SWARM_TOKEN"));
        assert!(live.contains("__LIVE_SERVE__ = true"));
        assert!(live.contains("const SWARM_TOKEN"));
        assert!(APP_HTML.contains("app.callServerTool"));
        assert!(!APP_HTML.contains("X-Swarm-Token"));
        assert!(!APP_HTML.contains("/data.json"));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn http_serves_state_diff_and_live_flag() {
        let (root, run, base) = http_fixture("http-get");

        let (status, body) = get(&run, "/data.json?x=1");
        assert!(status.contains("200"), "{status}");
        assert!(body.contains("\"run_name\":\"run\""));

        let (status, body) = get(&run, "/");
        assert!(status.contains("200"), "{status}");
        assert!(body.contains("__LIVE_SERVE__ = true"));
        assert!(render_viz_html(&run, None)
            .unwrap()
            .contains("__LIVE_SERVE__ = false"));

        let (status, body) = get(&run, &format!("/api/diff?commit={base}"));
        assert!(status.contains("200"), "{status} {body}");
        assert!(body.starts_with(&format!("{{\"commit\":\"{base}\",\"diff\":\"")));
        assert!(body.contains("+base"));

        assert!(get(&run, "/api/diff?commit=HEAD").0.contains("400"));
        assert!(get(&run, "/api/diff").0.contains("400"));
        assert!(get(&run, "/api/merge").0.contains("405"));
        assert!(get(&run, "/nope").0.contains("404"));
        let rebound = exchange(&run, "GET /data.json HTTP/1.1\r\nHost: evil.test\r\n\r\n");
        assert!(rebound.0.contains("403"));
        let _ = fs::remove_dir_all(&root);
    }

    /// A run whose one task has already landed, so nothing is pending.
    fn finished_run(tag: &str) -> (PathBuf, PathBuf) {
        let (root, run, _) = http_fixture(tag);
        let mut manifest = crate::lifecycle::load_run_manifest(&run).unwrap();
        manifest.tasks = vec!["t1.md".into()];
        crate::lifecycle::save_run_manifest(&run, &manifest).unwrap();
        fs::write(
            run.join("results.tsv"),
            "agent\toutcome\nagent-1\taccepted\n",
        )
        .unwrap();
        (root, run)
    }

    #[test]
    fn p1_surface_resume_reserves_until_release_and_rejects_live_runs() {
        let (root, run, _) = http_fixture("resume-reservation");
        let mut manifest = load_run_manifest(&run).unwrap();
        manifest.tasks = vec!["pending.md".into()];
        crate::lifecycle::save_run_manifest(&run, &manifest).unwrap();
        assert_eq!(plan_resume(&run).unwrap().pending, 1);
        let reservation = reserve_resume(&run).unwrap();
        let (status, body) = post(&run, "/api/resume", LOCAL, "");
        assert!(
            status.contains("409") && body.contains("already running"),
            "{status} {body}"
        );
        drop(reservation);
        for activity in [
            ".activity-final",
            ".activity-queue",
            ".activity-merge",
            ".activity-resume",
        ] {
            let dir = run.join(activity);
            fs::create_dir(&dir).unwrap();
            let _lock = try_lock_slot(&dir).unwrap().unwrap();
            let (status, body) = post(&run, "/api/resume", LOCAL, "");
            assert!(
                status.contains("409") && body.contains("active"),
                "{activity}: {status} {body}"
            );
        }
        drop(reserve_resume(&run).unwrap());
        fs::create_dir(root.join("run-resume")).unwrap();
        let (status, body) = post(&run, "/api/resume", LOCAL, "");
        assert!(
            status.contains("409") && body.contains("already exists"),
            "{status} {body}"
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn p1_surface_rollback_accepts_publish_and_rejects_invalid_overrides() {
        let (root, run, base) = http_fixture("rollback-publish");
        let checkpoint = "refs/swarm/pre-publish/demo-1234";
        git(&root.join("repo"), &["update-ref", checkpoint, &base]).unwrap();
        crate::lifecycle::save_manifest_extra(&run, "rollback_ref", checkpoint).unwrap();
        for value in [
            "null",
            "42",
            r#""demo""#,
            r#""refs/swarm/pre-merge/""#,
            r#""refs/swarm/pre-publish/demo^""#,
            r#""refs/swarm/pre-merge/a/b""#,
            r#""refs/swarm/pre-publish/a..b""#,
            r#""refs/swarm/pre-merge/a.lock""#,
        ] {
            let request = format!(r#"{{"rollback_ref":{value}}}"#);
            let (status, body) = post(&run, "/api/rollback", LOCAL, &request);
            assert!(
                status.contains("400") && body.contains("rollback_ref"),
                "{value}: {status} {body}"
            );
        }
        let (status, body) = post(&run, "/api/rollback", LOCAL, "{}");
        assert!(
            status.contains("200") && body.contains(checkpoint),
            "{status} {body}"
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn api_resume_refuses_request_without_token() {
        let (root, run, _) = http_fixture("api-resume-token");
        let (status, body) = exchange(
            &run,
            &format!(
                "POST /api/resume HTTP/1.1\r\nHost: localhost:7878\r\nOrigin: {LOCAL}\r\nContent-Type: application/json\r\nContent-Length: 0\r\n\r\n"
            ),
        );
        assert!(status.contains("401"), "{status} {body}");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn api_resume_finished_run_answers_409_naming_run_dir() {
        let (root, run) = finished_run("api-resume-done");
        let (status, body) = post(&run, "/api/resume", LOCAL, "");
        assert!(status.contains("409"), "{status} {body}");
        assert!(body.contains(&run.display().to_string()), "{body}");
        assert!(body.contains("nothing to resume"), "{body}");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn api_resume_plan_names_resume_dir_branch_and_pending_count() {
        let (root, run, _) = http_fixture("api-resume-plan");
        let mut manifest = crate::lifecycle::load_run_manifest(&run).unwrap();
        manifest.tasks = vec!["t1.md".into(), "t2.md".into(), "t3.md".into()];
        crate::lifecycle::save_run_manifest(&run, &manifest).unwrap();
        fs::write(
            run.join("results.tsv"),
            "agent\toutcome\nagent-1\taccepted\n",
        )
        .unwrap();

        let plan = plan_resume(&run).unwrap();
        assert_eq!(plan.run_dir, run.display().to_string());
        assert_eq!(plan.resume_dir, format!("{}-resume", run.display()));
        assert_eq!(plan.branch, "integration/demo-resume");
        assert_eq!(plan.pending, 2);

        // A trailing slash is dropped, so the resume directory is not nested.
        let slashed = plan_resume(Path::new(&format!("{}/", run.display()))).unwrap();
        assert_eq!(slashed.run_dir, plan.run_dir);
        assert_eq!(slashed.resume_dir, plan.resume_dir);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn api_resume_answers_405_to_get() {
        let (root, run, _) = http_fixture("api-resume-get");
        assert!(get(&run, "/api/resume").0.contains("405"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn resume_button_is_on_the_served_page() {
        let (root, run, _) = http_fixture("resume-button-page");
        let (status, body) = get(&run, "/");
        assert!(status.contains("200"), "{status}");
        assert!(body.contains("id=\"resume-btn\""), "{body}");
        assert!(body.contains("data-action=\"resume\""), "{body}");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn resume_button_data_is_true_when_tasks_are_pending() {
        let (root, run, _) = http_fixture("resume-button-pending");
        let mut manifest = crate::lifecycle::load_run_manifest(&run).unwrap();
        manifest.tasks = vec!["t1.md".into(), "t2.md".into(), "t3.md".into()];
        crate::lifecycle::save_run_manifest(&run, &manifest).unwrap();
        fs::write(
            run.join("results.tsv"),
            "agent\toutcome\nagent-1\taccepted\n",
        )
        .unwrap();
        let (status, body) = get(&run, "/data.json");
        assert!(status.contains("200"), "{status} {body}");
        assert!(body.contains("\"can_resume\":true"), "{body}");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn resume_button_data_is_false_for_finished_run() {
        let (root, run) = finished_run("resume-button-done");
        let (status, body) = get(&run, "/data.json");
        assert!(status.contains("200"), "{status} {body}");
        assert!(body.contains("\"can_resume\":false"), "{body}");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn http_rescue_and_origin_enforcement() {
        let (root, run, _) = http_fixture("http-post");
        let agent = run.join("agent-1");
        let rescue = r#"{"agent":"agent-1","hint":"use \"std\" only"}"#;

        for origin in [
            "http://evil.test",
            "http://localhost.evil.test",
            "http://127.0.0.1@evil.test",
            "null",
            // Another page on this machine is another origin.
            "http://localhost:3000",
            "http://127.0.0.1:7879",
            "http://localhost",
            "https://localhost:7878",
        ] {
            for target in ["/api/rescue", "/api/kill", "/api/merge", "/api/rollback"] {
                let (status, _) = post(&run, target, origin, rescue);
                assert!(status.contains("403"), "{origin} {target}: {status}");
            }
        }
        assert_eq!(control::consume_rescue_request(&agent), None);
        assert!(!control::is_worker_killed(&agent));

        for origin in [LOCAL, "http://127.0.0.1:7878", "http://[::1]:7878"] {
            let (status, body) = post(&run, "/api/rescue", origin, rescue);
            assert!(status.contains("200"), "{origin}: {status} {body}");
            assert_eq!(
                control::consume_rescue_request(&agent).as_deref(),
                Some("use \"std\" only")
            );
        }

        let (status, _) = post(&run, "/api/kill", LOCAL, r#"{"agent":"agent-1"}"#);
        assert!(status.contains("200"), "{status}");
        assert!(control::is_worker_killed(&agent));

        for bad in ["", "not json", r#"{"agent":"../x"}"#] {
            assert!(post(&run, "/api/rescue", LOCAL, bad).0.contains("400"));
        }
        let missing = post(&run, "/api/kill", LOCAL, r#"{"agent":"agent-7"}"#);
        assert!(missing.0.contains("404"));
        let huge = "x".repeat(MAX_BODY_BYTES + 1);
        assert!(post(&run, "/api/rescue", LOCAL, &huge).0.contains("413"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn http_requires_the_launch_token_on_every_route() {
        let (root, run, _) = http_fixture("http-token");
        let agent = run.join("agent-1");
        let host = "Host: 127.0.0.1:7878\r\n";
        let kill = r#"{"agent":"agent-1"}"#;

        // What curl or any other local process sends: no Origin, no token.
        for target in ["/", "/index.html", "/data.json", "/api/diff?commit=abcd"] {
            let (status, body) = exchange(&run, &format!("GET {target} HTTP/1.1\r\n{host}\r\n"));
            assert!(status.contains("401"), "{target}: {status}");
            assert!(!body.contains("run_name"), "{target}");
        }
        for target in [
            "/api/kill",
            "/api/rescue",
            "/api/merge",
            "/api/rollback",
            "/api/worker",
        ] {
            let request = format!(
                "POST {target} HTTP/1.1\r\n{host}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{kill}",
                kill.len()
            );
            assert!(exchange(&run, &request).0.contains("401"), "{target}");
        }
        // A wrong token, and a token of the wrong length.
        for token in ["0123456789abcdef0123456789abcdee", "0123", ""] {
            let (status, _) = post_with(&run, "/api/kill", LOCAL, kill, token, "application/json");
            assert!(status.contains("401"), "{token:?}: {status}");
        }
        // The URL form opens the page and nothing else.
        let (status, body) = exchange(&run, &format!("GET /?token={TOKEN} HTTP/1.1\r\n{host}\r\n"));
        assert!(status.contains("200"), "{status}");
        assert!(body.contains("X-Swarm-Token"));
        for target in ["/data.json", "/api/diff"] {
            let request = format!("GET {target}?token={TOKEN} HTTP/1.1\r\n{host}\r\n");
            assert!(exchange(&run, &request).0.contains("401"), "{target}");
        }
        let request = format!(
            "POST /api/kill?token={TOKEN} HTTP/1.1\r\n{host}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{kill}",
            kill.len()
        );
        assert!(exchange(&run, &request).0.contains("401"));
        // A form post cannot be JSON, and a missing Host is refused.
        for kind in ["text/plain", "application/x-www-form-urlencoded", ""] {
            let (status, _) = post_with(&run, "/api/kill", LOCAL, kill, TOKEN, kind);
            assert!(status.contains("415"), "{kind:?}: {status}");
        }
        let (status, _) = exchange(
            &run,
            &format!("GET /data.json HTTP/1.1\r\nX-Swarm-Token: {TOKEN}\r\n\r\n"),
        );
        assert!(status.contains("403"), "{status}");
        let (status, _) = exchange(
            &run,
            &format!(
                "GET /data.json HTTP/1.1\r\nHost: 127.0.0.1:9999\r\nX-Swarm-Token: {TOKEN}\r\n\r\n"
            ),
        );
        assert!(status.contains("403"), "{status}");
        assert!(!control::is_worker_killed(&agent));

        let first = new_token().unwrap();
        assert_eq!(first.len(), 32);
        assert!(first.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_ne!(first, new_token().unwrap());
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(!constant_time_eq(b"abc", b"abd") && !constant_time_eq(b"abc", b"abcd"));
        let _ = fs::remove_dir_all(&root);
    }

    fn page_nonce(html: &str) -> &str {
        let (_, rest) = html
            .split_once(r#"<meta http-equiv="Content-Security-Policy" content=""#)
            .unwrap();
        let policy = rest.split_once('"').unwrap().0;
        let script = policy
            .split("; ")
            .find_map(|d| d.strip_prefix("script-src "))
            .unwrap();
        let nonce = script
            .strip_prefix("'nonce-")
            .unwrap()
            .strip_suffix('\'')
            .unwrap();
        assert_eq!(nonce.len(), 32);
        assert!(nonce.bytes().all(|b| b.is_ascii_hexdigit()));
        assert!(html.contains(r#"<meta name="referrer" content="no-referrer""#));
        for tag in html.split("<script").skip(1) {
            let attrs = tag.split_once('>').unwrap().0;
            if !attrs.contains(r#"type="application/json""#) {
                assert_eq!(attrs, format!(r#" nonce="{nonce}""#));
            }
        }
        nonce
    }

    #[test]
    fn p0_viz_live_rotates_nonce_and_scrubs_query_before_state() {
        let (root, run, _) = http_fixture("nonce-live");
        let request = format!("GET /?token={TOKEN} HTTP/1.1\r\nHost: 127.0.0.1:7878\r\n\r\n");
        let (headers, html) = exchange_with_headers(&run, &request);
        let nonce = page_nonce(&html);
        assert_ne!(nonce, TOKEN);
        assert!(!html.contains(TOKEN));
        let policy = headers
            .lines()
            .find_map(|h| h.strip_prefix("Content-Security-Policy: "))
            .unwrap();
        assert!(policy.contains(&format!("script-src 'nonce-{nonce}';")));
        assert!(policy.contains("connect-src 'self'"));
        assert!(headers.contains("Referrer-Policy: no-referrer"));
        let head = html.split_once("</head>").unwrap().0;
        assert!(head.contains(r#"url.searchParams.delete("token")"#));
        assert!(head.contains("history.replaceState"));
        assert!(
            html.contains(r#""X-Swarm-Token": (__LIVE_SERVE__ || POLL_MS > 0) ? SWARM_TOKEN : """#)
        );
        let (_, next) = exchange_with_headers(&run, &request);
        assert_ne!(nonce, page_nonce(&next));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn p0_viz_export_keeps_hostile_fields_in_json_and_escapes_dynamic_html() {
        let (root, run, _) = http_fixture("nonce-export");
        let attack = r#"</script><img src=x onerror='alert(1)'>__NONCE__"#;
        fs::write(
            run.join("summary.json"),
            format!(r#"{{"landed":"{attack}"}}"#),
        )
        .unwrap();
        fs::write(
            run.join("accept.json"),
            format!(r#"{{"passed":"{attack}"}}"#),
        )
        .unwrap();
        fs::write(
            run.join("events.jsonl"),
            format!(r#"{{"t_ms":1,"event":"train_event","riders":{{"length":"{attack}"}}}}"#),
        )
        .unwrap();
        let html = render_viz_html(&run, None).unwrap();
        let nonce = page_nonce(&html);
        assert_ne!(nonce, page_nonce(&render_viz_html(&run, None).unwrap()));
        assert!(html.contains("connect-src 'none'"));
        assert!(!html.contains("location.href"));
        assert!(!html.contains("<img src=x"));
        assert_eq!(html.matches(r"\u003c/script\u003e\u003cimg").count(), 3);
        assert!(html.contains("${esc(DATA.accept.passed)}/${esc(DATA.accept.of)}"));
        // JSON escaping alone cannot protect innerHTML after parsing or polling.
        for view in [html.as_str(), APP_HTML] {
            for field in ["landed", "submitted", "gates", "repaired", "rejected"] {
                assert!(view.contains(&format!("${{esc(s.{field})}}")));
                assert!(!view.contains(&format!("${{s.{field}}}")));
            }
            assert!(view.contains("Array.isArray(lastTrain.riders) ? lastTrain.riders.length : 0"));
            assert!(view.contains("esc(lastTrain.phase)"));
        }
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn run_files_cannot_inject_script_into_the_page() {
        let dir = std::env::temp_dir().join(format!("swarm-viz-inject-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let payload = "</script><script>alert(document.domain)</script><!--";
        // Lines that look like objects but carry script instead of JSON.
        fs::write(
            dir.join("events.jsonl"),
            format!(
                "{{\"t_ms\":1,\"event\":\"ok\"}}\n\
                 {{}};alert(1);//}}\n\
                 {{\"t_ms\":2,\"event\":\"x\"}}; fetch('/api/merge',{{method:'POST'}}); ({{}}\n\
                 {{\"t_ms\":3,\"detail\":\"{payload} \u{2028}&amp;\"}}\n"
            ),
        )
        .unwrap();
        fs::write(dir.join("summary.json"), "{}; alert(2); ({}").unwrap();
        fs::write(dir.join("accept.json"), "{\"passed\":1,\"of\":1}").unwrap();
        fs::write(dir.join("cost.json"), format!("{{\"note\":\"{payload}\"}}")).unwrap();

        let json = load_run_state_json(&dir).unwrap();
        let state = parse_json(&json).expect("run state is always valid JSON");
        assert_eq!(state.get("summary"), Some(&JsonVal::Null));
        assert_eq!(
            state
                .get("events")
                .and_then(JsonVal::as_arr)
                .map(<[_]>::len),
            Some(2)
        );
        assert!(!json.contains("alert(1)") && !json.contains("alert(2)"));
        assert!(!json.contains("fetch('/api/merge'"));

        let html = render_viz_html(&dir, None).unwrap();
        assert!(
            !html.contains("alert(1)") && !html.contains("alert(2)"),
            "script text reached the page"
        );
        assert!(!html.contains(payload));
        assert_eq!(html.matches("</script>").count(), 2);
        assert_eq!(html.matches("<script").count(), 2);
        // The state is a JSON data block, and survives the escaping intact.
        let start = html.find("id=\"swarm-data\">").unwrap() + "id=\"swarm-data\">".len();
        let block = &html[start..start + html[start..].find("</script>").unwrap()];
        assert!(!block.contains('<') && !block.contains('>') && !block.contains('&'));
        assert!(!block.contains('\u{2028}'));
        assert_eq!(parse_json(block).unwrap(), state);
        assert!(html.contains("JSON.parse(document.getElementById(\"swarm-data\").textContent)"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn http_merge_then_rollback() {
        let (root, run, base) = http_fixture("http-merge");
        let repo = root.join("repo");
        git(&repo, &["checkout", "--quiet", "-b", "integration/demo"]).unwrap();
        fs::write(repo.join("b.txt"), "feature\n").unwrap();
        git(&repo, &["add", "--all"]).unwrap();
        git(&repo, &["commit", "--quiet", "-m", "feature"]).unwrap();
        git(&repo, &["checkout", "--quiet", "main"]).unwrap();

        assert!(post(&run, "/api/rollback", LOCAL, "").0.contains("400"));
        let (status, body) = post(&run, "/api/merge", LOCAL, "");
        assert!(status.contains("200"), "{status} {body}");
        assert!(body.contains("\"merged\":true"));
        assert!(body.contains("\"rollback_ref\":\"refs/swarm/pre-merge/"));
        assert!(body.contains("\"merged_tip\":\""));
        assert!(repo.join("b.txt").exists());

        let foreign = r#"{"rollback_ref":"refs/heads/main"}"#;
        assert!(post(&run, "/api/rollback", LOCAL, foreign)
            .0
            .contains("400"));
        let (status, body) = post(&run, "/api/rollback", LOCAL, "{}");
        assert!(status.contains("200"), "{status} {body}");
        assert_eq!(git(&repo, &["rev-parse", "HEAD"]).unwrap(), base);
        let _ = fs::remove_dir_all(&root);
    }

    /// The dashboard reruns the run's test command before merging. That is
    /// the gate again, not an outcome check: a run with no `accept:` and no
    /// final check stays unverified afterwards.
    #[test]
    fn http_merge_test_rerun_is_not_recorded_as_a_final_check() {
        let (root, run, _) = http_fixture("http-merge-verdict");
        let repo = root.join("repo");
        git(&repo, &["checkout", "--quiet", "-b", "integration/demo"]).unwrap();
        fs::write(repo.join("b.txt"), "feature\n").unwrap();
        git(&repo, &["add", "--all"]).unwrap();
        git(&repo, &["commit", "--quiet", "-m", "feature"]).unwrap();
        let tip = git(&repo, &["rev-parse", "HEAD"]).unwrap();
        git(&repo, &["checkout", "--quiet", "main"]).unwrap();
        let mut manifest = crate::lifecycle::load_run_manifest(&run).unwrap();
        manifest.tasks = vec!["t1.md".into()];
        crate::lifecycle::save_run_manifest(&run, &manifest).unwrap();
        fs::write(
            run.join("results.tsv"),
            format!(
                "# task_final\tagent-1\taccepted\t{tip}\n# published\tintegration/demo\t{tip}\tverified_tip={tip}\n"
            ),
        )
        .unwrap();
        fs::write(run.join("summary.json"), format!(r#"{{"tip":"{tip}"}}"#)).unwrap();
        assert_eq!(crate::pr::goal_verdict(&run), "unverified");

        let (status, body) = post(&run, "/api/merge", LOCAL, "");
        assert!(status.contains("200"), "{status} {body}");
        assert!(repo.join("b.txt").exists());
        assert!(run.join("merge-test.log").is_file());
        assert!(
            !run.join("final-check.log").exists(),
            "the test rerun was logged as a final check"
        );
        assert_eq!(crate::pr::goal_verdict(&run), "unverified");
        // The log a real final check leaves is what would have verified it.
        fs::write(run.join("final-check.log"), "").unwrap();
        assert_eq!(crate::pr::goal_verdict(&run), "verified");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn http_merge_with_failing_tests_keeps_the_branch_and_names_the_log() {
        let (root, run, base) = http_fixture("http-merge-red");
        let repo = root.join("repo");
        git(&repo, &["checkout", "--quiet", "-b", "integration/demo"]).unwrap();
        fs::write(repo.join("c.txt"), "feature without b.txt\n").unwrap();
        git(&repo, &["add", "--all"]).unwrap();
        git(&repo, &["commit", "--quiet", "-m", "feature"]).unwrap();
        git(&repo, &["checkout", "--quiet", "main"]).unwrap();

        let (status, body) = post(&run, "/api/merge", LOCAL, "");
        assert!(!status.contains("200"), "{status} {body}");
        assert!(body.contains("merge-test.log"), "{body}");
        assert!(!run.join("final-check.log").exists());
        assert_eq!(
            crate::lifecycle::load_manifest_extra(&run, "auto_merge_result").as_deref(),
            Some("merge_test_failed")
        );
        assert_eq!(git(&repo, &["rev-parse", "HEAD"]).unwrap(), base);
        git(&repo, &["rev-parse", "--verify", "integration/demo"]).unwrap();
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn agent_log_is_read_from_its_end_and_other_agent_files_are_bounded() {
        let dir = std::env::temp_dir().join(format!("swarm-viz-log-tail-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let ws = dir.join("agent-1");
        fs::create_dir_all(&ws).unwrap();

        let log = ws.join("agent.log");
        let mut body = "early line that is far from the end\n".repeat(4096);
        assert!(body.len() as u64 > 2 * LOG_TAIL_BYTES);
        body.push_str("second to last\nlast line\n");
        fs::write(&log, &body).unwrap();
        let tail = read_log_tail(&log);
        assert!(tail.len() as u64 <= LOG_TAIL_BYTES, "{}", tail.len());
        assert!(tail.starts_with("early line that is far from the end\n"));
        assert!(tail.ends_with("second to last\nlast line\n"));

        // Lines longer than the first window: the read widens until it
        // holds the last three.
        let long = |name: &str| format!("{name} {}\n", "y".repeat(LOG_TAIL_BYTES as usize));
        fs::write(
            &log,
            [long("one"), long("two"), long("three"), long("four")].concat(),
        )
        .unwrap();
        let tail = tail_log(&read_log_tail(&log));
        let starts: Vec<&str> = tail.iter().map(|l| &l[..l.find(' ').unwrap()]).collect();
        assert_eq!(starts, ["two", "three", "four"]);

        // Without its start, a JSON record might be mistaken for plain text.
        let huge = "z".repeat(LOG_TAIL_MAX_BYTES as usize + 10);
        fs::write(&log, format!("first\n{{\"private\":\"{huge} the end\"}}\n")).unwrap();
        assert!(tail_log(&read_log_tail(&log)).is_empty());

        fs::write(&log, &body).unwrap();
        fs::write(
            ws.join("worker-label"),
            "x".repeat(MAX_AGENT_FILE_BYTES as usize + 1),
        )
        .unwrap();
        fs::write(ws.join("prompt.md"), "# Your task\nShip the thing\n").unwrap();
        let agents = inspect_agent_dirs(&dir, true);
        let agent = &agents["agent-1"];
        assert_eq!(agent.log_tail.last().map(String::as_str), Some("last line"));
        assert_eq!(agent.worker, "", "an oversized file was read whole");
        assert_eq!(agent.summary, "Ship the thing");

        // A short log is shown whole; a link is never followed.
        fs::write(&log, "only line\n").unwrap();
        assert_eq!(read_log_tail(&log), "only line\n");
        fs::remove_file(&log).unwrap();
        std::os::unix::fs::symlink(ws.join("prompt.md"), &log).unwrap();
        assert_eq!(read_log_tail(&log), "");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn viz_log_tail_clips_long_lines() {
        let tail = tail_log(&"é".repeat(500));
        assert_eq!(tail.len(), 1);
        assert_eq!(tail[0].chars().count(), LOG_TAIL_MAX_CHARS);
        assert!(tail[0].ends_with('…'));
    }

    #[test]
    fn viz_serializes_mutation_proof_semantic_metrics_and_escapes_script_in_mutant_line() {
        use crate::mutation::{
            save_proof_certificate, MutantKind, MutantOutcome, MutantSpec, MutantStatus,
            MutationReport,
        };

        let (root, run, base) = http_fixture("proof-xss");

        // Absent certificate and metrics serialize cleanly with null / zero defaults.
        let (status, empty_body) = get(&run, "/data.json");
        assert!(status.contains("200"), "{status} {empty_body}");
        let empty_state = parse_json(&empty_body).unwrap();
        assert_eq!(empty_state.get("mutation_proof"), Some(&JsonVal::Null));
        let empty_sem = empty_state.get("semantic_metrics").unwrap();
        for key in [
            "ssi_hazards",
            "monotone_landings",
            "structural_merges",
            "mutants_killed",
            "mutants_survived",
        ] {
            assert_eq!(
                empty_sem.get(key).and_then(JsonVal::as_u64),
                Some(0),
                "{key}"
            );
        }

        // Write v0.3 summary metrics, v0.3 events, and a proof certificate carrying XSS payloads.
        let xss = "</script><script>alert('xss')</script>";
        fs::write(
            run.join("summary.json"),
            format!(
                "{{\"branch\":\"integration/demo\",\"tip\":\"{base}\",\"landed\":1,\"submitted\":1,\"gates\":2,\"wall_s\":3.5,\"ssi_hazards\":2,\"monotone_landings\":3,\"structural_merges\":1,\"mutants_killed\":4,\"mutants_survived\":1}}\n"
            ),
        )
        .unwrap();
        let log = EventLog::open(&run);
        log.ssi_hazard(
            "agent-1",
            "escalate",
            "write_skew",
            &["compute_discount".to_owned()],
            &["agent-2".to_owned()],
            &format!("hazard {xss}"),
        );
        log.structural_merge("agent-1", 2, 1, 1, 0, 0, 0);
        log.mutation_verdict("run", "report", false, 4, 1, 0, 0, 80);

        let killed = |id: &str, line: usize| MutantOutcome {
            spec: MutantSpec {
                id: id.to_owned(),
                file: "src/calc.rs".to_owned(),
                line,
                col: 1,
                kind: MutantKind::EqualityFlip,
                before: "==".to_owned(),
                after: "!=".to_owned(),
                original_line: "assert!(a == b);".to_owned(),
                mutated_line: "assert!(a != b);".to_owned(),
                priority: MutantKind::EqualityFlip.priority(),
            },
            status: MutantStatus::Killed,
            elapsed_ms: 5,
            killing_tests: vec!["calc::ok".to_owned()],
            detail: String::new(),
        };
        let surviving = MutantOutcome {
            spec: MutantSpec {
                id: "m5".to_owned(),
                file: "src/render.rs".to_owned(),
                line: 77,
                col: 4,
                kind: MutantKind::BoundaryFlip,
                before: "<".to_owned(),
                after: "<=".to_owned(),
                original_line: format!("if x < 10 {{ emit(\"{xss}\"); }}"),
                mutated_line: format!("if x <= 10 {{ emit(\"{xss}\"); }}"),
                priority: MutantKind::BoundaryFlip.priority(),
            },
            status: MutantStatus::Survived,
            elapsed_ms: 9,
            killing_tests: Vec::new(),
            detail: "survived".to_owned(),
        };
        let report = MutationReport::from_outcomes(
            base.clone(),
            base.clone(),
            5,
            vec![
                killed("m1", 10),
                killed("m2", 20),
                killed("m3", 30),
                killed("m4", 40),
                surviving,
            ],
        );
        save_proof_certificate(&run, &report).unwrap();

        let (status, body) = get(&run, "/data.json");
        assert!(status.contains("200"), "{status} {body}");
        let state = parse_json(&body).expect("/data.json must be valid JSON");
        let proof = state.get("mutation_proof").unwrap();
        assert_eq!(
            proof.get("kill_rate_pct").and_then(JsonVal::as_u64),
            Some(80)
        );
        assert_eq!(proof.get("killed").and_then(JsonVal::as_u64), Some(4));
        assert_eq!(proof.get("survived").and_then(JsonVal::as_u64), Some(1));
        let surviving_arr = proof.get("surviving").and_then(JsonVal::as_arr).unwrap();
        assert_eq!(surviving_arr.len(), 1);
        assert_eq!(
            surviving_arr[0].get("file").and_then(JsonVal::as_str),
            Some("src/render.rs")
        );
        assert_eq!(
            surviving_arr[0].get("line").and_then(JsonVal::as_u64),
            Some(77)
        );
        assert_eq!(
            surviving_arr[0].get("before").and_then(JsonVal::as_str),
            Some("<")
        );
        assert_eq!(
            surviving_arr[0].get("after").and_then(JsonVal::as_str),
            Some("<=")
        );
        assert!(surviving_arr[0]
            .get("original_line")
            .and_then(JsonVal::as_str)
            .unwrap()
            .contains(xss));

        let sem = state.get("semantic_metrics").unwrap();
        assert_eq!(sem.get("ssi_hazards").and_then(JsonVal::as_u64), Some(2));
        assert_eq!(
            sem.get("monotone_landings").and_then(JsonVal::as_u64),
            Some(3)
        );
        assert_eq!(
            sem.get("structural_merges").and_then(JsonVal::as_u64),
            Some(1)
        );
        assert_eq!(sem.get("mutants_killed").and_then(JsonVal::as_u64), Some(4));
        assert_eq!(
            sem.get("mutants_survived").and_then(JsonVal::as_u64),
            Some(1)
        );

        let dash = state.get("dashboard").unwrap();
        assert_eq!(dash.get("mutation_proof"), Some(proof));
        assert_eq!(dash.get("semantic_metrics"), Some(sem));

        let html = render_viz_html(&run, None).unwrap();
        assert!(!html.contains(xss), "raw script payload leaked into HTML");
        assert!(
            !html.contains("<script>alert("),
            "unescaped script tag in HTML"
        );
        assert_eq!(html.matches("</script>").count(), 2);
        assert_eq!(html.matches("<script").count(), 2);
        assert!(html.contains("id=\"proof-strip\""));
        assert!(html.contains("id=\"surviving-mutants\""));
        assert!(html.contains("id=\"semantic-events-panel\""));
        assert!(html.contains("ssi_hazard"));
        assert!(html.contains("mutation_verdict"));
        assert!(html.contains("structural_merge"));

        let start = html.find("id=\"swarm-data\">").unwrap() + "id=\"swarm-data\">".len();
        let block = &html[start..start + html[start..].find("</script>").unwrap()];
        assert!(!block.contains('<') && !block.contains('>') && !block.contains('&'));
        assert_eq!(parse_json(block).unwrap(), state);

        let _ = fs::remove_dir_all(&root);
    }
}
