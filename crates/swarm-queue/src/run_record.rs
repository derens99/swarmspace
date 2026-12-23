//! Durable run inputs, result rows and resume state, independent of merge and UI.
use crate::assist::AssistSettings;
use crate::process::read_git;
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;
pub(crate) mod resume;
use crate::run_results::parse_results;
pub use crate::run_results::{RunDisposition, RunPublication};
pub use resume::{load_resume_tasks, no_tasks_error, pending_tasks_for_resume, ResumeTasks};
pub(crate) use resume::{
    save_requeued_dependency, save_spawned_task, spawned_task_path, user_task_snapshot_path,
    ResumeMail, SpawnedTask,
};

/// Persisted invocation metadata written to `<run-dir>/run-manifest.tsv` so
/// `swarm resume <run-dir>` can retry only failed or interrupted tasks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunManifest {
    pub repo: PathBuf,
    pub branch: String,
    pub base: String,
    pub test: String,
    pub runner: Vec<String>,
    pub tasks: Vec<String>,
}

/// Read the latest task dispositions and actual publication recorded for a run.
pub fn load_run_disposition(run_dir: &Path) -> io::Result<RunDisposition> {
    let text = match fs::read_to_string(run_dir.join("results.tsv")) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(error),
    };
    Ok(disposition(
        &text,
        load_manifest_extra(run_dir, "completed_tasks"),
    ))
}

pub(crate) fn disposition(text: &str, carried: Option<String>) -> RunDisposition {
    let mut run = parse_results(text);
    if let Some(agents) = carried {
        for agent in agents.split(',').filter(|agent| !agent.is_empty()) {
            run.add_carried(agent);
        }
    }
    run
}

/// Find the exact verified commit to carry into a resumed run.
pub fn verified_resume_base(run_dir: &Path, manifest: &RunManifest) -> io::Result<String> {
    let run = load_run_disposition(run_dir)?;
    resume_base(run_dir, manifest, &run)
}

fn resume_base(run_dir: &Path, manifest: &RunManifest, run: &RunDisposition) -> io::Result<String> {
    let objects = run_dir.join("objects.git");
    let resolve = |repo: &Path, rev: &str| {
        let rev = format!("{rev}^{{commit}}");
        read_git(repo, &["rev-parse", "--verify", "--end-of-options", &rev])
    };
    let resolve_base = |rev: &str| resolve(&manifest.repo, rev).or_else(|_| resolve(&objects, rev));
    if !run.verified_tip.is_empty() {
        return resolve_base(&run.verified_tip);
    }
    let watermark = resolve(&objects, "refs/swarm/verified-watermark").ok();
    let fast_tip = resolve(&objects, "refs/swarm/fast-tip").ok();
    let publication = run
        .publication
        .as_ref()
        .map(|p| p.tip.as_str())
        .filter(|sha| !sha.is_empty());
    // Older runs could stage or publish the unverified tail on interruption.
    // A different recorded destination may be the result of a verified rebase.
    let candidate = publication
        .filter(|sha| Some(*sha) != fast_tip.as_deref())
        .or(watermark.as_deref());
    if let Some(candidate) = candidate {
        return resolve_base(candidate);
    }
    // Non-tiered runs write the tip after each gate passes.
    if fast_tip.is_none() {
        if let Ok(sha) =
            fs::read_to_string(run_dir.join("tip")).and_then(|tip| resolve_base(tip.trim()))
        {
            return Ok(sha);
        }
    }
    let base = if manifest.base.is_empty() {
        &run.base
    } else {
        &manifest.base
    };
    if base.is_empty() {
        return Err(io::Error::other(
            "run does not record a verified base commit",
        ));
    }
    resolve_base(base)
}

// A process can be killed before writing final dispositions. Check older
// tentative accepted rows against the same verified history used to resume.
fn load_resume_disposition(run_dir: &Path, manifest: &RunManifest) -> io::Result<RunDisposition> {
    let mut run = load_run_disposition(run_dir)?;
    let objects = run_dir.join("objects.git");
    if !run.verified_tip.is_empty() || !objects.is_dir() {
        return Ok(run);
    }
    let tip = resume_base(run_dir, manifest, &run)?;
    let base = if manifest.base.is_empty() {
        &run.base
    } else {
        &manifest.base
    };
    let revision = if base.is_empty() {
        tip
    } else {
        format!("{base}..{tip}")
    };
    let history = read_git(&objects, &["rev-list", &revision])
        .or_else(|_| read_git(&manifest.repo, &["rev-list", &revision]))?;
    let verified: HashSet<&str> = history.lines().chain([base.as_str()]).collect();
    for row in run.rows.values_mut() {
        if row.outcome == "accepted"
            && !row.commit.is_empty()
            && row.commit != "-"
            && !verified.contains(row.commit.as_str())
        {
            row.outcome = "unverified".to_owned();
        }
    }
    Ok(run)
}

