//! Dedicated coordinator shared test service over Unix domain sockets (`SWARM_TEST_SOCK`).
//!
//! Workers call `sh .swarm/test [filter]` (`swarm heavy --test -- [filter]`),
//! sending their workspace tree path rather than spawning local test suites.
//! The coordinator:
//! 1. Snapshots the worker's committed + dirty working tree into an isolated
//!    gate checkout,
//! 2. Deduplicates concurrent identical `(tree_sha, cmd, filter)` requests in-flight
//!    (singleflight coalescing),
//! 3. Records advisory traces and consults only exact-snapshot entries in
//!    [`crate::gate_cache::GateCache`], and
//! 4. Executes tests under the build broker's CPU budget and returns structured output.

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use swarm_coord::{AcquireRequest, BuildPriority};

use crate::broker::{AcquireResult, BrokerClient, ENV_BROKER_SOCK, ENV_HEAVY_TOKEN_HELD};
use crate::gate_cache::{GateCache, GateCacheEntry, GateCacheKeyV2};
use crate::json::json_escape;
use crate::json::{parse_json, JsonVal};
use crate::process::{
    checked, gate_command_with_writable, git, git_command, wait_limited, RunContext,
};
use crate::sha256::sha256_hex;
use crate::test_manifest::{parse_auto, TestOutcome};
use crate::test_trace::{FileAccessTracer, TraceLedger};
use crate::worker_git;

pub const ENV_TEST_SOCK: &str = "SWARM_TEST_SOCK";

static SERVICE_NONCE: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone)]
pub struct TestServiceConfig {
    pub repo: PathBuf,
    pub run_dir: PathBuf,
    pub cache_root: PathBuf,
    pub objects_repo: PathBuf,
    pub base_commit: String,
    pub test_cmd: String,
    pub timeout: Option<Duration>,
    pub toolchain_fp: String,
    pub broker_sock: Option<PathBuf>,
    pub run_id: String,
}

#[derive(Debug, Clone)]
struct TestResponse {
    ok: bool,
    exit_code: i32,
    coalesced: bool,
    cached: bool,
    skipped_by_trace: usize,
    ran_tests: usize,
    output: String,
}

struct InFlightSlot {
    done: Mutex<Option<TestResponse>>,
    cvar: Condvar,
}

impl InFlightSlot {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            done: Mutex::new(None),
            cvar: Condvar::new(),
        })
    }

    fn complete(&self, resp: TestResponse) {
        let mut guard = self.done.lock().unwrap_or_else(|p| p.into_inner());
        *guard = Some(resp);
        self.cvar.notify_all();
    }

    fn wait(&self) -> TestResponse {
        let mut guard = self.done.lock().unwrap_or_else(|p| p.into_inner());
        loop {
            if let Some(ref resp) = *guard {
                let mut cloned = resp.clone();
                cloned.coalesced = true;
                return cloned;
            }
            guard = self.cvar.wait(guard).unwrap_or_else(|p| p.into_inner());
        }
    }
}

struct SharedTestService {
    cfg: TestServiceConfig,
    ctx: Arc<RunContext>,
    cache: Arc<GateCache>,
    ledger: Mutex<TraceLedger>,
    in_flight: Mutex<BTreeMap<String, Arc<InFlightSlot>>>,
    total_requests: AtomicU64,
    coalesced_hits: AtomicU64,
    cache_hits: AtomicU64,
    trace_skipped_total: AtomicU64,
}

pub struct TestServiceHandle {
    sock_dir: PathBuf,
    sock_path: PathBuf,
    shutdown: Arc<AtomicBool>,
    shared: Arc<SharedTestService>,
    thread: Option<JoinHandle<()>>,
}

impl TestServiceHandle {
    pub fn socket_path(&self) -> &Path {
        &self.sock_path
    }

    pub fn stats(&self) -> (u64, u64, u64, u64) {
        (
            self.shared.total_requests.load(Ordering::Relaxed),
            self.shared.coalesced_hits.load(Ordering::Relaxed),
            self.shared.cache_hits.load(Ordering::Relaxed),
            self.shared.trace_skipped_total.load(Ordering::Relaxed),
        )
    }

