//! An opt-in, branch-only goal. One immutable set of inputs and one lock span
//! the original queue, a partial resume, and at most one scoped correction.
//! Never reconstruct authority from a worker's output or a caller-supplied run.
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, Error};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use swarm_workspace::disk::{slot_is_locked, try_lock_slot};

use crate::config::{expand_swarm_path, SwarmConfig};
use crate::goal::{
    self,
    policy::{self, Policy},
};
use crate::json::{field, obj, string, strings};
use crate::json::{parse_json, JsonVal as J};
use crate::process::{gate_shell, git_command, read_git, spawn_in_group, wait_limited};
use crate::repository::checkout;
use crate::run_record::{
    load_resume_tasks, load_run_disposition, load_run_manifest, pending_tasks_for_resume,
    user_task_snapshot_path, verified_resume_base, write_atomic,
};
use crate::util::now_unix;
use crate::{run_registry, worker_git, ProtectMode, RunContext, RunOptions};

mod backlog;
pub mod challenge;
mod feedback;
mod suite;

const ATTEMPTS: [&str; 3] = ["run", "run-resume", "repair"];

fn read_json(path: &Path) -> io::Result<J> {
    let raw = swarm_workspace::nofollow::read_file_no_follow(path)?;
    parse_json(std::str::from_utf8(&raw).map_err(Error::other)?)
        .map_err(|e| Error::other(format!("{}: {e}", path.display())))
}

fn save(path: &Path, record: &J) -> io::Result<()> {
    write_atomic(path, record.to_json_string().as_bytes())
}

fn home() -> PathBuf {
    expand_swarm_path("~/.swarm/goals")
}

fn valid_id(id: &str) -> bool {
    id.strip_prefix("goal-")
        .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit() || b == b'-'))
}

/// Only a goal under this user's own state directory can be continued.
pub fn session_root(input: &Path) -> Option<PathBuf> {
    let home = home().canonicalize().ok()?;
    let path = if input.to_str().is_some_and(valid_id) && !input.exists() {
        home.join(input)
    } else {
        input.canonicalize().ok()?
    };
    let root = if path.parent() == Some(&home) {
        path
    } else if ATTEMPTS.contains(&path.file_name()?.to_str()?) {
        path.parent()?.to_owned()
    } else {
        return None;
    };
    (root.parent() == Some(&home)
        && valid_id(root.file_name()?.to_str()?)
        && !root.is_symlink()
        && root.is_dir())
    .then_some(root)
}

pub fn latest(root: &Path) -> PathBuf {
    ATTEMPTS
        .iter()
        .rev()
        .map(|n| root.join(n))
        .find(|p| p.exists() || p.with_extension("started").exists())
        .unwrap_or_else(|| root.join("run"))
}

use crate::goal_guard::{
    check_branch, config_hash, digest, target, Guard, Pins, Retry, Submission,
};

use crate::repository::in_checkout;

fn calibrated_assist(cfg: Option<&SwarmConfig>, repo: &Path) -> crate::assist::AssistSettings {
    let mut assist = crate::assist::AssistSettings::from_config(repo, cfg);
    // Scoped goal policies never allow workers to spawn unapproved tasks or
    // inject cross-worker notes.
    assist.max_spawn = 0;
    assist
}

fn apply_calibrated_config<'a>(
    mut opts: RunOptions<'a>,
    cfg: Option<SwarmConfig>,
    assist: &'a crate::assist::AssistSettings,
) -> RunOptions<'a> {
    let Some(cfg) = cfg else {
        return opts;
    };
    opts.gate_cache = true;
    opts.use_slots = true;
    opts.use_broker = true;
    opts.use_governor = true;
    opts.exclusive_gate = cfg.calibration.exclusive;
    opts.max_builds = Some(cfg.profile.max_concurrent_builds);
    opts.disk_floor_gb = Some(cfg.slots.disk_floor_gb);
    opts.preserve_tmpdir = cfg.profile.preserve_tmpdir;
    opts.assist = assist.options();
    opts.swarm_config = Some(cfg);
    // Preserve strict goal-session safety invariants: branch-only publication,
    // full gates, and serial integration so component salvage stays active.
    opts.publish_policy = None;
    opts.fast_test = None;
    opts.affected_tests = false;
    opts.train = false;
    opts.land = false;
    opts
}