/// Persist run metadata into `<run-dir>/run-manifest.tsv`.
pub fn save_run_manifest(run_dir: &Path, manifest: &RunManifest) -> io::Result<()> {
    let mut out = String::new();
    out.push_str(&format!("repo\t{}\n", manifest.repo.display()));
    out.push_str(&format!("branch\t{}\n", manifest.branch));
    out.push_str(&format!("base\t{}\n", manifest.base));
    // Legacy test records contain literal shell backslashes, so only decode
    // escapes under a distinct key.
    if manifest.test.contains(['\n', '\r']) {
        out.push_str(&format!("test_escaped\t{}\n", escape_field(&manifest.test)));
    } else {
        out.push_str(&format!("test\t{}\n", manifest.test));
    }
    // Legacy runner records use literal backslashes and reserve an empty
    // value for zero arguments. Escape each argument before joining fields.
    if matches!(manifest.runner.as_slice(), [arg] if arg.is_empty())
        || manifest
            .runner
            .iter()
            .any(|arg| arg.contains(['\t', '\n', '\r']))
    {
        out.push_str("runner_escaped");
        for arg in &manifest.runner {
            out.push('\t');
            out.push_str(&escape_field(arg));
        }
        out.push('\n');
    } else {
        out.push_str(&format!("runner\t{}\n", manifest.runner.join("\t")));
    }
    // Declared before the task lines so a file cut short is recognisable.
    out.push_str(&format!("tasks\t{}\n", manifest.tasks.len()));
    for task in &manifest.tasks {
        out.push_str(&format!("task\t{task}\n"));
    }
    write_atomic(&run_dir.join("run-manifest.tsv"), out.as_bytes())
}

pub use swarm_workspace::write_atomic;

/// Why `<run-dir>/run-manifest.tsv` could not be read, in words that name the
/// path and tell apart a directory that does not exist, a directory that is
/// not a run, and a run that stopped before it had anything to resume.
fn unreadable_manifest(run_dir: &Path, error: &io::Error) -> io::Error {
    let dir = run_dir.display();
    let manifest = run_dir.join("run-manifest.tsv");
    let message = match fs::metadata(run_dir) {
        Err(_) => format!("run directory {dir} does not exist"),
        Ok(meta) if !meta.is_dir() => {
            format!("{dir} is not a run directory: it is not a directory")
        }
        Ok(_) if manifest.exists() => {
            format!("cannot read {}: {error}", manifest.display())
        }
        Ok(_) if ["base.log", "results.tsv", "events.jsonl"]
            .iter()
            .any(|name| run_dir.join(name).exists()) =>
        {
            format!(
                "the run in {dir} stopped before any task started, so there is nothing to resume or inspect: it has no {} (the test command failed on the starting commit, or the run was interrupted; see {}). Fix the cause and start `swarm run` again with a new run directory",
                manifest.display(),
                run_dir.join("base.log").display()
            )
        }
        Ok(_) => format!(
            "{dir} is not a run directory: it has no run-manifest.tsv (expected the <run-dir> given to `swarm run`)"
        ),
    };
    io::Error::new(error.kind(), message)
}

/// Load `<run-dir>/run-manifest.tsv`.
pub fn load_run_manifest(run_dir: &Path) -> io::Result<RunManifest> {
    let raw = fs::read_to_string(run_dir.join("run-manifest.tsv"))
        .map_err(|error| unreadable_manifest(run_dir, &error))?;
    parse_manifest(run_dir, &raw)
}