    pub fn stop(mut self) {
        use std::os::unix::fs::FileTypeExt;
        let socket_present =
            fs::symlink_metadata(&self.sock_path).is_ok_and(|meta| meta.file_type().is_socket());
        self.shutdown.store(true, Ordering::SeqCst);
        let _ = UnixStream::connect(&self.sock_path);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
        let (requests, coalesced, cache_hits, trace_skips) = self.stats();
        let record = format!(
            "{{\"socket_present\":{socket_present},\"requests\":{requests},\"coalesced\":{coalesced},\"cache_hits\":{cache_hits},\"trace_skips\":{trace_skips}}}\n"
        );
        let path = self.shared.cfg.run_dir.join("test-service.json");
        if let Err(err) = swarm_workspace::write_atomic(&path, record.as_bytes()) {
            eprintln!("swarm: could not save {}: {err}", path.display());
        }
        let _ = fs::remove_dir_all(&self.sock_dir);
    }
}

impl Drop for TestServiceHandle {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        let _ = UnixStream::connect(&self.sock_path);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
        let _ = fs::remove_dir_all(&self.sock_dir);
    }
}

/// Start a shared UDS test service for a run's workers.
pub fn start_test_service(mut cfg: TestServiceConfig) -> io::Result<TestServiceHandle> {
    let ctx = RunContext::isolated(false);
    let config = crate::config::SwarmConfig::load_for_repo(&cfg.repo)?;
    ctx.configure_checks(&cfg.repo, &cfg.run_dir, config.as_ref(), None)?;
    let ecosystem = crate::calibrate::detect_ecosystem(&cfg.repo);
    let live = crate::calibrate::detect_toolchain_fingerprint(&ecosystem, &cfg.repo);
    let wrapper = ctx
        .gate_wrapper()
        .map(|w| crate::process::gate_wrapper_fingerprint(&w, &cfg.repo));
    cfg.toolchain_fp = crate::gate_cache::configured_fingerprint(
        &format!("{:?}:{live:?}:{wrapper:?}", cfg.toolchain_fp),
        config.as_ref(),
    );
    start_with_policy(cfg, &ctx)
}

pub(crate) fn start_with_policy(
    cfg: TestServiceConfig,
    parent: &RunContext,
) -> io::Result<TestServiceHandle> {
    let ctx = RunContext::isolated(false);
    ctx.set_gate_wrapper(parent.gate_wrapper().as_deref());
    ctx.set_gate_sandbox(parent.gate_sandbox());
    let nonce = SERVICE_NONCE.fetch_add(1, Ordering::Relaxed);
    let sock_dir = PathBuf::from(format!("/tmp/swarm-ts-{}-{nonce}", std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&sock_dir)?;
    let _ = fs::set_permissions(&sock_dir, fs::Permissions::from_mode(0o700));
    let sock_path = sock_dir.join("ts.sock");

    let listener = UnixListener::bind(&sock_path)?;
    let _ = fs::set_permissions(&sock_path, fs::Permissions::from_mode(0o600));
    listener.set_nonblocking(true)?;

    let cache = Arc::new(GateCache::open(cfg.cache_root.join("gate-verdicts"))?);
    cache.prune_on_startup();
    let ledger = Mutex::new(TraceLedger::open(&cfg.cache_root)?);
    let shutdown = Arc::new(AtomicBool::new(false));
    let shared = Arc::new(SharedTestService {
        cfg,
        ctx: Arc::new(ctx),
        cache,
        ledger,
        in_flight: Mutex::new(BTreeMap::new()),
        total_requests: AtomicU64::new(0),
        coalesced_hits: AtomicU64::new(0),
        cache_hits: AtomicU64::new(0),
        trace_skipped_total: AtomicU64::new(0),
    });

    let flag = Arc::clone(&shutdown);
    let svc = Arc::clone(&shared);
    let thread = thread::spawn(move || {
        let mut workers: Vec<JoinHandle<()>> = Vec::new();
        while !flag.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((stream, _)) => {
                    let s = Arc::clone(&svc);
                    workers.push(thread::spawn(move || handle_client(stream, s)));
                    workers.retain(|h| !h.is_finished());
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(20));
                }
                Err(_) => break,
            }
        }
        svc.ctx.request_stop();
        for w in workers {
            let _ = w.join();
        }
    });

    Ok(TestServiceHandle {
        sock_dir,
        sock_path,
        shutdown,
        shared,
        thread: Some(thread),
    })
}