fn gate_limit(cfg: &Option<SwarmConfig>, remaining: Duration) -> Duration {
    cfg.as_ref().map_or(remaining, |c| {
        remaining.min(Duration::from_secs(c.gate.timeout_s))
    })
}

fn remaining(expires: u64) -> io::Result<Duration> {
    let secs = expires.saturating_sub(now_unix());
    if secs == 0 || secs > 86400 {
        return Err(Error::other("goal time limit expired or clock changed"));
    }
    Ok(Duration::from_secs(secs))
}

struct Session {
    root: PathBuf,
    pins: Pins,
    policy: Policy,
    objective: String,
    base: String,
    test: String,
    runner: Vec<String>,
    jobs: usize,
    expires: u64,
    tasks: Vec<String>,
    hashes: Vec<String>,
    owners: Vec<Vec<String>>,
    components: Vec<Vec<Vec<String>>>,
    contract_wave: bool,
}

enum Correction<'a> {
    Single(&'a str),
    Mapped(backlog::Route),
}

// A saved allocation can only partition the policy. A missing or edited
// assignment must never turn a scoped resume into an unrestricted run.
fn load_owners(
    record: &J,
    paths: &[String],
    count: usize,
    contract_wave: bool,
) -> io::Result<Vec<Vec<String>>> {
    let bad = || Error::other("goal file assignments do not partition work_paths");
    if paths.is_empty() && record.get("task_paths").is_none() {
        return Ok(Vec::new());
    }
    let owners = record
        .get("task_paths")
        .and_then(J::as_arr)
        .ok_or_else(bad)?
        .iter()
        .map(|row| {
            row.as_arr()
                .ok_or_else(bad)?
                .iter()
                .map(|v| v.as_str().map(String::from).ok_or_else(bad))
                .collect::<io::Result<Vec<_>>>()
        })
        .collect::<io::Result<Vec<_>>>()?;
    if paths.is_empty() && owners.is_empty() {
        return Ok(owners);
    }
    if owners.len() != count || owners.iter().any(Vec::is_empty) {
        return Err(bad());
    }
    let mut assigned: Vec<_> = owners.iter().flatten().collect();
    let mut allowed: Vec<_> = paths.iter().collect();
    assigned.sort();
    allowed.sort();
    if assigned == allowed {
        return Ok(owners);
    }
    // When a Wave-0 contract task wraps a full Wave-1 partition, Wave 0 may
    // touch only a duplicate-free subset of `work_paths` while Wave 1 (`1..`)
    // remains an exact disjoint partition of `work_paths`.
    if contract_wave && owners.len() >= 3 {
        let allowed_set: BTreeSet<&String> = allowed.iter().copied().collect();
        let wave0_unique: BTreeSet<&String> = owners[0].iter().collect();
        let wave0_valid = wave0_unique.len() == owners[0].len()
            && wave0_unique.iter().all(|p| allowed_set.contains(p));
        let mut wave1_assigned: Vec<_> = owners[1..].iter().flatten().collect();
        wave1_assigned.sort();
        if wave0_valid && wave1_assigned == allowed {
            return Ok(owners);
        }
    }
    Err(bad())
}

impl Session {
    fn assign_route(&mut self, route: backlog::Route) -> Vec<goal::SlicedTask> {
        self.owners = route.owners;
        self.components = route.components;
        route.tasks
    }

    /// Pin exactly the task files that the next attempt will dispatch.
    fn pin_tasks(&mut self, dir: &Path, tasks: &[goal::SlicedTask]) -> io::Result<()> {
        let files = goal::write_sliced_tasks(dir, tasks)?;
        self.hashes = files
            .iter()
            .map(|p| digest(Path::new(p)))
            .collect::<io::Result<_>>()?;
        self.tasks = files;
        Ok(())
    }