pub(crate) fn parse_manifest(run_dir: &Path, raw: &str) -> io::Result<RunManifest> {
    let truncated = |why: String| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "{} is truncated ({why}); the run cannot be resumed from it",
                run_dir.join("run-manifest.tsv").display()
            ),
        )
    };
    // Every record ends with a newline, so a partial final line means the
    // last write never finished.
    if !raw.is_empty() && !raw.ends_with('\n') {
        return Err(truncated("the last line is incomplete".to_owned()));
    }
    let mut repo = None;
    let mut branch = None;
    let mut base = None;
    let mut test = None;
    let mut runner = Vec::new();
    let mut tasks = Vec::new();
    let mut declared_tasks: Option<usize> = None;

    for line in raw.lines() {
        let Some((key, val)) = line.split_once('\t') else {
            continue;
        };
        match key {
            "repo" => repo = Some(PathBuf::from(val)),
            "branch" => branch = Some(val.to_owned()),
            "base" => base = Some(val.to_owned()),
            "test" => test = Some(val.to_owned()),
            "test_escaped" => test = Some(unescape_field(val)),
            "runner" if val.is_empty() => runner.clear(),
            "runner" => runner = val.split('\t').map(str::to_owned).collect(),
            "runner_escaped" => runner = val.split('\t').map(unescape_field).collect(),
            "task" => tasks.push(val.to_owned()),
            "tasks" => declared_tasks = val.parse().ok(),
            "extra" if val == "eager_baseline\tfailed" => {
                return Err(io::Error::other(format!(
                    "baseline failed in {}. No work was published. See {} and start a new run after fixing the baseline",
                    run_dir.display(), run_dir.join("base.log").display()
                )));
            }
            _ => {}
        }
    }
    if let Some(declared) = declared_tasks.filter(|declared| *declared != tasks.len()) {
        return Err(truncated(format!(
            "it declares {declared} tasks but lists {}",
            tasks.len()
        )));
    }

    Ok(RunManifest {
        repo: repo.ok_or_else(|| io::Error::other("run-manifest.tsv missing repo"))?,
        branch: branch.ok_or_else(|| io::Error::other("run-manifest.tsv missing branch"))?,
        base: base.unwrap_or_default(),
        test: test.ok_or_else(|| io::Error::other("run-manifest.tsv missing test"))?,
        runner,
        tasks,
    })
}

/// Append an optional `extra\t<key>\t<value>` line to
/// `<run-dir>/run-manifest.tsv`. The latest value saved for a key wins.
/// `save_run_manifest` rewrites the file, so call this after it.
pub fn save_manifest_extra(run_dir: &Path, key: &str, value: &str) -> io::Result<()> {
    if key.is_empty() || key.contains(['\t', '\n', '\r']) || value.contains(['\n', '\r']) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "manifest extra needs a non-empty key without tabs, and no newlines in key or value",
        ));
    }
    let _lock = manifest_lock(run_dir)?;
    let path = run_dir.join("run-manifest.tsv");
    let mut bytes = match swarm_workspace::nofollow::read_file_no_follow(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(error) => return Err(error),
    };
    // Never turn a torn legacy append into a complete record.
    bytes.truncate(bytes.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1));
    writeln!(bytes, "extra\t{key}\t{value}")?;
    write_atomic(&path, &bytes)
}

// Lock a stable inode across the read and rename, including across processes.
fn manifest_lock(run_dir: &Path) -> io::Result<File> {
    let path = run_dir.join(".run-manifest.lock");
    let lock = swarm_workspace::nofollow::append_no_follow(&path)?;
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !swarm_workspace::disk::try_flock_exclusive(&lock)? {
        if std::time::Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("timed out waiting for manifest lock {}", path.display()),
            ));
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    Ok(lock)
}

/// Return the latest value saved for `key` by `save_manifest_extra`.
pub fn load_manifest_extra(run_dir: &Path, key: &str) -> Option<String> {
    let raw = fs::read_to_string(run_dir.join("run-manifest.tsv")).ok()?;
    manifest_extra(&raw, key)
}

pub(crate) fn manifest_extra(raw: &str, key: &str) -> Option<String> {
    // A final line without its newline is an append that never finished.
    raw.split_inclusive('\n')
        .filter_map(|line| line.strip_suffix('\n'))
        .filter_map(|line| line.strip_prefix("extra\t")?.split_once('\t'))
        .rfind(|(k, _)| *k == key)
        .map(|(_, v)| v.to_owned())
}

/// Every `swarm run` option, persisted so `swarm resume` can replay the run
/// with the same behaviour.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SavedRunFlags {
    pub profile: Option<String>,
    /// `"off"`, `"all"`, `"append-only"`, or `"structural"`.
    pub union_mode: String,
    pub repair: bool,
    pub land: bool,
    pub batch: bool,
    pub gate_lanes: usize,
    pub warm_workers: bool,
    pub eager_workers: bool,
    pub cold_gate: bool,
    pub protect: Option<String>,
    pub protect_mode: String,
    pub hedge: bool,
    pub hedge_stall_s: Option<u64>,
    pub rescue_runner: Option<Vec<String>>,
    pub max_cost_usd: Option<f64>,
    pub affected_tests: bool,
    pub port_base: Option<u16>,
    pub port_stride: Option<u16>,
    pub timeout_s: Option<u64>,
    pub test_timeout_s: Option<u64>,
    pub jobs: Option<usize>,
    pub gate_cache: bool,
    pub reuse_landed_baseline: bool,
    pub gate_cache_dir: Option<String>,
    pub sync_trunk: Option<String>,
    pub fast_test: Option<String>,
    /// `--gate-wrapper` / `[gate] wrapper`, so a resumed run stays sandboxed.
    pub gate_wrapper: Option<String>,
    pub publish_policy: Option<String>,
    pub exclusive_gate: bool,
    pub max_builds: Option<usize>,
    pub max_train_size: Option<usize>,
    pub disk_floor_gb: Option<f64>,
    pub use_slots: bool,
    pub use_broker: bool,
    pub use_governor: bool,
    pub train: bool,
    pub preserve_tmpdir: Option<bool>,
    /// `None` records a run started before its resolved assist options were saved.
    pub assist: Option<AssistSettings>,
    /// `"off"`, `"escalate"`, or `"strict"` (empty in older manifests).
    pub ssi_mode: String,
    /// `"off"`, `"report"`, or `"enforce"` (empty in older manifests).
    pub mutation_mode: String,
    pub mutation_budget: Option<usize>,
    pub mutation_min_kill: Option<u8>,
    pub mutation_timeout_s: Option<u64>,
    pub interaction_guard: String,
    pub shard_queue: String,
    pub sandbox_mode: String,
    pub sidecars: Vec<String>,
    pub restore_failed_edits: bool,
}