fn handle_client(stream: UnixStream, shared: Arc<SharedTestService>) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let Ok(mut writer) = stream.try_clone() else {
        return;
    };
    let mut line = String::new();
    let mut reader = std::io::Read::take(BufReader::new(stream), 65536);
    if reader.read_line(&mut line).is_err() || !line.ends_with('\n') || line.trim().is_empty() {
        return;
    }
    let resp = match parse_json(line.trim()) {
        Ok(val) => {
            let tree = val
                .get("workspace_tree")
                .and_then(JsonVal::as_str)
                .unwrap_or("")
                .to_owned();
            let filter = val
                .get("filter")
                .and_then(JsonVal::as_str)
                .unwrap_or("")
                .trim()
                .to_owned();
            execute_test_request(&shared, Path::new(&tree), &filter)
        }
        Err(err) => TestResponse {
            ok: false,
            exit_code: 2,
            coalesced: false,
            cached: false,
            skipped_by_trace: 0,
            ran_tests: 0,
            output: format!("invalid test service request JSON: {err}\n"),
        },
    };
    let json = format!(
        "{{\"ok\":{},\"exit_code\":{},\"coalesced\":{},\"cached\":{},\"skipped_by_trace\":{},\"ran_tests\":{},\"output\":\"{}\"}}\n",
        resp.ok,
        resp.exit_code,
        resp.coalesced,
        resp.cached,
        resp.skipped_by_trace,
        resp.ran_tests,
        json_escape(&resp.output),
    );
    let _ = writer.write_all(json.as_bytes());
    let _ = writer.flush();
}

fn execute_test_request(
    shared: &Arc<SharedTestService>,
    workspace_tree: &Path,
    filter: &str,
) -> TestResponse {
    shared.total_requests.fetch_add(1, Ordering::Relaxed);
    let worker = match worker_git::service_worker_tree(&shared.cfg.run_dir, workspace_tree) {
        Ok(path) => path,
        Err(err) => {
            return TestResponse {
                ok: false,
                exit_code: 2,
                coalesced: false,
                cached: false,
                skipped_by_trace: 0,
                ran_tests: 0,
                output: err.to_string(),
            }
        }
    };
    let workspace_tree = worker.as_path();
    let nonce = SERVICE_NONCE.fetch_add(1, Ordering::Relaxed);
    let req_dir = shared.cfg.run_dir.join(format!("testsvc-{nonce}"));
    let isolated_tree = req_dir.join("tree");
    let _ = fs::create_dir_all(&req_dir);

    let result = (|| -> io::Result<TestResponse> {
        let base_ref = git(workspace_tree, &["rev-parse", "HEAD"])?;
        let objects_dir = shared.cfg.objects_repo.join("objects");
        worker_git::create_checkout(&isolated_tree, &objects_dir, base_ref.trim())?;

        // Replicate tracked diff and untracked non-dot files safely through open_tree/git.
        sync_dirty_changes(workspace_tree, &isolated_tree)?;

        let effective_cmd = if filter.is_empty() {
            shared.cfg.test_cmd.clone()
        } else {
            append_filter_to_cmd(&shared.cfg.test_cmd, filter)
        };
        // Hash actual staged bytes and modes, including untracked tests. A status
        // listing alone aliases edits of the same files.
        git(&isolated_tree, &["add", "-A", "--", "."])?;
        let tree_hash = git(&isolated_tree, &["write-tree"])?;
        let env_fp = environment_fingerprint(&shared.ctx);
        let cache_key = GateCacheKeyV2::new(
            tree_hash,
            &effective_cmd,
            "test-service-full-v4",
            env_fp,
            &shared.cfg.toolchain_fp,
        );
        let singleflight_key = cache_key.digest();

        // In-flight singleflight deduplication.
        enum Role {
            Leader(Arc<InFlightSlot>),
            Follower(Arc<InFlightSlot>),
        }
        let role = {
            let mut map = shared.in_flight.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(existing) = map.get(&singleflight_key) {
                Role::Follower(Arc::clone(existing))
            } else {
                let slot = InFlightSlot::new();
                map.insert(singleflight_key.clone(), Arc::clone(&slot));
                Role::Leader(slot)
            }
        };
        match role {
            Role::Follower(slot) => {
                shared.coalesced_hits.fetch_add(1, Ordering::Relaxed);
                Ok(slot.wait())
            }
            Role::Leader(slot) => {
                let out = run_isolated_test(shared, &isolated_tree, &req_dir, &cache_key);
                {
                    let mut map = shared.in_flight.lock().unwrap_or_else(|p| p.into_inner());
                    map.remove(&singleflight_key);
                }
                match out {
                    Ok(resp) => {
                        slot.complete(resp.clone());
                        Ok(resp)
                    }
                    Err(e) => {
                        let fail = TestResponse {
                            ok: false,
                            exit_code: 1,
                            coalesced: false,
                            cached: false,
                            skipped_by_trace: 0,
                            ran_tests: 0,
                            output: format!("shared test service error: {e}\n"),
                        };
                        slot.complete(fail.clone());
                        Ok(fail)
                    }
                }
            }
        }
    })();

    let _ = worker_git::discard(&req_dir);
    let _ = fs::remove_dir_all(&req_dir);

    result.unwrap_or_else(|err| TestResponse {
        ok: false,
        exit_code: 1,
        coalesced: false,
        cached: false,
        skipped_by_trace: 0,
        ran_tests: 0,
        output: format!("shared test service failed: {err}\n"),
    })
}