    fn examples(&self) -> String {
        self.policy
            .checks
            .iter()
            .map(|c| {
                let kind = if c.preserve { "Preserve" } else { "Required" };
                let example = c
                    .example
                    .as_ref()
                    .map_or_else(String::new, |s| format!(" · {s}"));
                format!("- {kind} · {}{example}", c.name)
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn id(&self) -> &str {
        self.root.file_name().unwrap().to_str().unwrap()
    }

    fn branch(&self) -> String {
        format!("swarm/{}", self.id())
    }

    fn save(&self) -> io::Result<()> {
        let mut fields: BTreeMap<String, J> = [
            ("id", string(self.id())),
            ("repo", string(self.pins.repo.display())),
            ("policy", string(self.pins.policy.display())),
            ("policy_hash", string(&self.pins.policy_hash)),
            ("config_hash", string(&self.pins.config_hash)),
            ("target", string(&self.pins.target)),
            ("base", string(&self.base)),
            ("objective", string(&self.objective)),
            ("test", string(&self.test)),
            ("runner", strings(&self.runner)),
            ("expires", J::Num(self.expires as f64)),
            ("jobs", J::Num(self.jobs as f64)),
            ("tasks", strings(&self.tasks)),
            ("hashes", strings(&self.hashes)),
            ("task_paths", self.task_paths()),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect();
        if self.contract_wave {
            fields.insert("contract_wave".to_owned(), J::Bool(true));
        }
        save(&self.root.join("session.json"), &J::Obj(fields))
    }

    fn load(root: &Path) -> io::Result<Self> {
        Self::read(root, true).map(|(session, _)| session)
    }

    /// Load a session to report on it. Unlike [`Session::load`] this accepts
    /// a checkout that moved or a configuration that changed since the goal
    /// was pinned: those stop dispatch, not what was already recorded. The
    /// policy must still be unchanged.
    fn load_for_report(root: &Path) -> io::Result<(Self, Option<&'static str>)> {
        Self::read(root, false)
    }

    fn read(root: &Path, dispatch: bool) -> io::Result<(Self, Option<&'static str>)> {
        let path = root.join("session.json");
        let record = read_json(&path)?;
        let invalid = || Error::other(format!("invalid goal session {}", path.display()));
        let get = |key| {
            record
                .get(key)
                .and_then(J::as_str)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .ok_or_else(invalid)
        };
        let number = |key| record.get(key).and_then(J::as_u64).ok_or_else(invalid);
        let list = |key| {
            record
                .get(key)
                .and_then(J::as_arr)
                .ok_or_else(invalid)?
                .iter()
                .map(|v| v.as_str().map(String::from).ok_or_else(invalid))
                .collect::<io::Result<Vec<_>>>()
        };
        let pins = Pins {
            repo: get("repo")?.into(),
            policy: get("policy")?.into(),
            policy_hash: get("policy_hash")?,
            config_hash: get("config_hash")?,
            target: get("target")?,
        };
        let validate = || {
            if dispatch {
                pins.validate()
            } else {
                pins.validate_policy()
            }
        };
        validate()?;
        let (policy, retired) = policy::load_recorded(&pins.policy, &pins.repo, dispatch)?;
        validate()?;
        let tasks = list("tasks")?;
        let contract_wave = record
            .get("contract_wave")
            .and_then(J::as_bool)
            .unwrap_or(false);
        let mut session = Self {
            root: root.to_owned(),
            pins,
            policy,
            objective: get("objective")?,
            base: get("base")?,
            runner: list("runner")?,
            test: get("test")?,
            jobs: number("jobs")? as usize,
            expires: number("expires")?,
            tasks,
            owners: Vec::new(),
            components: Vec::new(),
            hashes: list("hashes")?,
            contract_wave,
        };
        if session.id() != get("id")?
            || session.tasks.is_empty()
            || session.tasks.len() != session.hashes.len()
            || session.runner.is_empty()
            || session.jobs == 0
            || (backlog::mapped(&session.policy)
                && match retired {
                    Some("collective") => session.jobs > session.tasks.len(),
                    Some("experiment") => session.jobs > session.tasks.len().max(2),
                    _ => session.jobs != session.tasks.len(),
                })
            || (!backlog::mapped(&session.policy) && session.jobs > 2)
            || (dispatch && session.base != checkout(&session.pins.repo)?.1)
        {
            return Err(invalid());
        }
        let mut paths = session.policy.work_paths.clone();
        if backlog::mapped(&session.policy) {
            let baseline =
                session.assess(&read_json(&root.join("goal-checks.json"))?, &session.base)?;
            if contract_wave
                || !baseline.errors.is_empty()
                || session
                    .policy
                    .checks
                    .iter()
                    .any(|c| c.preserve && baseline.failed.contains(&c.name))
            {
                return Err(invalid());
            }
            if !baseline.failed.is_empty() {
                paths = backlog::active(&session.policy, &baseline);
                let route = backlog::route(
                    &session.objective,
                    &session.policy,
                    &baseline,
                    session.tasks.len(),
                );
                session.owners = load_owners(&record, &paths, session.tasks.len(), false)?;
                // Old scouting could reorder whole groups. Check the partition
                // without running any retired planning or reviewer code.
                let mut expected = route.owners;
                let mut actual = session.owners.clone();
                if retired == Some("collective") {
                    expected.sort();
                    actual.sort();
                }
                if expected != actual {
                    return Err(Error::other(
                        "goal file assignments differ from the mapped checks",
                    ));
                }
                session.components = route.components;
                return Ok((session, retired));
            }
        }
        session.owners = load_owners(&record, &paths, session.tasks.len(), contract_wave)?;
        Ok((session, retired))
    }

    fn checks(&self, dir: &Path, commit: &str, baseline: bool) -> io::Result<J> {
        let ctx = RunContext::nested_check();
        let cfg = SwarmConfig::load_for_repo(&self.pins.repo)?;
        ctx.configure_checks(&self.pins.repo, &self.root, cfg.as_ref(), None)?;
        let mut results = Vec::new();
        let suite = self.policy.suite.as_deref();
        let width = if suite.is_some() {
            self.policy.checks.len()
        } else {
            1
        };
        for (i, checks) in self.policy.checks.chunks(width).enumerate() {
            let (name, command, log) = match suite {
                Some(command) => ("suite", command, "goal-suite.log".to_owned()),
                None => (
                    checks[0].name.as_str(),
                    checks[0]
                        .command
                        .as_deref()
                        .ok_or_else(|| Error::other("missing goal check command"))?,
                    format!("goal-check-{}.log", i + 1),
                ),
            };
            self.pins.validate()?;
            let temp_log = dir.join(format!("{log}.{}.tmp", std::process::id()));
            let outcomes = in_checkout(&self.pins.repo, dir, commit, |tree| {
                let output = File::options()
                    .write(true)
                    .create_new(true)
                    .open(&temp_log)?;
                let report = suite.map(|_| suite::capture(dir)).transpose()?;
                let mut cmd = gate_shell(&ctx, command, tree);
                cmd.stdin(Stdio::null())
                    .stdout(report.as_ref().unwrap_or(&output).try_clone()?)
                    .stderr(output);
                let limit = gate_limit(&cfg, remaining(self.expires)?);
                let mut child = spawn_in_group(&mut cmd)?;
                let status = wait_limited(&mut child, Some(limit), &ctx)?;
                fs::rename(&temp_log, dir.join(&log))?;
                if ctx.stopped() {
                    return Err(Error::other(format!("interrupted goal check {}", name)));
                }
                if read_git(tree, &["rev-parse", "HEAD"])? != commit
                    || !read_git(tree, &["status", "--porcelain", "--untracked-files=no"])?
                        .is_empty()
                {
                    return Err(Error::other(format!(
                        "goal check {} changed the candidate",
                        name
                    )));
                }
                let code = status.and_then(|s| s.code());
                if let Some(report) = report {
                    return Ok(
                        suite::outcomes(report, code, checks).unwrap_or_else(|error| {
                            eprintln!("swarm: goal suite error: {error}");
                            vec![("error", None); checks.len()]
                        }),
                    );
                }
                Ok(vec![(
                    match code {
                        Some(0) => "passed",
                        Some(1) => "failed",
                        _ => "error",
                    },
                    None,
                )])
            })?;
            for (offset, (check, (outcome, detail))) in checks.iter().zip(outcomes).enumerate() {
                let check_index = i * width + offset;
                if check.feedback && outcome == "failed" {
                    if let Some(detail) = detail {
                        let detail_log = dir.join(format!("goal-check-{}.log", check_index + 1));
                        write_atomic(&detail_log, detail.as_bytes())?;
                    }
                }
                eprintln!(
                    "swarm: {} check {} {outcome} at {commit} ({})",
                    if baseline { "baseline" } else { "goal" },
                    check.name,
                    dir.join(&log).display()
                );
                results.push(obj([
                    ("name", string(&check.name)),
                    ("preserve", J::Bool(check.preserve)),
                    ("status", string(outcome)),
                    ("log", string(&log)),
                ]));
            }
        }
        self.pins.validate()?;
        let record = obj([
            ("commit", string(commit)),
            ("policy_hash", string(&self.pins.policy_hash)),
            ("checks", J::Arr(results)),
        ]);
        save(&dir.join("goal-checks.json"), &record)?;
        Ok(record)
    }

    fn task_paths(&self) -> J {
        J::Arr(self.owners.iter().map(|paths| strings(paths)).collect())
    }

    fn retries(&self) -> io::Result<Vec<Retry>> {
        if self.owners.is_empty() {
            return Ok(Vec::new());
        }
        let previous = self.root.join("run");
        let results = load_run_disposition(&previous)?;
        Ok((0..self.tasks.len())
            .map(|index| {
                let id = format!("agent-{}", index + 1);
                let row = results.rows.get(&id);
                let outcome = row.map_or("", |r| r.outcome.as_str());
                let mut hint = feedback::for_retry(&previous, index, outcome);
                let saved = match outcome {
                    "interrupted" => Some(Submission::Interrupted),
                    "tests_failed" => {
                        hint.insert_str(0, "The previous patch failed its gate. Check for restored edits in your files and correct them in place. If absent, implement from the verified base.\n");
                        row.map(|r| Submission::Failed(r.commit.clone()))
                    }
                    _ => None,
                };
                Retry {
                    saved: saved.map(|kind| (previous.join("objects.git"), kind)),
                    hint,
                }
            })
            .collect())
    }

    fn validate_attempt(&self, dir: &Path) -> io::Result<String> {
        let tip = self.recorded_attempt(dir, true)?;
        check_branch(
            &self.pins.repo,
            &format!("refs/heads/{}", self.branch()),
            Some(&tip),
        )?;
        Ok(tip)
    }

    /// The verified tip the records of the attempt in `dir` agree on. With
    /// `dispatch` the pinned target and configuration must be unchanged too.
    fn recorded_attempt(&self, dir: &Path, dispatch: bool) -> io::Result<String> {
        if dispatch {
            self.pins.validate()?;
        } else {
            self.pins.validate_policy()?;
        }
        if !dir.is_dir() || dir.is_symlink() || !dir.with_extension("started").is_dir() {
            return Err(Error::other(format!(
                "missing or redirected goal attempt {}, inspect before continuing",
                dir.display()
            )));
        }
        let m = load_run_manifest(dir)?;
        let run = load_run_disposition(dir)?;
        if m.repo != self.pins.repo
            || m.branch != self.branch()
            || m.test != self.test
            || !m.runner.is_empty()
            || m.base != run.base
            || (dir != self.root.join("repair") && m.tasks != self.tasks)
            || (dir == self.root.join("run") && m.base != self.base)
        {
            return Err(Error::other(format!(
                "goal attempt {} differs from the pinned inputs",
                dir.display()
            )));
        }
        let tip = verified_resume_base(dir, &m)?;
        let branch = format!("refs/heads/{}", self.branch());
        if !dir.join("summary.json").is_file()
            || !crate::run_record::saved_summary_matches(dir, &m, &run)
            || !run
                .publication
                .is_some_and(|p| p.status == "published" && p.ref_name == branch && p.tip == tip)
            || run.verified_tip != tip
            || read_git(
                &self.pins.repo,
                &["merge-base", "--is-ancestor", &self.base, &tip],
            )
            .is_err()
        {
            return Err(Error::other(format!(
                "inconsistent or interrupted goal attempt {}, inspect before continuing",
                dir.display()
            )));
        }
        Ok(tip)
    }

    /// For a report: what happened around the goal since `tip` was recorded
    /// that rules out further dispatch but not the recorded result. A review
    /// does all of these: it checks the branch out, merges it, deletes it, or
    /// commits to the target. `Err` if the branch no longer names `tip`,
    /// since then the evidence is about another commit than the branch holds.
    fn drift(&self, tip: &str) -> io::Result<Option<String>> {
        let repo = &self.pins.repo;
        let branch = format!("refs/heads/{}", self.branch());
        let observed = read_git(repo, &["show-ref", "--hash", "--verify", &branch]).ok();
        if observed.as_deref().is_some_and(|sha| sha != tip)
            || git_command(repo)
                .args(["symbolic-ref", "-q", &branch])
                .output()?
                .status
                .success()
        {
            return Err(Error::other(format!(
                "goal branch {branch} no longer names the checked commit {tip}"
            )));
        }
        if let Some(moved) = self.pins.moved() {
            return Ok(Some(moved));
        }
        if observed.is_none() {
            return Ok(Some(format!("goal branch {branch} was deleted")));
        }
        let worktrees = read_git(repo, &["worktree", "list", "--porcelain"])?;
        Ok(
            (!crate::publish::parse_worktree_porcelain(&worktrees, &branch).is_empty())
                .then(|| format!("goal branch {branch} is checked out")),
        )
    }

    fn assess(&self, record: &J, tip: &str) -> io::Result<Assessment> {
        let bad = || Error::other("missing or inconsistent goal check evidence");
        let checks = record.get("checks").and_then(J::as_arr).ok_or_else(bad)?;
        if field(record, "commit") != tip
            || field(record, "policy_hash") != self.pins.policy_hash
            || checks.len() != self.policy.checks.len()
        {
            return Err(bad());
        }
        let mut result = Assessment::default();
        for (v, c) in checks.iter().zip(&self.policy.checks) {
            if field(v, "name") != c.name
                || v.get("preserve").and_then(J::as_bool) != Some(c.preserve)
            {
                return Err(bad());
            }
            match field(v, "status") {
                "passed" => result.passed.push(c.name.clone()),
                "failed" => result.failed.push(c.name.clone()),
                "error" => result.errors.push(c.name.clone()),
                _ => return Err(bad()),
            }
        }
        Ok(result)
    }

    // On the last attempt a test failure or conflict can leave a useful
    // verified prefix. Only a failing policy check on that exact prefix can
    // spend the existing correction. An incomplete task never counts as done.
    fn repairable_failures<'a>(
        &self,
        dir: &Path,
        run: &'a crate::run_record::RunDisposition,
        completed: &[bool],
    ) -> Option<Vec<(usize, &'a str)>> {
        if dir != self.root.join("run-resume") || completed.len() != self.owners.len() {
            return None;
        }
        let mut failures = Vec::new();
        for (index, _) in completed.iter().enumerate().filter(|(_, done)| !**done) {
            let id = format!("agent-{}", index + 1);
            let outcome = &run.rows.get(&id)?.outcome;
            if !matches!(outcome.as_str(), "tests_failed" | "conflict")
                || !self.owners[index]
                    .iter()
                    .all(|p| self.policy.repair_paths.contains(p))
            {
                return None;
            }
            failures.push((index, outcome.as_str()));
        }
        (!failures.is_empty()).then_some(failures)
    }
}

#[derive(Default)]
struct Assessment {
    passed: Vec<String>,
    failed: Vec<String>,
    errors: Vec<String>,
}

impl Assessment {
    fn verdict(&self) -> &'static str {
        if !self.errors.is_empty() {
            "unverified"
        } else if self.failed.is_empty() {
            "verified"
        } else {
            "failed"
        }
    }
}

pub struct Request<'a> {
    pub repo: &'a Path,
    pub objective: &'a str,
    pub policy: &'a Path,
    pub runner: &'a [String],
    pub test: &'a str,
    pub jobs: usize,
    /// A scoped goal needs no planner unless the caller asks for a split.
    pub max_tasks: Option<usize>,
    pub out_dir: Option<&'a Path>,
    pub json: bool,
}

/// Extra v0.3 routing and decomposition options for [`start_with_options`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GoalSessionOptions {
    /// Use zero-token static structural routing on scoped goals instead of
    /// calling the planner LLM.
    pub auto_route: bool,
    /// Prepend a Wave-0 `contract` stub task before parallel Wave-1 tasks.
    pub contract_first: bool,
}