/// Manifest extra key holding the whole flag set on one line, so the latest
/// save replaces every field at once (including options reset to `None`).
pub(crate) const RUN_FLAGS_KEY: &str = "run_flags";

/// Escape a value so it fits in one tab-separated field.
fn escape_field(raw: &str) -> String {
    raw.replace('\\', "\\\\")
        .replace('\t', "\\t")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
}

fn unescape_field(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('t') => out.push('\t'),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some(other) => out.push(other),
            None => out.push('\\'),
        }
    }
    out
}

/// Persist `flags` into `<run-dir>/run-manifest.tsv` as a manifest extra.
/// `save_run_manifest` rewrites the file, so call this after it.
pub fn save_run_flags(run_dir: &Path, flags: &SavedRunFlags) -> io::Result<()> {
    // Exhaustive destructuring: adding a field without saving it fails to build.
    let SavedRunFlags {
        profile,
        union_mode,
        repair,
        land,
        batch,
        gate_lanes,
        warm_workers,
        eager_workers,
        cold_gate,
        protect,
        protect_mode,
        hedge,
        hedge_stall_s,
        rescue_runner,
        max_cost_usd,
        affected_tests,
        port_base,
        port_stride,
        timeout_s,
        test_timeout_s,
        jobs,
        gate_cache,
        reuse_landed_baseline,
        gate_cache_dir,
        sync_trunk,
        fast_test,
        gate_wrapper,
        publish_policy,
        exclusive_gate,
        max_builds,
        max_train_size,
        disk_floor_gb,
        use_slots,
        use_broker,
        use_governor,
        train,
        preserve_tmpdir,
        assist,
        ssi_mode,
        mutation_mode,
        mutation_budget,
        mutation_min_kill,
        mutation_timeout_s,
        interaction_guard,
        shard_queue,
        sandbox_mode,
        sidecars,
        restore_failed_edits,
    } = flags;

    let mut fields = Vec::new();
    let mut put = |key: &str, value: Option<String>| {
        if let Some(value) = value {
            fields.push(format!("{key}={}", escape_field(&value)));
        }
    };
    put("profile", profile.clone());
    put("union_mode", Some(union_mode.clone()));
    put("repair", Some(repair.to_string()));
    put("land", Some(land.to_string()));
    put("batch", batch.then(|| batch.to_string()));
    put("gate_lanes", Some(gate_lanes.to_string()));
    put("warm_workers", Some(warm_workers.to_string()));
    put("eager_workers", Some(eager_workers.to_string()));
    put("cold_gate", Some(cold_gate.to_string()));
    put("protect", protect.clone());
    put("protect_mode", Some(protect_mode.clone()));
    put("hedge", hedge.then(|| hedge.to_string()));
    put("hedge_stall_s", hedge_stall_s.map(|v| v.to_string()));
    // A marker keeps `Some(vec![])` distinct from `None`; then one field per arg.
    put(
        "rescue_runner",
        rescue_runner.as_ref().map(|_| String::new()),
    );
    for arg in rescue_runner.iter().flatten() {
        put("rescue_arg", Some(arg.clone()));
    }
    put("max_cost_usd", max_cost_usd.map(|v| v.to_string()));
    put("affected_tests", Some(affected_tests.to_string()));
    put("port_base", port_base.map(|v| v.to_string()));
    put("port_stride", port_stride.map(|v| v.to_string()));
    put("timeout_s", timeout_s.map(|v| v.to_string()));
    put("test_timeout_s", test_timeout_s.map(|v| v.to_string()));
    put("jobs", jobs.map(|v| v.to_string()));
    put("gate_cache", Some(gate_cache.to_string()));
    put(
        "reuse_landed_baseline",
        Some(reuse_landed_baseline.to_string()),
    );
    put("gate_cache_dir", gate_cache_dir.clone());
    put("sync_trunk", sync_trunk.clone());
    put("fast_test", fast_test.clone());
    put("gate_wrapper", gate_wrapper.clone());
    put("publish_policy", publish_policy.clone());
    put("exclusive_gate", Some(exclusive_gate.to_string()));
    put("max_builds", max_builds.map(|v| v.to_string()));
    put("max_train_size", max_train_size.map(|v| v.to_string()));
    put("disk_floor_gb", disk_floor_gb.map(|v| v.to_string()));
    put("use_slots", Some(use_slots.to_string()));
    put("use_broker", Some(use_broker.to_string()));
    put("use_governor", Some(use_governor.to_string()));
    put("train", Some(train.to_string()));
    put("preserve_tmpdir", preserve_tmpdir.map(|v| v.to_string()));
    if let Some(assist) = assist {
        put("assist", Some(String::new()));
        put("assist_check", assist.check_cmd.clone());
        put(
            "assist_flake_retries",
            Some(assist.flake_retries.to_string()),
        );
        put("assist_flake_rerun", assist.flake_rerun_cmd.clone());
        put(
            "assist_notes",
            assist.notes.then(|| assist.notes.to_string()),
        );
        put(
            "assist_collaboration",
            Some(assist.collaboration.as_str().to_owned()),
        );
        put("assist_plan_reviewer", assist.plan_reviewer.clone());
        put("assist_max_spawn", Some(assist.max_spawn.to_string()));
        put(
            "assist_memory_dir",
            assist
                .memory_dir
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned()),
        );
        put(
            "assist_no_accept_preflight",
            Some(assist.no_accept_preflight.to_string()),
        );
    }
    put("ssi_mode", (!ssi_mode.is_empty()).then(|| ssi_mode.clone()));
    put(
        "mutation_mode",
        (!mutation_mode.is_empty()).then(|| mutation_mode.clone()),
    );
    put("mutation_budget", mutation_budget.map(|v| v.to_string()));
    put(
        "mutation_min_kill",
        mutation_min_kill.map(|v| v.to_string()),
    );
    put(
        "mutation_timeout_s",
        mutation_timeout_s.map(|v| v.to_string()),
    );
    put(
        "interaction_guard",
        (!interaction_guard.is_empty()).then(|| interaction_guard.clone()),
    );
    put(
        "shard_queue",
        (!shard_queue.is_empty()).then(|| shard_queue.clone()),
    );
    put(
        "sandbox_mode",
        (!sandbox_mode.is_empty()).then(|| sandbox_mode.clone()),
    );
    for spec in sidecars {
        put("sidecar", Some(spec.clone()));
    }
    put(
        "restore_failed_edits",
        Some(restore_failed_edits.to_string()),
    );

    save_manifest_extra(run_dir, RUN_FLAGS_KEY, &fields.join("\t"))
}