fn run_isolated_test(
    shared: &Arc<SharedTestService>,
    tree: &Path,
    req_dir: &Path,
    cache_key: &GateCacheKeyV2,
) -> io::Result<TestResponse> {
    // Traces only cover previously discovered tests. Even a nonempty
    // shortlist can exclude newly added tests, so never export a shortlist
    // or infer a passing verdict from unchanged reads.
    let skipped_by_trace = 0;
    let effective_cmd = &cache_key.test_cmd;
    if let Some((entry, manifest)) = shared.cache.lookup_test(cache_key, true) {
        shared.cache_hits.fetch_add(1, Ordering::Relaxed);
        return Ok(TestResponse {
            ok: entry.passed,
            exit_code: entry.exit_code,
            coalesced: false,
            cached: true,
            skipped_by_trace,
            ran_tests: manifest.map_or(0, |m| m.entries.len()),
            output: format!(
                "shared test service cache hit (saved {:.3}s)\n{}",
                entry.elapsed_s, entry.log_excerpt
            ),
        });
    }

    // 3. Acquire broker lease & prepare FileAccessTracer.
    let broker_lease = if let Some(ref sock) = shared.cfg.broker_sock {
        if let Ok(client) = BrokerClient::connect(sock.clone()) {
            let req = AcquireRequest {
                priority: BuildPriority::SelfCheck,
                cost: 1,
                worker: "test-service".to_owned(),
                run_id: shared.cfg.run_id.clone(),
                // Coalesce only in the coordinator's private map above.
                // Another self-check lease cannot attest to this snapshot.
                key: None,
                preemptable: true,
                pid: std::process::id(),
            };
            match client.acquire_with_context(&req, None, &shared.ctx) {
                Ok(AcquireResult::Granted(lease)) => {
                    Some((lease, client.socket_path().to_path_buf()))
                }
                Err(err) if shared.ctx.stopped() => return Err(err),
                _ => None,
            }
        } else {
            None
        }
    } else {
        None
    };

    let outputs = req_dir.join("outputs");
    fs::DirBuilder::new().mode(0o700).create(&outputs)?;
    let trace_log = outputs.join("fs-trace.log");
    let tracer = FileAccessTracer::prepare(tree, &shared.cfg.cache_root, &trace_log).ok();
    let log_path = req_dir.join("gate.log");
    let manifest_path = outputs.join("manifest.jsonl");
    let mut cmd = gate_command_with_writable(shared.ctx.as_ref(), "sh", tree, &[&outputs]);
    cmd.env_remove("SWARM_TRACED_TESTS");
    cmd.env("SWARM_TEST_MANIFEST", &manifest_path);
    if let Some(ref t) = tracer {
        for (k, v) in t.env_vars(req_dir) {
            cmd.env(k, v);
        }
    }
    if let Some((ref lease, ref sock)) = broker_lease {
        let threads = lease.allocated_threads().to_string();
        cmd.env(ENV_HEAVY_TOKEN_HELD, "1")
            .env(ENV_BROKER_SOCK, sock)
            .env("SWARM_ALLOCATED_THREADS", &threads)
            .env("CARGO_BUILD_JOBS", &threads)
            .env("RAYON_NUM_THREADS", &threads);
    }
    let log_file = fs::File::create(&log_path)?;
    cmd.args(["-c", effective_cmd])
        .stdin(Stdio::null())
        .stdout(log_file.try_clone()?)
        .stderr(log_file);

    let started = Instant::now();
    let mut child = crate::process::spawn_in_group(&mut cmd)?;
    let status = wait_limited(&mut child, shared.cfg.timeout, &shared.ctx)?;
    let elapsed = started.elapsed();
    let exit_code = status.and_then(|s| s.code()).unwrap_or(1);
    let ok = status.is_some_and(|s| s.success());
    if let Some((lease, _)) = broker_lease {
        let wall_ms = elapsed.as_millis().min(u64::MAX as u128) as u64;
        let _ = lease.release_with_summary(exit_code, wall_ms, exit_code == 137, "");
    }

    let output = fs::read_to_string(&log_path).unwrap_or_default();
    let parsed_manifest = parse_auto(Some(&manifest_path), None, Some(&output));
    let ran_tests = parsed_manifest.as_ref().map_or(0, |m| m.entries.len());

    if ok {
        let now_unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let _ = shared.cache.store_test(
            cache_key,
            &GateCacheEntry {
                passed: true,
                exit_code,
                elapsed_s: elapsed.as_secs_f64(),
                created_unix: now_unix,
                log_excerpt: output.chars().take(4096).collect(),
            },
            parsed_manifest.as_ref(),
        );
        if let Some(ref t) = tracer {
            let reads = t.collect_reads();
            if !reads.is_empty() {
                if let Some(ref manifest) = parsed_manifest {
                    let mut ledger = shared.ledger.lock().unwrap_or_else(|p| p.into_inner());
                    for (id, rec) in &manifest.entries {
                        if rec.outcome == TestOutcome::Passed {
                            let _ = ledger.record_from_tree(
                                tree,
                                &id.0,
                                &reads,
                                &shared.cfg.toolchain_fp,
                                &cache_key.cone_fingerprint,
                                true,
                            );
                        }
                    }
                    let _ = ledger.save();
                }
            }
        }
    }

    Ok(TestResponse {
        ok,
        exit_code,
        coalesced: false,
        cached: false,
        skipped_by_trace,
        ran_tests,
        output,
    })
}