fn append_contract_scope(task: &mut goal::SlicedTask, files: &[String]) {
    task.model = None;
    task.prompt.push_str("\n\nEdit scope (exact files):\n");
    for path in files {
        task.prompt.push_str("- ");
        task.prompt.push_str(path);
        task.prompt.push('\n');
    }
}

mod execute;
mod improve;
pub use execute::{resume, start, start_with_options};
pub use improve::{improve, improve_with_report, ImprovementOptions};

/// Resolve a short session ID or earlier attempt without trusting paths in its manifest.
pub fn resolve(input: &Path) -> PathBuf {
    session_root(input).map_or_else(|| input.to_owned(), |root| latest(&root))
}

/// A read-only projection for both the CLI and MCP. Never expose commands or runner arguments.
pub fn handoff(input: &Path) -> Option<J> {
    let root = session_root(input)?;
    let dir = latest(&root);
    let read = || -> io::Result<J> {
        let (session, retired) = Session::load_for_report(&root)?;
        let tip = session.recorded_attempt(&dir, false)?;
        let drift = session.drift(&tip)?;
        let manifest = load_run_manifest(&dir)?;
        let pending = pending_tasks_for_resume(&dir, &manifest)?;
        let pending: Vec<String> = pending
            .iter()
            .filter_map(|p| Path::new(p).file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .collect();
        let disposition = load_run_disposition(&dir)?;
        let blocked = disposition.rows.values().find(|r| {
            matches!(
                r.outcome.as_str(),
                "protected" | "integration_error" | "quarantined"
            )
        });
        let proof = dir.join("goal-checks.json");
        let partial = !pending.is_empty()
            && dir == root.join("run-resume")
            && session
                .repairable_failures(
                    &dir,
                    &disposition,
                    &load_resume_tasks(&dir, &manifest)?.completed,
                )
                .is_some();
        let assessment = if proof.try_exists()? && (pending.is_empty() || partial) {
            Some(session.assess(&read_json(&proof)?, &tip)?)
        } else {
            None
        };
        let verdict = if pending.is_empty() {
            assessment
                .as_ref()
                .map_or("unverified", Assessment::verdict)
        } else {
            "unverified"
        };
        let seconds = session.expires.saturating_sub(now_unix());
        let repairs = usize::from(
            retired.is_none()
                && !session.policy.repair_paths.is_empty()
                && !root.join("repair.started").exists()
                && !root.join("repair").exists()
                && seconds > 0
                && blocked.is_none()
                && drift.is_none()
                && verdict != "verified"
                && (pending.is_empty() || dir == root.join("run") || partial)
                && (!partial || assessment.as_ref().is_none_or(|a| !a.failed.is_empty()))
                && assessment.as_ref().is_none_or(|a| a.errors.is_empty()),
        );
        let next = if slot_is_locked(&root) {
            "wait"
        } else if verdict == "verified" {
            "review_branch"
        } else if retired.is_some() || seconds == 0 || blocked.is_some() || drift.is_some() {
            "stop"
        } else if !pending.is_empty() {
            if dir == root.join("run") {
                "resume_pending"
            } else if partial && repairs > 0 {
                if assessment.is_some() {
                    "repair"
                } else {
                    "verify"
                }
            } else {
                "stop"
            }
        } else if assessment.is_none() {
            "verify"
        } else if verdict == "failed" && repairs > 0 {
            "repair"
        } else {
            "stop"
        };
        // A verified result stays verified after its review began. Say what
        // moved, because a resume would now refuse.
        let reason = if let (Some(moved), "review_branch") = (&drift, next) {
            format!("Verified at {tip}. Since then: {moved}")
        } else if next != "stop" {
            String::new()
        } else if let Some(key) = retired {
            format!("{key} is read-only. Complete this session with Swarmspace 0.3.0.")
        } else if let Some(moved) = &drift {
            moved.clone()
        } else if seconds == 0 {
            "Goal time limit expired".to_owned()
        } else if let Some(row) = blocked {
            format!(
                "{} · {} {}. Review {}",
                row.agent,
                row.outcome,
                row.detail,
                dir.display()
            )
        } else if !pending.is_empty() {
            "No further task retries authorized".to_owned()
        } else if verdict == "failed" {
            "Combined check failed and no further repair is authorized".to_owned()
        } else {
            "A check could not run successfully. Review the goal check logs".to_owned()
        };
        let checks = session
            .policy
            .checks
            .iter()
            .map(|c| {
                let status = match &assessment {
                    Some(a) if a.passed.contains(&c.name) => "passed",
                    Some(a) if a.failed.contains(&c.name) => "failed",
                    Some(_) => "error",
                    None => "pending",
                };
                obj([
                    ("name", string(&c.name)),
                    ("example", c.example.as_deref().map_or(J::Null, string)),
                    ("preserve", J::Bool(c.preserve)),
                    ("status", string(status)),
                ])
            })
            .collect();
        let mut handoff = obj([
            ("id", string(session.id())),
            ("objective", string(&session.objective)),
            ("run_dir", string(dir.display())),
            ("base", string(&session.base)),
            ("candidate", string(&tip)),
            ("branch", string(session.branch())),
            ("goal_verdict", string(verdict)),
            ("checks", J::Arr(checks)),
            ("pending", strings(&pending)),
            ("jobs", J::Num(session.jobs as f64)),
            ("task_paths", session.task_paths()),
            ("repair_paths", strings(&session.policy.repair_paths)),
            ("previous_candidate", string(&manifest.base)),
            (
                "resumes_remaining",
                J::Num(
                    if retired.is_none()
                        && dir == root.join("run")
                        && !pending.is_empty()
                        && blocked.is_none()
                        && drift.is_none()
                        && seconds > 0
                    {
                        1.0
                    } else {
                        0.0
                    },
                ),
            ),
            ("seconds_remaining", J::Num(seconds as f64)),
            ("repairs_remaining", J::Num(repairs as f64)),
            ("next_action", string(next)),
            ("reason", string(reason)),
            ("evidence", string(proof.display())),
            ("policy_sha256", string(&session.pins.policy_hash)),
        ]);
        if retired == Some("experiment") {
            let evidence = dir.join("experiments.json");
            if let J::Obj(fields) = &mut handoff {
                fields.insert(
                    "experiment_evidence".into(),
                    if evidence.is_file() {
                        string(evidence.display())
                    } else {
                        J::Null
                    },
                );
            }
        }
        Ok(handoff)
    };
    Some(read().unwrap_or_else(|e| {
        obj([
            (
                "next_action",
                string(if slot_is_locked(&root) {
                    "wait"
                } else {
                    "stop"
                }),
            ),
            ("id", string(root.file_name().unwrap().to_string_lossy())),
            ("goal_verdict", string("unverified")),
            ("reason", string(e)),
            ("run_dir", string(dir.display())),
        ])
    }))
}

pub(crate) fn verdict(input: &Path, h: &J) -> &'static str {
    if input.canonicalize().ok().as_deref() != Some(Path::new(field(h, "run_dir"))) {
        return "unverified";
    }
    match field(h, "goal_verdict") {
        "verified" => "verified",
        "failed" => "failed",
        _ => "unverified",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calibrated_run_options_keep_defaults_when_config_is_absent() {
        let repo = Path::new("/tmp/repo");
        let assist = calibrated_assist(None, repo);
        let opts = apply_calibrated_config(RunOptions::default(), None, &assist);
        assert!(!opts.use_slots);
        assert!(!opts.use_broker);
        assert!(!opts.use_governor);
        assert!(!opts.gate_cache);
        assert!(!opts.train);
        assert!(opts.publish_policy.is_none());
        assert!(opts.fast_test.is_none());
        assert!(opts.swarm_config.is_none());
    }

    #[test]
    fn calibrated_run_options_apply_swarm_toml_while_preserving_goal_guards() {
        let repo = Path::new("/tmp/repo");
        let mut cfg = SwarmConfig::from_toml_str("").unwrap();
        cfg.calibration.exclusive = true;
        cfg.profile.max_concurrent_builds = 4;
        cfg.profile.preserve_tmpdir = true;
        cfg.slots.disk_floor_gb = 3.5;
        cfg.gate.check_cmd = Some("cargo check -q".into());
        cfg.gate.flake_retries = 2;
        cfg.worker.max_spawn = 5;

        let assist = calibrated_assist(Some(&cfg), repo);
        let opts = apply_calibrated_config(RunOptions::default(), Some(cfg), &assist);
        assert!(opts.use_slots);
        assert!(opts.use_broker);
        assert!(opts.use_governor);
        assert!(opts.gate_cache);
        assert!(opts.exclusive_gate);
        assert_eq!(opts.max_builds, Some(4));
        assert_eq!(opts.disk_floor_gb, Some(3.5));
        assert!(opts.preserve_tmpdir);
        assert!(opts.swarm_config.is_some());
        assert_eq!(opts.assist.check_cmd, Some("cargo check -q"));
        assert_eq!(opts.assist.flake_retries, 2);
        assert!(!opts.assist.shared_notes());
        assert_eq!(opts.assist.max_spawn, 0);
        // Goal-session safety invariants stay disabled.
        assert!(opts.publish_policy.is_none());
        assert!(opts.fast_test.is_none());
        assert!(!opts.affected_tests);
        assert!(!opts.train);
        assert!(!opts.land);
    }
}