/// Load the flags saved by `save_run_flags`. Returns `None` for manifests
/// without saved flags, or when a saved value cannot be parsed. Unknown keys
/// are ignored.
pub fn load_run_flags(run_dir: &Path) -> Option<SavedRunFlags> {
    parse_run_flags(&load_manifest_extra(run_dir, RUN_FLAGS_KEY)?)
}

fn parse_run_flags(raw: &str) -> Option<SavedRunFlags> {
    let mut flags = SavedRunFlags::default();
    for field in raw.split('\t') {
        let (key, value) = field.split_once('=')?;
        let v = unescape_field(value);
        match key {
            "profile" => flags.profile = Some(v),
            "union_mode" => flags.union_mode = v,
            "repair" => flags.repair = v.parse().ok()?,
            "land" => flags.land = v.parse().ok()?,
            "batch" => flags.batch = v.parse().ok()?,
            "gate_lanes" => flags.gate_lanes = v.parse().ok()?,
            "warm_workers" => flags.warm_workers = v.parse().ok()?,
            "eager_workers" => flags.eager_workers = v.parse().ok()?,
            "cold_gate" => flags.cold_gate = v.parse().ok()?,
            "protect" => flags.protect = Some(v),
            "protect_mode" => flags.protect_mode = v,
            "hedge" => flags.hedge = v.parse().ok()?,
            "hedge_stall_s" => flags.hedge_stall_s = Some(v.parse().ok()?),
            "rescue_runner" => flags.rescue_runner = Some(Vec::new()),
            "rescue_arg" => flags.rescue_runner.get_or_insert_with(Vec::new).push(v),
            "max_cost_usd" => flags.max_cost_usd = Some(v.parse().ok()?),
            "affected_tests" => flags.affected_tests = v.parse().ok()?,
            "port_base" => flags.port_base = Some(v.parse().ok()?),
            "port_stride" => flags.port_stride = Some(v.parse().ok()?),
            "timeout_s" => flags.timeout_s = Some(v.parse().ok()?),
            "test_timeout_s" => flags.test_timeout_s = Some(v.parse().ok()?),
            "jobs" => flags.jobs = Some(v.parse().ok()?),
            "gate_cache" => flags.gate_cache = v.parse().ok()?,
            "reuse_landed_baseline" => flags.reuse_landed_baseline = v.parse().ok()?,
            "gate_cache_dir" => flags.gate_cache_dir = Some(v),
            "sync_trunk" => flags.sync_trunk = Some(v),
            "fast_test" => flags.fast_test = Some(v),
            "gate_wrapper" => flags.gate_wrapper = Some(v),
            "publish_policy" => flags.publish_policy = Some(v),
            "exclusive_gate" => flags.exclusive_gate = v.parse().ok()?,
            "max_builds" => flags.max_builds = Some(v.parse().ok()?),
            "max_train_size" => flags.max_train_size = Some(v.parse().ok()?),
            "disk_floor_gb" => flags.disk_floor_gb = Some(v.parse().ok()?),
            "use_slots" => flags.use_slots = v.parse().ok()?,
            "use_broker" => flags.use_broker = v.parse().ok()?,
            "use_governor" => flags.use_governor = v.parse().ok()?,
            "train" => flags.train = v.parse().ok()?,
            "preserve_tmpdir" => flags.preserve_tmpdir = Some(v.parse().ok()?),
            "assist" => flags.assist = Some(AssistSettings::default()),
            "assist_check" => flags.assist.as_mut()?.check_cmd = Some(v),
            "assist_flake_retries" => flags.assist.as_mut()?.flake_retries = v.parse().ok()?,
            "assist_flake_rerun" => flags.assist.as_mut()?.flake_rerun_cmd = Some(v),
            "assist_notes" => flags.assist.as_mut()?.notes = v.parse().ok()?,
            "assist_collaboration" => flags.assist.as_mut()?.collaboration = v.parse().ok()?,
            "assist_plan_reviewer" => flags.assist.as_mut()?.plan_reviewer = Some(v),
            "assist_max_spawn" => flags.assist.as_mut()?.max_spawn = v.parse().ok()?,
            "assist_memory_dir" => flags.assist.as_mut()?.memory_dir = Some(PathBuf::from(v)),
            "assist_no_accept_preflight" => {
                flags.assist.as_mut()?.no_accept_preflight = v.parse().ok()?
            }
            "ssi_mode" => flags.ssi_mode = v,
            "mutation_mode" => flags.mutation_mode = v,
            "mutation_budget" => flags.mutation_budget = Some(v.parse().ok()?),
            "mutation_min_kill" => flags.mutation_min_kill = Some(v.parse().ok()?),
            "mutation_timeout_s" => flags.mutation_timeout_s = Some(v.parse().ok()?),
            "interaction_guard" => flags.interaction_guard = v,
            "shard_queue" => flags.shard_queue = v,
            "sandbox_mode" => flags.sandbox_mode = v,
            "sidecar" => flags.sidecars.push(v),
            "restore_failed_edits" => flags.restore_failed_edits = v.parse().ok()?,
            _ => {}
        }
    }
    Some(flags)
}