fn sync_dirty_changes(src_tree: &Path, dst_tree: &Path) -> io::Result<()> {
    let diff = git_command(src_tree)
        .args(["diff", "--binary", "HEAD"])
        .output()?;
    if !diff.status.success() {
        return Err(io::Error::other("git diff failed for test workspace"));
    }
    if !diff.stdout.is_empty() {
        let mut apply = git_command(dst_tree)
            .args(["apply", "--allow-empty", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        if let Some(mut stdin) = apply.stdin.take() {
            stdin.write_all(&diff.stdout)?;
        }
        if !apply.wait()?.success() {
            return Err(io::Error::other("git apply failed for test workspace"));
        }
    }
    let untracked = checked(
        git_command(src_tree).args(["ls-files", "--others", "--exclude-standard", "-z"]),
        "list new test files",
    )?;
    if !untracked.stdout.is_empty() {
        let src_root = worker_git::open_tree(src_tree)?;
        let dst_root = worker_git::open_tree(dst_tree)?;
        for raw in untracked.stdout.split(|&b| b == 0) {
            if raw.is_empty() {
                continue;
            }
            let rel = std::str::from_utf8(raw).map_err(io::Error::other)?;
            if rel.starts_with(".swarm/") || rel == ".swarm" {
                continue;
            }
            let bytes = src_root.read(rel, 4 * 1024 * 1024)?;
            dst_root.write(rel, &bytes, false)?;
        }
    }
    Ok(())
}

fn environment_fingerprint(ctx: &RunContext) -> String {
    // Domain-separate these results from older trace-narrowed successes.
    // Include the selection policy even though an inherited test list is
    // explicitly removed before execution. Persist only the digest.
    let mut payload = format!(
        "SWARM_TRACED_TESTS=unset\n{:?}\n{:?}",
        ctx.gate_wrapper(),
        ctx.gate_sandbox()
    )
    .into_bytes();
    for (name, value) in env::vars_os().collect::<BTreeMap<_, _>>() {
        for field in [name, value] {
            let bytes = field.as_encoded_bytes();
            payload.extend_from_slice(&bytes.len().to_le_bytes());
            payload.extend_from_slice(bytes);
        }
    }
    sha256_hex(&payload)
}

fn append_filter_to_cmd(cmd: &str, filter: &str) -> String {
    let clean: String = filter
        .chars()
        .filter(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | ':' | '/'))
        .collect();
    if clean.is_empty() {
        return cmd.to_owned();
    }
    format!("{cmd} {clean}")
}

/// Pure-Rust UDS client executed by worker `.swarm/test` (`swarm heavy --test -- [filter...]`).
pub fn run_test_client(args: &[String]) -> io::Result<i32> {
    let sock_path = env::var_os(ENV_TEST_SOCK)
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotConnected,
                "SWARM_TEST_SOCK is not set; run tests via `sh .swarm/heavy <cmd>` instead",
            )
        })?;
    let cwd = env::current_dir()?;
    let filter = args.join(" ");
    let mut stream = UnixStream::connect(&sock_path)?;
    stream.set_read_timeout(Some(Duration::from_secs(300)))?;
    let req = format!(
        "{{\"op\":\"test\",\"workspace_tree\":\"{}\",\"filter\":\"{}\"}}\n",
        json_escape(&cwd.to_string_lossy()),
        json_escape(filter.trim()),
    );
    stream.write_all(req.as_bytes())?;
    stream.flush()?;

    let mut line = String::new();
    let mut reader = BufReader::new(stream);
    reader.read_line(&mut line)?;
    let val = parse_json(line.trim())
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("bad reply: {e}")))?;
    let output = val.get("output").and_then(JsonVal::as_str).unwrap_or("");
    let exit_code = val.get("exit_code").and_then(JsonVal::as_i64).unwrap_or(1) as i32;
    let coalesced = val
        .get("coalesced")
        .and_then(JsonVal::as_bool)
        .unwrap_or(false);
    let cached = val
        .get("cached")
        .and_then(JsonVal::as_bool)
        .unwrap_or(false);
    let skipped = val
        .get("skipped_by_trace")
        .and_then(JsonVal::as_u64)
        .unwrap_or(0);
    if !output.is_empty() {
        print!("{output}");
        if !output.ends_with('\n') {
            println!();
        }
    }
    if coalesced || cached || skipped > 0 {
        eprintln!(
            "[swarm test service: coalesced={coalesced} cached={cached} skipped_by_trace={skipped}]"
        );
    }
    Ok(exit_code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_test_service_executes_isolates_and_coalesces_concurrent_requests() {
        let root = env::temp_dir().join(format!("swarm-tsvc-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let repo = root.join("repo");
        let run_dir = root.join("run");
        let objects = run_dir.join("objects.git");
        let cache_root = root.join("cache");
        fs::create_dir_all(&repo).unwrap();
        fs::create_dir_all(&run_dir).unwrap();

        git(&repo, &["init", "-q", "-b", "main"]).unwrap();
        fs::write(repo.join("val.txt"), "1\n").unwrap();
        git(&repo, &["add", "-A"]).unwrap();
        git(
            &repo,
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
                "base",
            ],
        )
        .unwrap();
        let base = git(&repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_owned();
        crate::process::checked(
            crate::process::git_command(&repo)
                .args(["clone", "-q", "--bare", "."])
                .arg(&objects),
            "bare clone",
        )
        .unwrap();

        // Worker checkout with dirty edit
        let worker_tree = run_dir.join("agent-1/tree");
        worker_git::create_checkout(&worker_tree, &objects.join("objects"), &base).unwrap();
        worker_git::create(
            &run_dir.join("agent-1"),
            &worker_tree,
            &objects.join("objects"),
            &base,
        )
        .unwrap();
        worker_git::write_tree_file(&worker_tree, "val.txt", b"42\n", false).unwrap();

        // Command sleeps slightly on cold run so concurrent calls coalesce in-flight,
        // and verifies val.txt == 42 in isolated checkout.
        let cmd =
            "test ! -f new_failure && grep -q '^42$' val.txt && python3 -c \"import time; time.sleep(0.15)\" && echo ok_42";
        let handle = start_test_service(TestServiceConfig {
            repo: repo.clone(),
            run_dir: run_dir.clone(),
            cache_root: cache_root.clone(),
            objects_repo: objects.clone(),
            base_commit: base,
            test_cmd: cmd.to_owned(),
            timeout: Some(Duration::from_secs(15)),
            toolchain_fp: "test".to_owned(),
            broker_sock: None,
            run_id: "ts-test".to_owned(),
        })
        .unwrap();

        let sock = handle.socket_path().to_path_buf();
        let mut threads = Vec::new();
        for _ in 0..3 {
            let s = sock.clone();
            let wt = worker_tree.clone();
            threads.push(thread::spawn(move || {
                let mut stream = UnixStream::connect(&s).unwrap();
                let req = format!(
                    "{{\"op\":\"test\",\"workspace_tree\":\"{}\",\"filter\":\"\"}}\n",
                    json_escape(&wt.to_string_lossy())
                );
                stream.write_all(req.as_bytes()).unwrap();
                let mut line = String::new();
                BufReader::new(stream).read_line(&mut line).unwrap();
                line
            }));
        }
        let replies: Vec<String> = threads.into_iter().map(|h| h.join().unwrap()).collect();
        for r in &replies {
            assert!(r.contains("\"ok\":true"), "{r}");
            assert!(r.contains("ok_42"), "{r}");
        }
        let (total, coalesced, cached, _) = handle.stats();
        assert_eq!(total, 3);
        assert!(
            coalesced + cached >= 2,
            "expected singleflight/cache reuse: coalesced={coalesced} cached={cached}"
        );

        let shared = &handle.shared;
        assert!(!execute_test_request(shared, &repo, "").ok);
        let env_fp = environment_fingerprint(&shared.ctx);
        for id in ["first", "second"] {
            for fp in ["default", &env_fp] {
                shared
                    .ledger
                    .lock()
                    .unwrap()
                    .record_from_tree(&worker_tree, id, &["val.txt".to_owned()], "test", fp, true)
                    .unwrap();
            }
        }
        worker_git::write_tree_file(&worker_tree, "new_failure", b"fail", false).unwrap();
        let failed = execute_test_request(shared, &worker_tree, "");
        assert!(!failed.ok && !failed.cached, "{}", failed.output);
        assert_eq!(failed.exit_code, 1);
        assert!(
            !failed.output.contains("shared test service"),
            "{}",
            failed.output
        );
        handle.stop();
        let record = fs::read_to_string(run_dir.join("test-service.json")).unwrap();
        let stats = parse_json(&record).unwrap();
        assert_eq!(stats.get("requests").and_then(JsonVal::as_u64), Some(5));
        assert_eq!(
            stats.get("socket_present").and_then(JsonVal::as_bool),
            Some(true)
        );
        assert!(!sock.exists());
        let _ = fs::remove_dir_all(&root);
    }
}