/// Decode the same settings we intend to dispatch. Only manifests predating
/// saved flags may fall back to the legacy defaults.
pub fn load_resume_flags(run_dir: &Path) -> io::Result<Option<SavedRunFlags>> {
    let manifest = fs::read_to_string(run_dir.join("run-manifest.tsv"))
        .map_err(|error| unreadable_manifest(run_dir, &error))?;
    let Some(raw) = manifest_extra(&manifest, RUN_FLAGS_KEY) else {
        return Ok(None);
    };
    let flags = parse_run_flags(&raw).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "invalid run_flags in {}. Cannot safely restore the saved settings.",
                run_dir.join("run-manifest.tsv").display()
            ),
        )
    })?;
    // 0.3 saved a stall interval even when automatic hedging was off.
    let retired = if flags.batch {
        "--batch"
    } else if flags.hedge {
        "--hedge"
    } else if flags
        .rescue_runner
        .as_ref()
        .is_some_and(|args| !args.is_empty())
    {
        "--rescue-runner"
    } else if !matches!(flags.shard_queue.as_str(), "" | "off" | "false") {
        "--shard-queue"
    } else if flags
        .assist
        .as_ref()
        .is_some_and(|a| a.notes && a.collaboration == crate::assist::Collaboration::Off)
    {
        "--notes"
    } else {
        return Ok(Some(flags));
    };
    Err(io::Error::other(format!(
        "{} used {retired}. Finish this run with Swarmspace 0.3.0 or start a new run. See docs/migration.md.",
        run_dir.display()
    )))
}

pub fn check_resume_compatibility(run_dir: &Path) -> io::Result<()> {
    load_resume_flags(run_dir).map(|_| ())
}

/// The `swarm run` options that were removed and that a run saved with, in
/// the order of their command-line spelling. `load_run_flags` ignores their
/// keys, so `swarm resume` needs this list to say what it continues without.
pub fn removed_run_flags(run_dir: &Path) -> Vec<&'static str> {
    let Some(raw) = load_manifest_extra(run_dir, RUN_FLAGS_KEY) else {
        return Vec::new();
    };
    let fields: Vec<(&str, &str)> = raw.split('\t').filter_map(|f| f.split_once('=')).collect();
    let was_on = |key: &str| fields.iter().any(|(k, v)| *k == key && *v == "true");
    let saved = |key: &str| fields.iter().any(|(k, _)| *k == key);
    let mut removed = Vec::new();
    for (key, flag) in [
        ("tournament", "--tournament"),
        ("baton", "--baton"),
        ("radar", "--radar"),
        ("witnesses", "--witnesses"),
        ("commutativity_check", "--commutativity-check"),
    ] {
        if was_on(key) {
            removed.push(flag);
        }
    }
    if saved("commutativity_probe") {
        removed.push("--commutativity-probe");
    }
    if was_on("cross_audit") {
        removed.push("--cross-audit");
    }
    removed
}

/// The record of the last pass of acceptance checks over a combined commit.
pub(crate) const FINAL_ACCEPTANCE: &str = "final-acceptance.tsv";

/// One task's result in [`FinalAcceptance`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AcceptanceResult {
    /// `passed`, `failed`, or `not_run`.
    pub result: String,
    /// The log file in the run directory, or `-`.
    pub log: String,
}

/// Which commit the acceptance checks last ran on together, and what each found.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FinalAcceptance {
    pub commit: String,
    /// By 1-based task number.
    pub results: std::collections::BTreeMap<usize, AcceptanceResult>,
}

/// Read `final-acceptance.tsv`. `None` when there is none or it is not exactly
/// what [`rerun_acceptance`] writes: a report must not cite a damaged record.
pub fn load_final_acceptance(run_dir: &Path) -> Option<FinalAcceptance> {
    let raw = fs::read_to_string(run_dir.join(FINAL_ACCEPTANCE)).ok()?;
    parse_final_acceptance(&raw)
}

fn parse_final_acceptance(raw: &str) -> Option<FinalAcceptance> {
    let mut lines = raw.strip_suffix('\n')?.split('\n');
    let commit = lines.next()?.strip_prefix("commit\t")?;
    if !matches!(commit.len(), 40 | 64) || !commit.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut record = FinalAcceptance {
        commit: commit.to_owned(),
        ..FinalAcceptance::default()
    };
    for line in lines {
        let mut fields = line.split('\t');
        let number: usize = fields.next()?.strip_prefix("agent-")?.parse().ok()?;
        let result = fields.next()?;
        let log = fields.next()?;
        let log_ok = log == "-"
            || log == format!("merge-accept-{number}.log")
            || log == format!("branch-accept-{number}.log");
        if fields.next().is_some() || !matches!(result, "passed" | "failed" | "not_run") || !log_ok
        {
            return None;
        }
        let previous = record.results.insert(
            number,
            AcceptanceResult {
                result: result.to_owned(),
                log: log.to_owned(),
            },
        );
        if previous.is_some() {
            return None;
        }
    }
    Some(record)
}

/// Whether each task of the run, in order, has an `accept:` command. A task
/// whose file was not recorded counts as having none.
pub fn tasks_with_acceptance(run_dir: &Path) -> io::Result<Vec<(String, bool)>> {
    let manifest = load_run_manifest(run_dir)?;
    Ok(manifest
        .tasks
        .iter()
        .enumerate()
        .map(|(i, path)| {
            let snapshot = user_task_snapshot_path(run_dir, i, Path::new(path));
            let accept = fs::read_to_string(snapshot)
                .ok()
                .and_then(|task| crate::dag::parse_task_file(&task, path).0.accept);
            (path.clone(), accept.is_some())
        })
        .collect())
}

use crate::json::{field, parse_json, JsonVal};
/// Older summaries omit some fields. When present, they must agree with
/// the manifest and the queue's final publication.
pub(crate) fn summary_matches(summary: &JsonVal, m: &RunManifest, run: &RunDisposition) -> bool {
    let Some(p) = &run.publication else {
        return false;
    };
    let matches = |key, expected: &str| {
        summary
            .get(key)
            .is_none_or(|s| s.as_str() == Some(expected))
    };
    summary.as_obj().is_some()
        && matches("branch", &m.branch)
        && matches("tip", &p.tip)
        && (run.verified_tip.is_empty() || matches("verified_tip", &run.verified_tip))
        && summary.get("publication").is_none_or(|saved| {
            field(saved, "status") == p.status
                && field(saved, "ref_name") == p.ref_name
                && field(saved, "tip") == p.tip
        })
}

pub(crate) fn saved_summary_matches(dir: &Path, m: &RunManifest, run: &RunDisposition) -> bool {
    let raw = match fs::read_to_string(dir.join("summary.json")) {
        Ok(s) => s,
        Err(e) => return e.kind() == io::ErrorKind::NotFound,
    };
    parse_json(&raw).is_ok_and(|summary| summary_matches(&summary, m, run))
}

#[cfg(test)]
mod tests {
    use super::{load_run_manifest, parse_final_acceptance, save_run_manifest, RunManifest};

    #[test]
    fn manifest_distinguishes_empty_runner_from_empty_arguments() {
        for args in [
            vec![],
            vec!["worker", "--prefix", "feature", "--mode", "edit"],
            vec!["worker", "--prefix", "", "--mode", "edit", ""],
        ] {
            let raw = format!(
                "repo\trepo\nbranch\twork\ntest\tgate\nrunner\t{}\n",
                args.join("\t")
            );
            let manifest = super::parse_manifest(std::path::Path::new("run"), &raw).unwrap();
            assert_eq!(manifest.runner, args);
        }
    }

    #[test]
    fn manifest_round_trips_runner_arguments() {
        let dir =
            std::env::temp_dir().join(format!("swarm-manifest-runner-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        for args in [
            vec![],
            vec![""],
            vec!["worker", "--prompt", "Review changes", r"\t"],
            vec!["worker", "--prompt", "Review\tchanges", r"\t", ""],
            vec![
                "worker",
                "first\r\nextra\teager_baseline\tfailed\n",
                "--quiet",
            ],
        ] {
            let manifest = RunManifest {
                repo: dir.clone(),
                branch: "work".into(),
                base: "abc123".into(),
                test: "gate".into(),
                runner: args.into_iter().map(str::to_owned).collect(),
                tasks: vec!["task.md".into()],
            };
            save_run_manifest(&dir, &manifest).unwrap();
            assert_eq!(load_run_manifest(&dir).unwrap(), manifest);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn manifest_preserves_shell_line_breaks_and_literal_escapes() {
        let dir = std::env::temp_dir().join(format!("swarm-manifest-gate-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        for test in [
            r"printf 'one\ntwo'",
            "printf 'one\\ntwo' # first check\n\n\tsecond_check\r\n",
            "first_check\nextra\teager_baseline\tfailed\nlast_check",
        ] {
            let manifest = RunManifest {
                repo: dir.clone(),
                branch: "integration/test".into(),
                base: "abc123".into(),
                test: test.into(),
                runner: vec!["worker".into()],
                tasks: vec!["task.md".into()],
            };
            save_run_manifest(&dir, &manifest).unwrap();
            assert_eq!(load_run_manifest(&dir).unwrap(), manifest);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn final_acceptance_logs_must_match_their_task_numbers() {
        let commit = "a".repeat(40);
        for stem in ["merge-accept", "branch-accept"] {
            let first = format!("commit\t{commit}\nagent-1\tpassed\t{stem}-1.log\n");
            let valid = format!("{first}agent-2\tpassed\t{stem}-2.log\n");
            assert_eq!(parse_final_acceptance(&valid).unwrap().results.len(), 2);

            for wrong_number in [1, 3] {
                let damaged = format!("{first}agent-2\tpassed\t{stem}-{wrong_number}.log\n");
                assert_eq!(parse_final_acceptance(&damaged), None);
            }
        }
    }

    #[test]
    fn final_acceptance_requires_unique_task_numbers() {
        let first = format!(
            "commit\t{}\nagent-1\tfailed\tmerge-accept-1.log\n",
            "a".repeat(40)
        );
        for result in ["passed", "failed"] {
            let duplicate = format!("{first}agent-1\t{result}\tmerge-accept-1.log\n");
            assert_eq!(parse_final_acceptance(&duplicate), None);
        }

        let distinct = format!("{first}agent-2\tpassed\tmerge-accept-2.log\n");
        let record = parse_final_acceptance(&distinct).unwrap();
        assert_eq!(record.results[&1].result, "failed");
        assert_eq!(record.results[&2].result, "passed");
    }
}
