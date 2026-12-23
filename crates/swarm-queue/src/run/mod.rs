//! Core integration-queue runtime: worker execution, serial/self-land
//! integration, isolated object store, and repair orchestration.

mod config;
pub(crate) mod context;
mod gate;
mod integrate;
mod integrity;
mod messaging;
mod plan;
mod preflight;
mod report;
mod scheduler;
mod state;
mod submission;
mod train_loop;
mod worker;
mod workspace;

pub use config::{Run, RunOptions};
pub use swarm_coord::BuildPriority;

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, RwLock};
use std::thread;
use std::time::{Duration, Instant};

use swarm_coord::{GovernorConfig, ResourceGovernor, RunPolicy, SelfCheckPolicy, GIB};

use crate::assist::{AssistOptions, AssistRuntime};
#[cfg(unix)]
use crate::broker::{
    default_socket_path, BrokerClient, BrokerHandle, BrokerServer, BrokerServerConfig,
    DEFAULT_IDLE_EXIT_SECS,
};
use crate::config::repo_id_for;
use crate::dag::{self, TaskDag, TaskMeta};
use crate::delegated::{DelegatedGateConfig, DEFAULT_ALWAYS_FULL};
use crate::events::EventLog;
use crate::gate_cache::{default_persistent_cache_dir, GateCache};
use crate::gate_pool::WarmCheckpointManager;
use crate::intent::extract_task_summary;
use crate::lifecycle::{
    load_manifest_extra, save_manifest_extra, save_requeued_dependency, save_run_flags,
    save_run_manifest, save_spawned_task, spawned_task_path, user_task_snapshot_path,
    verified_resume_base, ResumeTasks, RunManifest, SpawnedTask,
};
use crate::process::{git, git_command, RunContext};
use crate::telemetry::sample_host;
use crate::trunk::{resolve_trunk_tip, TrunkSyncConfig};

use self::config::{Budget, SlotEnv};
use self::gate::{test, AcceptSel, Gate, GateBroker, GateTelemetry, GateTier};
use self::report::{finalize_and_publish, record};
use self::scheduler::{run_event_loop, write_task_names};
use self::state::{RunMetrics, RunPaths, RunState};
use self::worker::DynamicSlots;
use self::workspace::{
    build_slot_pool, expand_slot_cache_env, publish_tip, reset, run_directory, save_commit_style,
    Integration,
};

/// Run a suite of tasks using the legacy `Run` struct. Returns true when every
/// task lands or has no changes.
pub fn run(options: Run<'_>) -> io::Result<bool> {
    run_with_options(RunOptions::from(options))
}

/// Run a suite of tasks with full `RunOptions` (including `UnionMode`).
pub fn run_with_options(options: RunOptions<'_>) -> io::Result<bool> {
    let ctx = RunContext::new(!options.cold_gate, true);
    run_with_context(options, &ctx)
}

/// Run a suite of tasks using a caller-supplied `RunContext` (enables isolated,
/// re-entrant multi-run execution and in-process testing).
pub fn run_with_context(options: RunOptions<'_>, ctx: &RunContext) -> io::Result<bool> {
    run_with_start(options, ctx, None)
}

/// Checks the repository, branch name and run directory of a new run before
/// anything is registered or created, and names the one that is wrong.
pub fn check_run_request(repo: &Path, branch: &str, directory: &Path) -> io::Result<()> {
    let meta = fs::metadata(repo).map_err(|error| {
        io::Error::new(
            error.kind(),
            format!("repository {}: {error}", repo.display()),
        )
    })?;
    if !meta.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("repository {} is not a directory", repo.display()),
        ));
    }
    let valid_branch = !branch.is_empty()
        && git_command(repo)
            .args(["check-ref-format", &format!("refs/heads/{branch}")])
            .output()?
            .status
            .success();
    if !valid_branch {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("<branch> '{branch}' is not a valid branch name"),
        ));
    }
    let parent = directory
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::metadata(parent).map_err(|error| {
        io::Error::new(
            error.kind(),
            format!("run directory parent {}: {error}", parent.display()),
        )
    })?;
    match fs::metadata(directory) {
        Ok(meta) if meta.is_dir() => Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("run directory {} already exists", directory.display()),
        )),
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!(
                "run directory {} exists and is not a directory",
                directory.display()
            ),
        )),
        Err(_) => check_repository_has_commit(repo),
    }
}

pub use crate::repository::check_repository_has_commit;

/// The warning for a run whose target branch already exists somewhere other
/// than the commit the workers start from: an earlier run's integration
/// branch, most often. The run is still valid (its commits are replayed onto
/// the branch), but work the branch already has is done a second time.
fn existing_target_warning(branch: &str, target_tip: &str, base: &str) -> Option<String> {
    if target_tip.is_empty() || target_tip == base {
        return None;
    }
    let short = |sha: &str| sha.get(..12).unwrap_or(sha).to_owned();
    Some(format!(
        "branch {branch} already exists at {}, which is not the starting commit {} (HEAD). Workers start from HEAD, and what they land is replayed onto {branch} when the run publishes: work that {branch} already has is done again and adds no commit. For a separate result use a new branch name; to build on {branch}, check it out first.",
        short(target_tip),
        short(base)
    ))
}

pub(crate) use crate::repository::absolute_runner_program;

/// Checks that a runner's program can be found, before any gate time is
/// spent. Only the program itself is checked: with `env VAR=1 agent` that is
/// `env`. `search_path` is the `PATH` the runner will be looked up on, or
/// `None` when it is not known here.
fn check_runner_program(
    program: &str,
    repo: &Path,
    search_path: Option<&std::ffi::OsStr>,
) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    if program.is_empty() {
        return Err("the runner command is empty".to_owned());
    }
    let path = Path::new(program);
    if program.contains('/') {
        // A relative path that is not in the invoking directory may still be
        // a script committed to the repository: it is found in the checkout.
        if path.is_file() {
            // A file here is the one that is started. The copy in a worker
            // checkout gets its mode from the commit, so only this one is
            // checked for the execute bit.
            let executable =
                fs::metadata(path).is_ok_and(|meta| meta.permissions().mode() & 0o111 != 0);
            return if executable {
                Ok(())
            } else {
                Err(format!(
                    "runner {program} is not executable; run `chmod +x {program}` or start it through its interpreter (for example `-- sh {program}`)"
                ))
            };
        }
        if path.is_relative() && repo.join(path).is_file() {
            return Ok(());
        }
        return Err(if path.is_absolute() {
            format!("runner {program} does not exist")
        } else {
            format!(
                "runner {program} does not exist in the current directory or in {}",
                repo.display()
            )
        });
    }
    let Some(search_path) = search_path else {
        return Ok(());
    };
    let mut certain = true;
    for dir in std::env::split_paths(search_path) {
        if !dir.is_absolute() {
            // Resolved against the worker checkout, which does not exist yet.
            certain = false;
            continue;
        }
        let executable = fs::metadata(dir.join(program))
            .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0);
        if executable {
            return Ok(());
        }
    }
    if certain {
        Err(format!("runner '{program}' was not found on PATH"))
    } else {
        Ok(())
    }
}

/// The toolchain part of the gate cache key. The value in `swarm.toml` was
/// detected when the repository was calibrated; a compiler or runtime upgrade
/// since then must not be answered with a verdict from the old one. The
/// stored value is kept when the tool cannot be run now.
fn live_toolchain_fingerprint(
    stored: &str,
    ecosystem: &str,
    detect: impl Fn(&str) -> String,
) -> String {
    if ecosystem.is_empty() {
        return stored.to_owned();
    }
    let live = detect(ecosystem);
    if live == stored || live.ends_with("-unknown") {
        return stored.to_owned();
    }
    if !stored.is_empty() {
        eprintln!(
            "swarm: note: the toolchain is now '{live}', but swarm.toml records '{stored}' (`[repo] toolchain_fingerprint`). Cached gate verdicts from the recorded toolchain are not reused; run `swarm calibrate` again to update the file."
        );
    }
    live
}

/// The last `max_lines` lines found in the final `max_bytes` of a log.
fn log_tail(path: &Path, max_bytes: u64, max_lines: usize) -> String {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut file) = File::open(path) else {
        return String::new();
    };
    let len = file.metadata().map_or(0, |meta| meta.len());
    let truncated = len > max_bytes;
    if file
        .seek(SeekFrom::Start(len.saturating_sub(max_bytes)))
        .is_err()
    {
        return String::new();
    }
    let mut bytes = Vec::new();
    if file.take(max_bytes).read_to_end(&mut bytes).is_err() {
        return String::new();
    }
    let text = String::from_utf8_lossy(&bytes);
    let mut lines: Vec<&str> = text.lines().collect();
    if truncated && lines.len() > 1 {
        // The first line may start in the middle.
        lines.remove(0);
    }
    let skip = lines.len().saturating_sub(max_lines);
    lines[skip..].join("\n")
}

/// The error for a test command that fails on the starting commit.
fn baseline_failure_message(
    test_command: &str,
    base: &str,
    exit_code: Option<i32>,
    timeout: Option<Duration>,
    directory: &Path,
    eager: bool,
) -> String {
    let log = directory.join("base.log");
    let how = match (exit_code, timeout) {
        (Some(code), _) => format!("exit {code}"),
        (None, Some(limit)) => {
            format!("stopped by a signal or by the {}s timeout", limit.as_secs())
        }
        (None, None) => "stopped by a signal".to_owned(),
    };
    let short = base.get(..12).unwrap_or(base);
    let timing = if eager {
        ". Eager workers were stopped and nothing was published"
    } else {
        " before any task ran"
    };
    let mut message = format!(
        "baseline failed: the test command '{test_command}' failed on the starting commit {short} ({how}){timing}. It runs in a clean checkout of that commit, without ignored or untracked files such as node_modules or .venv, so the command must install what it needs (for example 'npm ci && npm test'). Full log: {}. Remove {} or choose a new run directory before retrying.",
        log.display(),
        directory.display()
    );
    let tail = log_tail(&log, 8 * 1024, 20);
    if !tail.is_empty() {
        message.push_str("\nLast lines of the log:\n");
        message.push_str(&tail);
    }
    message
}

/// Retry the unfinished tasks at the original run's verified integration commit.
pub fn resume_with_options(
    options: RunOptions<'_>,
    run_dir: &Path,
    manifest: &RunManifest,
    tasks: &ResumeTasks,
) -> io::Result<bool> {
    let ctx = RunContext::new(!options.cold_gate, true);
    resume_with_context(options, run_dir, manifest, tasks, &ctx)
}

/// Resume a run with a caller-supplied context, including its plan coordinator.
pub fn resume_with_context(
    mut options: RunOptions<'_>,
    run_dir: &Path,
    manifest: &RunManifest,
    tasks: &ResumeTasks,
    ctx: &RunContext,
) -> io::Result<bool> {
    let directory = run_dir.canonicalize()?;
    let saved = crate::lifecycle::load_resume_flags(run_dir)?;
    let saved_assist = saved.as_ref().and_then(|flags| flags.assist.as_ref());
    let worker_adaptive = saved_assist
        .is_some_and(|assist| assist.collaboration == crate::assist::Collaboration::Adaptive);
    let adaptive =
        worker_adaptive || ctx.plan_coordinator.is_some() || !tasks.plan.changes.is_empty();
    let _source_activity = if adaptive {
        Some(
            crate::activity::acquire(&directory, "queue").map_err(|error| {
                io::Error::new(
                    error.kind(),
                    format!("cannot resume {}: {error}", directory.display()),
                )
            })?,
        )
    } else {
        None
    };
    let refreshed = adaptive
        .then(|| crate::lifecycle::load_resume_tasks(&directory, manifest))
        .transpose()?;
    let tasks = refreshed.as_ref().unwrap_or(tasks);
    if !tasks.has_pending() {
        return Ok(true);
    }
    if adaptive {
        for index in 0..tasks.paths.len() {
            for agent in [
                format!("agent-{}", index + 1),
                format!("agent-{}-rescue", index + 1),
            ] {
                if crate::control::read_worker_pid(&directory.join(&agent)).is_some() {
                    crate::control::kill_worker(&directory, &agent)?;
                }
            }
        }
        if let Some(flags) = &saved {
            if let Some(jobs) = flags.jobs {
                options.jobs = Some(options.jobs.map_or(jobs, |current| jobs.min(current)));
            }
            if let Some(seconds) = flags.timeout_s {
                let limit = Duration::from_secs(seconds);
                options.timeout = Some(options.timeout.map_or(limit, |current| limit.min(current)));
            }
            if let Some(cap) = flags.max_cost_usd {
                options.max_cost_usd =
                    Some(options.max_cost_usd.map_or(cap, |current| cap.min(current)));
            }
            if let Some(assist) = saved_assist {
                options.assist.max_spawn = if worker_adaptive {
                    assist.max_spawn
                } else {
                    options.assist.max_spawn.min(assist.max_spawn)
                };
            }
        }
    }
    let mail = crate::lifecycle::ResumeMail::load(&directory, tasks.paths.len())?;
    let start = ResumeStart {
        base: verified_resume_base(run_dir, manifest)?,
        trunk_base: load_manifest_extra(run_dir, "trunk_base")
            .unwrap_or_else(|| manifest.base.clone()),
        directory,
        tasks,
        mail,
    };
    let options = RunOptions {
        tasks: &tasks.paths[..tasks.paths.len() - tasks.spawned.len()],
        assist: AssistOptions {
            collaboration: if worker_adaptive {
                crate::assist::Collaboration::Adaptive
            } else if start.mail.is_some() {
                crate::assist::Collaboration::Messages
            } else {
                crate::assist::Collaboration::Off
            },
            plan_reviewer: saved_assist.and_then(|assist| assist.plan_reviewer.as_deref()),
            ..options.assist
        },
        ..options
    };
    run_with_start(options, ctx, Some(start))
}

struct ResumeStart<'a> {
    base: String,
    trunk_base: String,
    directory: PathBuf,
    tasks: &'a ResumeTasks,
    mail: Option<crate::lifecycle::ResumeMail>,
}

fn run_with_start(
    options: RunOptions<'_>,
    ctx: &RunContext,
    resume: Option<ResumeStart<'_>>,
) -> io::Result<bool> {
    if options.assist.collaboration == crate::assist::Collaboration::Adaptive {
        crate::assist::validate_adaptive_flags(options.land).map_err(io::Error::other)?;
        if ctx.goal.is_some() || ctx.pilot.is_some() {
            return Err(io::Error::other(
                "--collaboration adaptive requires a local run or ordinary goal --execute",
            ));
        }
    }
    let directory = options.directory;
    ctx.set_gate_wrapper(options.effective_gate_wrapper());
    let pricing = crate::cost::PricingTable::from_config(options.swarm_config.as_ref());
    let budget = Budget::with_pricing(options.max_cost_usd, directory, pricing);
    thread::scope(|scope| {
        // Dropping the only sender wakes the monitor before scope joins it,
        // including on an early return or panic.
        let (_running, finished) = mpsc::channel::<()>();
        let budget = &budget;
        // Always running: a task's `budget_usd` is only known once the task
        // files are read. With no cap in force a check costs nothing, and
        // with one it reads only what the logs gained since the last check.
        scope.spawn(move || {
            while finished.try_recv() == Err(mpsc::TryRecvError::Empty) {
                // The tip file appears once the run directory is ours and
                // before any worker can spend.
                if budget.active() && directory.join("tip").exists() {
                    budget.check(ctx);
                }
                if finished.recv_timeout(Duration::from_millis(250))
                    != Err(mpsc::RecvTimeoutError::Timeout)
                {
                    break;
                }
            }
        });
        run_scheduled(options, budget, ctx, resume)
    })
}

fn run_scheduled(
    options: RunOptions<'_>,
    budget: &Budget<'_>,
    ctx: &RunContext,
    mut resume: Option<ResumeStart<'_>>,
) -> io::Result<bool> {
    let resumed_mail = resume.as_mut().and_then(|start| start.mail.take());
    let resume = resume.as_ref();
    if options.tasks.is_empty() || options.runner.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "a run needs at least one task and a runner command",
        ));
    }
    check_git_version(&options)?;
    let sandbox_cfg = options.effective_sandbox_config();
    crate::sandbox::validate_sandbox_config(&sandbox_cfg)?;
    let start = Instant::now();
    // Workers may add follow-up tasks with `.swarm/spawn`. Each gets one of
    // `max_spawn` slots reserved here, after the real tasks, whose task file
    // is written when the slot is filled.
    let user_tasks: Vec<String> = options
        .tasks
        .iter()
        .map(|task| {
            std::path::absolute(task)
                .map_or_else(|_| task.clone(), |path| path.to_string_lossy().into_owned())
        })
        .collect();
    let restored = resume.map_or(&[][..], |start| start.tasks.spawned.as_slice());
    let real_task_count = user_tasks.len() + restored.len();
    let dynamic_dag = options.assist.dynamic_dag();
    let spawn_slots = if dynamic_dag || !restored.is_empty() {
        options.assist.max_spawn.max(restored.len())
    } else {
        0
    };
    let directory_path = std::path::absolute(options.directory)?;
    let all_tasks: Vec<String> = user_tasks
        .iter()
        .enumerate()
        .map(|(index, path)| {
            user_task_snapshot_path(&directory_path, index, Path::new(path))
                .to_string_lossy()
                .into_owned()
        })
        .chain((0..spawn_slots).map(|k| {
            spawned_task_path(&directory_path, k)
                .to_string_lossy()
                .into_owned()
        }))
        .collect();
    let options = RunOptions {
        tasks: &all_tasks,
        assist: AssistOptions {
            max_spawn: if dynamic_dag {
                options.assist.max_spawn
            } else {
                0
            },
            ..options.assist
        },
        ..options
    };
    let union_mode = options.effective_union_mode();
    let trunk_sync = options
        .sync_trunk
        .map(TrunkSyncConfig::parse)
        .transpose()
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
    let repo = PathBuf::from(git(options.repo, &["rev-parse", "--show-toplevel"])?);
    let base = match (resume, &ctx.goal) {
        (Some(start), _) => start.base.clone(),
        (None, Some(goal)) => goal.base.clone(),
        (None, None) => git(&repo, &["rev-parse", "--verify", "HEAD^{commit}"])?,
    };
    let branch = format!("refs/heads/{}", options.branch);
    git(&repo, &["check-ref-format", &branch])?;
    let target_existed = git_command(&repo)
        .args(["show-ref", "--verify", "--quiet", &branch])
        .status()?
        .success();
    if let Some(goal) = &ctx.goal {
        goal.validate(&repo, &branch, &base)?;
    } else if target_existed && options.publish_policy.is_none() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("integration branch already exists: {}", options.branch),
        ));
    } else if target_existed && resume.is_none() {
        let target_tip = git(
            &repo,
            &["rev-parse", "--verify", &format!("{branch}^{{commit}}")],
        )
        .unwrap_or_default();
        if let Some(warning) = existing_target_warning(options.branch, &target_tip, &base) {
            eprintln!("swarm: {warning}");
        }
    }
    if resume.is_none() {
        preflight::warn_about_uncommitted_gate_files(&repo, &options);
    }
    let mut completed = resume.map_or_else(Vec::new, |start| start.tasks.completed.clone());
    completed.resize(all_tasks.len(), false);
    let saved_dependencies = resume.and_then(|start| start.tasks.dependencies.as_deref());
    let mut user_inputs = Vec::with_capacity(user_tasks.len());
    let mut metas = Vec::with_capacity(real_task_count);
    for (index, path) in user_tasks.iter().enumerate() {
        let saved_name = resume.and_then(|start| start.tasks.names.get(index));
        let snapshot = resume
            .filter(|start| start.tasks.snapshots.contains(&index))
            .map(|start| user_task_snapshot_path(&start.directory, index, Path::new(path)));
        let input = snapshot.as_deref().unwrap_or(Path::new(path));
        let source = if let (Some(start), Some(_)) = (resume, &snapshot) {
            let relative = user_task_snapshot_path(Path::new(""), index, Path::new(path));
            crate::worker_git::read_tree_file(&start.directory, relative, u64::MAX)
                .and_then(|raw| String::from_utf8(raw).map_err(io::Error::other))
        } else {
            fs::read_to_string(input)
        };
        let raw = match source {
            Ok(raw) => Some(raw),
            Err(error)
                if snapshot.is_none()
                    && completed[index]
                    && error.kind() == io::ErrorKind::NotFound =>
            {
                None
            }
            Err(error) => {
                return Err(io::Error::new(
                    error.kind(),
                    format!("reading task {}: {error}", input.display()),
                ));
            }
        };
        if resume.is_none() {
            if let Some(warning) = raw
                .as_deref()
                .and_then(|raw| dag::unknown_frontmatter_warning(raw, path))
            {
                eprintln!("swarm: {warning}.");
            }
        }
        let mut meta = raw
            .as_ref()
            .map_or_else(TaskMeta::default, |raw| dag::parse_task_file(raw, path).0);
        if let Some(name) = saved_name {
            meta.name = Some(name.clone());
        }
        if saved_dependencies.is_some() || completed[index] {
            meta.depends_on.clear();
        }
        user_inputs.push(raw);
        metas.push(meta);
    }
    // Restored follow-ups retain the queue-assigned name and dependencies. Their
    // frontmatter cannot set a runner, acceptance command or protection waiver.
    metas.extend(restored.iter().map(|task| TaskMeta {
        name: Some(task.name.clone()),
        depends_on: task.legacy_dependencies.clone(),
        ..TaskMeta::default()
    }));
    let restored_deps = restored.iter().enumerate().flat_map(|(offset, task)| {
        let index = user_tasks.len() + offset;
        task.dependencies
            .iter()
            .map(move |&dependency| (index, dependency))
    });
    let requeued_deps = resume
        .into_iter()
        .flat_map(|start| start.tasks.requeued.iter())
        .copied();
    let real_tasks = &all_tasks[..real_task_count];
    let restored_deps = restored_deps
        .chain(saved_dependencies.into_iter().flatten().copied())
        .chain(requeued_deps.clone());
    let task_dag =
        TaskDag::from_metas_with_dependencies(&metas, real_tasks, user_tasks.len(), restored_deps)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
    // Resolved once, here, and recorded: `swarm resume` from another
    // directory then starts the same program.
    let invoked_from = std::env::current_dir().ok();
    let mut default_runner = options.runner.to_vec();
    if let Some(program) = invoked_from
        .as_deref()
        .and_then(|from| absolute_runner_program(&default_runner[0], from))
    {
        default_runner[0] = program;
    }
    let options = RunOptions {
        runner: &default_runner,
        ..options
    };
    let mut task_runners: Vec<Vec<String>> = metas
        .iter()
        .map(|meta| dag::apply_task_runner_override(options.runner, meta))
        .collect();
    // Only user tasks using the default Codex runner are eligible. Plan
    // once from the same task snapshots used for dispatch, including on resume.
    let eligible = |meta: &TaskMeta| meta.runner.is_none() && meta.effort.is_none();
    if dag::needs_codex_effort(options.runner) && metas[..user_tasks.len()].iter().any(eligible) {
        if let Ok(plan) = crate::plan::analyze_plan_inputs(&repo, &user_tasks, |idx, _| {
            user_inputs[idx]
                .as_deref()
                .ok_or_else(|| io::Error::other("missing saved task input"))
        }) {
            for task in plan.tasks {
                if eligible(&metas[task.index]) {
                    dag::apply_planned_codex_effort(
                        &mut task_runners[task.index],
                        task.recommended_effort.as_str(),
                    );
                }
            }
        }
    }
    if resume.is_some() {
        for (idx, meta) in metas.iter().enumerate() {
            if meta.runner.is_none() && meta.effort.is_none() {
                if let Some(raw) = user_inputs.get(idx).and_then(|r| r.as_deref()) {
                    let (_, body) = dag::parse_task_file(raw, &all_tasks[idx]);
                    let files =
                        crate::plan::mentioned_tracked_files(&repo, &body).unwrap_or_default();
                    let decision = crate::effort::recommend_effort_for_task(
                        &files,
                        0,
                        options.assist.memory_dir,
                        true,
                    );
                    dag::escalate_effort_on_retry(&mut task_runners[idx], decision.tier);
                }
            }
        }
    }
    for args in &mut task_runners {
        let resolved = match (args.first(), invoked_from.as_deref()) {
            (Some(program), Some(from)) => absolute_runner_program(program, from),
            _ => None,
        };
        if let Some(program) = resolved {
            args[0] = program;
        }
    }
    // A spawned task runs with the default runner.
    task_runners.resize(all_tasks.len(), options.runner.to_vec());
    if task_runners.iter().any(|args| args[0] == "codex") {
        if let Some(path) = crate::process::codex_path(&repo) {
            for args in &mut task_runners {
                if args[0] == "codex" {
                    args[0].clone_from(&path);
                }
            }
        }
    }
    // A runner that cannot be started fails every task. Say so now, before
    // the baseline gate runs and before the run directory is created.
    {
        // A configured worker PATH replaces the one searched here.
        let worker_sets_path = options
            .swarm_config
            .as_ref()
            .is_some_and(|config| config.worker.env.contains_key("PATH"));
        let search_path = std::env::var_os("PATH").filter(|_| !worker_sets_path);
        let mut checked: BTreeSet<&str> = BTreeSet::new();
        for (index, args) in task_runners.iter().enumerate() {
            let program = args.first().map_or("", String::as_str);
            if !checked.insert(program) {
                continue;
            }
            if let Err(error) = check_runner_program(program, &repo, search_path.as_deref()) {
                let from_task = metas
                    .get(index)
                    .is_some_and(|meta| meta.runner.as_ref().is_some_and(|r| !r.is_empty()));
                let source = if from_task {
                    format!(" (the runner set in task {})", user_tasks[index])
                } else {
                    String::new()
                };
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("{error}{source}"),
                ));
            }
        }
    }
    let mut task_names: Vec<String> = metas
        .iter()
        .enumerate()
        .map(|(idx, meta)| {
            meta.name
                .clone()
                .unwrap_or_else(|| format!("agent-{}", idx + 1))
        })
        .collect();
    task_names.resize(all_tasks.len(), String::new());
    let task_allow_test_changes: BTreeMap<String, BTreeSet<String>> = metas
        .iter()
        .enumerate()
        .filter(|(_, meta)| !meta.allow_test_changes.is_empty())
        .map(|(idx, meta)| {
            (
                format!("agent-{}", idx + 1),
                meta.allow_test_changes.iter().cloned().collect(),
            )
        })
        .collect();
    budget.set_task_limits(metas.iter().map(|meta| meta.budget_usd).collect());
    budget.set_task_models(
        task_runners
            .iter()
            .map(|r| crate::cost::model_hint_from_runner(r))
            .collect(),
    );
    let task_count = options.tasks.len();
    let lane_count = options.effective_gate_lanes(&repo);
    let slot_env = SlotEnv {
        index: 1,
        port_base: options.port_base.unwrap_or(18000),
        port_stride: options.port_stride.max(1),
    };
    let preserve_tmpdir = options.effective_preserve_tmpdir();
    let directory = run_directory(options.directory, &repo)?;
    let _activity = crate::activity::acquire(&directory, "queue")?;
    let event_log = EventLog::open(&directory);
    crate::progress::start(&event_log, options.jobs.unwrap_or(0));
    for index in 0..real_tasks.len() {
        crate::progress::task(
            &event_log,
            index,
            &task_names[index],
            task_dag.dependencies_of(index),
            completed[index],
        );
    }
    for (input, snapshot_path) in user_inputs.iter().zip(&all_tasks) {
        if let Some(raw) = input {
            let snapshot_path = Path::new(snapshot_path);
            if let Some(parent) = snapshot_path.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(snapshot_path, raw)?;
        }
    }
    if let Some(ref cfg) = options.swarm_config {
        let style = cfg.git.resolve_commit_style(&repo);
        let _ = save_commit_style(&directory, &style);
    }
    if spawn_slots > 0 {
        fs::create_dir_all(directory.join("spawned"))?;
    }
    if let Some(start) = resume {
        for index in user_tasks.len()..real_task_count {
            match fs::copy(&start.tasks.paths[index], &all_tasks[index]) {
                Ok(_) => {}
                Err(error) if completed[index] && error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
    }
    let mut assist = AssistRuntime::new(&directory, &options.assist);
    for (idx, meta) in metas.iter().enumerate() {
        if let Some(accept) = meta.accept.as_deref() {
            assist.set_accept(idx, accept);
            if meta.accept_first && !options.assist.no_accept_preflight {
                assist.accept_first.insert(idx);
            }
        }
    }
    let run_id = directory
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("run")
        .to_owned();

    let slot_pool = if options.use_slots {
        let pool = build_slot_pool(&repo, &options)?;
        let builds = pool.cache_root().join("build-cache");
        fs::create_dir_all(&builds)?;
        swarm_workspace::nofollow::require_real_dir(&builds)?;
        Some(Arc::new(pool))
    } else {
        None
    };
    let source_store = resume.map(|start| start.directory.join("objects.git"));
    let mut integration = if let Some(ref pool) = slot_pool {
        Integration::create_in_slot(&repo, &directory, &base, pool, source_store.as_deref())?
    } else {
        Integration::create(&repo, &directory, &base, source_store.as_deref())?
    };
    let trunk_base = match (resume, &trunk_sync) {
        (Some(start), Some(cfg)) => {
            // Replay both carried and newly landed work if the trunk moved.
            resolve_trunk_tip(&repo, cfg)
                .and_then(|tip| git(&integration.objects_repo, &["merge-base", &base, &tip]))
                .unwrap_or_else(|_| {
                    if start.trunk_base.is_empty() {
                        base.clone()
                    } else {
                        start.trunk_base.clone()
                    }
                })
        }
        _ => base.clone(),
    };
    let objects_dir = integration.objects_dir();
    let gate_cache_env: BTreeMap<String, String> = match (
        slot_pool.as_deref(),
        integration.slot_dir.as_deref(),
        integration.derived_dir.as_deref(),
    ) {
        (Some(pool), Some(slot_dir), Some(derived_dir)) => expand_slot_cache_env(
            options.swarm_config.as_ref(),
            slot_dir,
            derived_dir,
            pool.cache_root(),
        ),
        _ => options
            .swarm_config
            .as_ref()
            .map(|c| c.worker.env.clone())
            .unwrap_or_default(),
    };

    let mut report = report::Report {
        file: File::create(directory.join("results.tsv"))?,
        progress_on_stderr: ctx.goal.is_some(),
    };
    writeln!(
        report.file,
        "agent\toutcome\tcheckout_s\tagent_s\tqueue_s\tmerge_s\ttest_s\tcommit\tresolution\trepair_s"
    )?;

    let repo_id = options
        .swarm_config
        .as_ref()
        .map(|c| c.repo.id.trim())
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| repo_id_for(&repo));
    let gate_cache = (options.gate_cache
        || options.effective_reuse_landed_baseline()
        || options.gate_cache_dir.is_some())
    .then(|| match options.gate_cache_dir {
        Some(dir) => GateCache::open(dir),
        None if options.use_slots || options.swarm_config.is_some() => {
            if let Some(ref pool) = slot_pool {
                GateCache::open(pool.cache_root().join("gate-verdicts"))
            } else {
                GateCache::open(default_persistent_cache_dir(&repo_id))
            }
        }
        None => GateCache::open(directory.join("gate_cache")),
    })
    .transpose()?;

    if let Some(cache) = &gate_cache {
        cache.prune_on_startup();
    }
    let toolchain_fingerprint = options
        .swarm_config
        .as_ref()
        .filter(|c| !c.repo.ecosystem.is_empty())
        .map(|c| {
            live_toolchain_fingerprint(
                &c.repo.toolchain_fingerprint,
                &c.repo.ecosystem,
                |ecosystem| crate::calibrate::detect_toolchain_fingerprint(ecosystem, &repo),
            )
        })
        .unwrap_or_else(|| {
            let ecosystem = crate::calibrate::detect_ecosystem(&repo);
            crate::calibrate::detect_toolchain_fingerprint(&ecosystem, &repo)
        });
    let toolchain_fingerprint = crate::gate_cache::configured_fingerprint(
        &toolchain_fingerprint,
        options.swarm_config.as_ref(),
    );
    // A verdict reached without the wrapper, or under a different one, says
    // nothing about this run: the wrapper is part of what the gate executes.
    let toolchain_fingerprint = match options.effective_gate_wrapper() {
        Some(wrapper) => format!(
            "{toolchain_fingerprint}|{}",
            crate::process::gate_wrapper_fingerprint(wrapper, &repo)
        ),
        None => toolchain_fingerprint,
    };
    let delegated_config = {
        let fast = options.effective_fast_test();
        let cfg_always_full = options
            .swarm_config
            .as_ref()
            .map(|c| c.gate.always_full.clone())
            .unwrap_or_default();
        if fast.is_some() || !cfg_always_full.is_empty() {
            let mut dcfg = DelegatedGateConfig::new(options.test);
            if let Some(fcmd) = fast {
                dcfg = dcfg.with_fast_cmd(fcmd);
            }
            if !cfg_always_full.is_empty() {
                for pat in cfg_always_full {
                    if !dcfg.always_full.contains(&pat) {
                        dcfg.always_full.push(pat);
                    }
                }
            } else {
                dcfg.always_full = DEFAULT_ALWAYS_FULL
                    .iter()
                    .map(|s| (*s).to_owned())
                    .collect();
            }
            Some(dcfg)
        } else {
            None
        }
    };

    let heavy_commands = options
        .swarm_config
        .as_ref()
        .map(|c| c.broker.heavy_commands.clone())
        .unwrap_or_default();

    let default_self_check = options
        .swarm_config
        .as_ref()
        .and_then(|c| SelfCheckPolicy::from_str_name(&c.broker.self_check))
        .unwrap_or(SelfCheckPolicy::Allow);
    let max_sc_queue = options
        .swarm_config
        .as_ref()
        .map_or(2, |c| c.broker.max_self_check_queue);
    let max_builds = options.effective_max_builds();

    let gate_telemetry = Arc::new(GateTelemetry::default());

    #[cfg(unix)]
    let broker_policy = RunPolicy {
        max_builds,
        self_check: default_self_check,
        max_sc_queue,
    };
    #[cfg(unix)]
    let (broker_client, broker_sock, _inproc_broker) = if options.use_broker {
        setup_broker(&directory, broker_policy)?
    } else {
        (None, None, None)
    };
    #[cfg(not(unix))]
    let broker_sock: Option<PathBuf> = None;
    // The broker applies a run's build limit only while that run's control
    // connection is open, so open it here whether or not the governor runs
    // (the governor adjusts the limit over the same connection).
    #[cfg(unix)]
    let mut broker_control = if let Some(client) = &broker_client {
        // Register before opening control or launching any workers, including
        // runs that skip the baseline gate. Only the coordinator holds the key.
        let startup_error = |error: io::Error| {
            io::Error::new(
                error.kind(),
                format!(
                    "could not configure run {run_id} on build broker {}: {error}",
                    client.socket_path().display()
                ),
            )
        };
        client.register_run(&run_id).map_err(startup_error)?;
        let mut control = client.connect_control().map_err(startup_error)?;
        control
            .set_policy(&run_id, broker_policy)
            .map_err(startup_error)?;
        Some(control)
    } else {
        None
    };

    let sidecars = options.effective_sidecars(&repo);
    let sidecars_root = directory.join("sidecars");
    let _ = fs::create_dir_all(&sidecars_root);
    // Keep the native policy available to auxiliary checks even when a
    // wrapper takes precedence. Only expose writable build outputs.
    let mut gate_sb_cfg = sandbox_cfg;
    if let Some(ref b_sock) = broker_sock {
        gate_sb_cfg.extra_writable.push(b_sock.clone());
    }
    if let Some(ref pool) = slot_pool {
        gate_sb_cfg
            .extra_writable
            .push(pool.cache_root().join("build-cache"));
    }
    if let Some(ref ddir) = integration.derived_dir {
        gate_sb_cfg.extra_writable.push(ddir.clone());
    }
    ctx.set_gate_sandbox(Some(crate::sandbox::GateSandbox {
        config: gate_sb_cfg,
        source_repo: repo.clone(),
        coordinator_dir: directory.clone(),
        objects_dir: Some(objects_dir.clone()),
    }));

    // Publish retries and the test service also consume this run-wide key.
    // The gate rechecks mutable sidecar inputs at each lookup.
    let run_fingerprint = crate::gate_cache::execution_fingerprint(
        &toolchain_fingerprint,
        Some(&gate_cache_env),
        &[],
        ctx,
        &sidecars,
    );
    // A run name can be reused. Disable the outer verdict cache if an input
    // could not be read instead of keying publish retries by that name.
    let gate_cache = gate_cache.filter(|_| run_fingerprint.is_some());
    let toolchain_fingerprint = run_fingerprint.unwrap_or(toolchain_fingerprint);

    // `--eager-workers` leaves the baseline to the run loop, which runs it
    // once the first agents are started. A warm-worker checkpoint is seeded
    // from the baseline gate's build output, so those runs keep the order.
    let eager_workers = options.effective_eager_workers();
    let eager_baseline = eager_workers && !(options.warm_workers && slot_pool.is_none());
    if eager_workers && !eager_baseline {
        eprintln!(
            "swarm: --eager-workers has no effect with --warm-workers: the agents' checkouts are seeded from the baseline test run, so they start after it."
        );
    }
    let (baseline_manifest, baseline_gate_s) = if eager_baseline {
        (None, None)
    } else {
        #[cfg(unix)]
        let baseline_broker = broker_client.as_ref().map(|client| GateBroker {
            client,
            run_id: run_id.as_str(),
            telemetry: gate_telemetry.as_ref(),
        });
        #[cfg(not(unix))]
        let baseline_broker: Option<GateBroker<'_>> = None;
        let mut baseline_gate = Gate::from_run(
            &options,
            gate_cache.as_ref(),
            slot_env,
            task_count,
            preserve_tmpdir,
            delegated_config.as_ref(),
            &toolchain_fingerprint,
            (!gate_cache_env.is_empty()).then_some(&gate_cache_env),
            baseline_broker.as_ref(),
            Some(&event_log),
            Some(&assist),
        );
        baseline_gate.sidecars = sidecars.as_slice();
        baseline_gate.sidecars_root = (!sidecars.is_empty()).then_some(sidecars_root.as_path());
        let baseline = run_baseline_gate(
            &integration.path,
            &base,
            baseline_gate,
            &directory,
            &gate_telemetry,
            &mut report,
            options.protect_mode,
            false,
            ctx,
        )?;
        integration.mark_built(&base);
        (baseline.manifest, Some(baseline.elapsed.as_secs_f64()))
    };

    let tip = base.clone();
    let verified_watermark = base.clone();
    let last_published_sha = base.clone();
    let tips = vec![base.clone()];
    let tip_file = directory.join("tip");
    publish_tip(&tip_file, &tip)?;

    let run_mode_label = if options.effective_train_mode() {
        if options.effective_fast_test().is_some() {
            "tiered-train"
        } else {
            "train"
        }
    } else if options.land {
        "land"
    } else {
        "serial"
    };
    let task_meta: Vec<(String, String)> = real_tasks
        .iter()
        .enumerate()
        .map(|(idx, path)| {
            let text = fs::read_to_string(path).unwrap_or_default();
            (format!("agent-{}", idx + 1), extract_task_summary(&text))
        })
        .collect();
    event_log.run_start(options.branch, &base, run_mode_label, &task_meta);
    for (index, name) in task_names.iter().take(real_tasks.len()).enumerate() {
        let agent = format!("agent-{}", index + 1);
        if !name.is_empty() && *name != agent {
            record(
                &mut report,
                &format!("# task\t{agent}\t{}", name.replace(char::is_control, " ")),
            )?;
        }
    }
    write_task_names(&directory, &task_names);
    let mail = if options.assist.collaboration != crate::assist::Collaboration::Off {
        Some(std::sync::Mutex::new(messaging::RunMailbox::open(
            &directory,
            &run_id,
            &task_names[..real_task_count],
            &completed,
            resumed_mail,
        )?))
    } else {
        None
    };
    save_run_manifest(
        &directory,
        &RunManifest {
            repo: repo.clone(),
            branch: options.branch.to_owned(),
            base: base.clone(),
            test: options.test.to_owned(),
            // A goal only resumes from its private JSON record. Never split
            // a multiline runner or expose it as an ordinary resumable task.
            runner: if ctx.goal.is_some() {
                Vec::new()
            } else {
                options.runner.to_vec()
            },
            tasks: user_tasks.clone(),
        },
    )?;
    if let Some(start) = resume {
        save_manifest_extra(
            &directory,
            "resumed_from",
            &start.directory.to_string_lossy(),
        )?;
    }
    if ctx.goal.is_some() {
        save_manifest_extra(&directory, "goal_session", options.branch)?;
    }
    let snapshots = user_inputs
        .iter()
        .enumerate()
        .filter_map(|(index, input)| input.as_ref().map(|_| index.to_string()))
        .collect::<Vec<_>>()
        .join(",");
    save_manifest_extra(&directory, "task_snapshots", &snapshots)?;
    // The branch this work is meant for, for reports of a run that is never
    // merged automatically (`inspection::destination`).
    if let Ok(start_branch) = git(&repo, &["symbolic-ref", "--quiet", "--short", "HEAD"]) {
        if !start_branch.is_empty() && !start_branch.contains(['\n', '\r']) {
            save_manifest_extra(&directory, "start_branch", &start_branch)?;
        }
    }
    let dependencies = (0..user_tasks.len())
        .flat_map(|index| {
            task_dag
                .dependencies_of(index)
                .iter()
                .map(move |dep| format!("{index}:{dep}"))
        })
        .collect::<Vec<_>>()
        .join(",");
    save_manifest_extra(&directory, "task_dependencies", &dependencies)?;
    if trunk_base != base {
        save_manifest_extra(&directory, "trunk_base", &trunk_base)?;
    }
    let completed_tasks = completed
        .iter()
        .enumerate()
        .filter(|&(_, done)| *done)
        .map(|(index, _)| format!("agent-{}", index + 1))
        .collect::<Vec<_>>()
        .join(",");
    if !completed_tasks.is_empty() {
        save_manifest_extra(&directory, "completed_tasks", &completed_tasks)?;
    }
    for (offset, task) in restored.iter().enumerate() {
        let index = user_tasks.len() + offset;
        if resume.is_some_and(|start| {
            start.tasks.plan.changes.iter().any(|change| {
                change
                    .added
                    .as_ref()
                    .is_some_and(|added| added.slot == index)
            })
        }) {
            continue;
        }
        save_spawned_task(
            &directory,
            index,
            &SpawnedTask {
                name: task.name.clone(),
                dependencies: task_dag.dependencies_of(index).to_vec(),
                legacy_dependencies: Vec::new(),
            },
            None,
        )?;
    }
    for (task, dep) in requeued_deps {
        if !resume.is_some_and(|start| {
            start.tasks.plan.changes.iter().any(|change| {
                change
                    .parked
                    .as_ref()
                    .is_some_and(|parked| parked.task == task)
            })
        }) {
            save_requeued_dependency(&directory, task, dep, None)?;
        }
        if !completed[task] {
            let workspace = directory.join(format!("agent-{}", task + 1));
            fs::create_dir_all(&workspace)?;
            crate::worker_git::write_no_follow(&workspace.join("requeued"), b"1\n")?;
        }
    }
    if let Some(start) = resume {
        start.tasks.plan.carry(&start.directory, &directory)?;
        if options.assist.collaboration == crate::assist::Collaboration::Adaptive
            || ctx.plan_coordinator.is_some()
            || !start.tasks.plan.changes.is_empty()
        {
            budget.inherit_plan_spend(&start.directory, &directory)?;
        }
        if options.assist.collaboration == crate::assist::Collaboration::Adaptive {
            let counter = start.directory.join("plan-review-attempts");
            match crate::worker_git::read_no_follow(&counter, 4096) {
                Ok(bytes) => {
                    swarm_workspace::write_atomic(&directory.join("plan-review-attempts"), &bytes)?
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
    }
    // After the manifest, which rewrites the file the flags are appended to.
    if let Err(error) = save_run_flags(&directory, &options.saved_flags()) {
        eprintln!("swarm: could not save run flags for resume: {error}");
    }

    // Disable WarmCheckpointManager whenever persistent SlotPool is active.
    let warm_manager: Option<RwLock<WarmCheckpointManager>> =
        if options.warm_workers && slot_pool.is_none() {
            let mut mgr = WarmCheckpointManager::new(&directory, 1);
            let _ = mgr.publish_tip(&base, &integration.path);
            Some(RwLock::new(mgr))
        } else {
            None
        };

    let initial_jobs = options.jobs.map(|j| j.max(1));
    let slots = if let Some(jobs) = initial_jobs {
        Some(Arc::new(DynamicSlots::new(jobs)))
    } else if options.use_governor {
        let initial_w = options
            .swarm_config
            .as_ref()
            .map_or(real_task_count.clamp(1, 6), |c| {
                c.profile.max_concurrent_agents.max(1)
            });
        Some(Arc::new(DynamicSlots::new(initial_w)))
    } else {
        None
    };

    let use_governor = options.use_governor;
    let gov_cfg = GovernorConfig {
        disk_floor_gb: options.effective_disk_floor_gb(),
        min_workers: 1,
        max_workers: initial_jobs
            .or_else(|| {
                options
                    .swarm_config
                    .as_ref()
                    .map(|c| c.profile.max_concurrent_agents)
            })
            .unwrap_or(real_task_count.clamp(1, 6))
            .max(1),
        initial_workers: slots
            .as_ref()
            .map_or(real_task_count.max(1), |s| s.target()),
        max_builds,
        initial_builds: max_builds,
        exclusive_gate: options.exclusive_gate,
        // Not yet measured under `--eager-workers`: the governor then judges
        // load without the gate-latency ratio.
        baseline_gate_s,
        peak_build_rss_bytes: options
            .swarm_config
            .as_ref()
            .filter(|c| c.calibration.peak_rss_mb > 0)
            .map(|c| c.calibration.peak_rss_mb.saturating_mul(1024 * 1024)),
        default_self_check,
        ..GovernorConfig::default()
    };

    let gov_directory = directory.clone();
    let gov_slot_pool = slot_pool.clone();
    let gov_slots = slots.clone();
    let gov_telemetry = Arc::clone(&gate_telemetry);
    let gov_event_log = event_log.clone();
    let gov_run_id = run_id.clone();
    // Without the governor the connection is simply held until the run ends.
    #[cfg(unix)]
    let gov_broker_control = if use_governor {
        broker_control.take()
    } else {
        None
    };

    let trace_cache_root = slot_pool
        .as_ref()
        .map(|p| p.cache_root().join("traces"))
        .unwrap_or_else(|| directory.join("trace_cache"));
    let test_service_handle = if !options.test.trim().is_empty() {
        crate::test_service::start_with_policy(
            crate::test_service::TestServiceConfig {
                repo: repo.clone(),
                run_dir: directory.clone(),
                cache_root: trace_cache_root,
                objects_repo: integration.objects_repo.clone(),
                base_commit: base.clone(),
                test_cmd: options.test.to_owned(),
                timeout: options.test_timeout,
                toolchain_fp: toolchain_fingerprint.clone(),
                broker_sock: broker_sock.clone(),
                run_id: run_id.clone(),
            },
            ctx,
        )
        .ok()
    } else {
        None
    };
    let test_sock = test_service_handle
        .as_ref()
        .map(|h| h.socket_path().to_path_buf());

    let restore_failed_edits = options.restore_failed_edits;
    let original_paths = if options.assist.collaboration == crate::assist::Collaboration::Adaptive {
        crate::plan::initial_edit_paths(&repo, &user_inputs)?
    } else {
        Vec::new()
    };
    let mut state = RunState {
        options,
        run_id,
        target_existed,
        budget,
        ctx,
        start,
        union_mode,
        trunk_sync,
        paths: RunPaths {
            repo,
            directory,
            tip_file,
            objects_dir,
            branch,
            base,
            trunk_base,
        },
        task_runners,
        task_allow_test_changes,
        task_count,
        lane_count,
        slot_env,
        preserve_tmpdir,
        integration,
        report,
        gate_cache,
        tip,
        verified_watermark,
        last_published_sha,
        tips,
        event_log,
        warm_manager,
        slots,
        slot_pool,
        gate_cache_env,
        delegated_config,
        toolchain_fingerprint,
        broker_sock,
        test_sock,
        #[cfg(unix)]
        broker_client,
        gate_telemetry,
        heavy_commands,
        sidecars_root: (!sidecars.is_empty()).then_some(sidecars_root),
        sidecars,
        baseline_manifest,
        baseline_pending: eager_baseline,
        metrics: RunMetrics::default(),
        plan_review: Vec::new(),
        original_paths,
        assist,
        task_names,
        real_task_count,
        completed,
        previous_objects: resume
            .filter(|_| restore_failed_edits)
            .map(|start| start.directory.join("objects.git")),
    };

    let result = thread::scope(|scope| {
        let (_running, finished) = mpsc::channel();
        if use_governor {
            scope.spawn(move || {
                run_governor_monitor(
                    gov_cfg,
                    max_sc_queue,
                    &gov_directory,
                    &gov_run_id,
                    gov_slot_pool.as_deref(),
                    gov_slots.as_deref(),
                    &gov_telemetry,
                    #[cfg(unix)]
                    gov_broker_control,
                    &gov_event_log,
                    ctx,
                    finished,
                );
            });
        }

        let loop_result = run_event_loop(
            &mut state,
            task_dag,
            mail.as_ref(),
            resume.map(|start| start.tasks),
        );
        if state.baseline_pending {
            // `--eager-workers` and the base never passed: no commit of this
            // run is verified, so there is nothing to publish.
            return Err(loop_result
                .err()
                .unwrap_or_else(|| io::Error::other("the baseline test run did not happen")));
        }
        let contract_review = mail
            .as_ref()
            .map(|mail| mail.lock().unwrap().contract_review())
            .transpose()?
            .unwrap_or_default();
        if let Some(mail) = &mail {
            state
                .plan_review
                .extend(mail.lock().unwrap().unresolved_plans());
        }
        finalize_and_publish(state, loop_result, &contract_review)
    });
    if let Some(handle) = test_service_handle {
        handle.stop();
    }
    result
}

/// What the baseline test run established about the base commit.
struct Baseline {
    manifest: Option<crate::test_manifest::TestManifest>,
    elapsed: Duration,
}

/// Run the test command on the unchanged base commit, record the `# base`
/// line and fail the run when the base itself does not pass.
#[allow(clippy::too_many_arguments)]
fn run_baseline_gate(
    tree: &Path,
    base: &str,
    gate: Gate<'_>,
    directory: &Path,
    gate_telemetry: &GateTelemetry,
    report: &mut report::Report,
    protect_mode: crate::protect::ProtectMode,
    eager: bool,
    ctx: &RunContext,
) -> io::Result<Baseline> {
    let started = Instant::now();
    let gate = Gate {
        tip: None,
        tier: GateTier::Baseline,
        accept_tasks: AcceptSel::None,
        ..gate
    };
    let outcome = test(tree, base, gate, &directory.join("base.log"), ctx)?;
    let passed = outcome.passed;
    reset(tree, base, ctx)?;
    let elapsed = started.elapsed();
    if passed && gate_telemetry.snapshot().0.is_none() {
        gate_telemetry.record(elapsed, false);
    }
    record(
        report,
        &format!(
            "# base\t{base}\ttest_s={:.3}\tstatus={passed}",
            elapsed.as_secs_f64()
        ),
    )?;
    if !passed {
        if eager {
            // Eager runs already have a manifest. Keep a failed baseline
            // from appearing to be a partially completed, resumable run.
            save_manifest_extra(directory, "eager_baseline", "failed")?;
        }
        return Err(io::Error::other(baseline_failure_message(
            gate.script,
            base,
            outcome.exit_code,
            gate.timeout,
            directory,
            eager,
        )));
    }
    if let Some(warning) =
        preflight::missing_test_names_warning(protect_mode, outcome.manifest.as_ref())
    {
        eprintln!("swarm: {warning}.");
    }
    Ok(Baseline {
        manifest: outcome.manifest,
        elapsed,
    })
}

/// `(major, minor)` from the output of `git --version`.
fn parse_git_version(text: &str) -> Option<(u32, u32)> {
    let version = text.trim().strip_prefix("git version ")?;
    let mut parts = version.split(|c: char| !c.is_ascii_digit());
    Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
}

/// The oldest Git this run can work with, and what needs it.
fn required_git(options: &RunOptions<'_>) -> ((u32, u32), String) {
    let mut needs = Vec::new();
    if options.land
        && !options.effective_train_mode()
        && options.effective_gate_lanes(options.repo) > 1
    {
        needs.push("--gate-lanes");
    }
    if needs.is_empty() {
        (
            (2, 29),
            "swarm uses `git fetch --no-write-fetch-head`".to_owned(),
        )
    } else {
        (
            (2, 40),
            format!("{} uses `git merge-tree --merge-base`", needs.join(", ")),
        )
    }
}

fn git_version_error(found: (u32, u32), options: &RunOptions<'_>) -> Option<String> {
    let (needed, why) = required_git(options);
    (found < needed).then(|| {
        format!(
            "git {}.{} is too old: this run needs git {}.{} or newer ({why}). Upgrade git{}",
            found.0,
            found.1,
            needed.0,
            needed.1,
            if needed > (2, 29) {
                ", or run without that option"
            } else {
                ""
            }
        )
    })
}

/// Fail at startup, by name, instead of obscurely in the middle of a run.
fn check_git_version(options: &RunOptions<'_>) -> io::Result<()> {
    let Ok(out) = git_command(Path::new(".")).arg("--version").output() else {
        return Err(io::Error::other("git was not found on PATH"));
    };
    // An unrecognised version string is not a reason to refuse to run.
    let Some(found) = parse_git_version(&String::from_utf8_lossy(&out.stdout)) else {
        return Ok(());
    };
    match git_version_error(found, options) {
        Some(message) => Err(io::Error::new(io::ErrorKind::Unsupported, message)),
        None => Ok(()),
    }
}

#[cfg(unix)]
/// What a run says when no build broker was listening and it started one:
/// the daemon outlives the run, so it is not left behind without a word.
fn broker_started_note(socket: &Path, idle_exit_secs: u64) -> String {
    format!(
        "swarm: started a background build broker (`swarm broker`, socket {}). It stays up for later runs and exits by itself after {idle_exit_secs} seconds without a client.",
        socket.display()
    )
}

fn setup_broker(
    run_dir: &Path,
    base_policy: RunPolicy,
) -> io::Result<(Option<BrokerClient>, Option<PathBuf>, Option<BrokerHandle>)> {
    let default_sock = default_socket_path();
    if let Ok(client) = BrokerClient::connect(default_sock.clone()) {
        return Ok((Some(client), Some(default_sock), None));
    }
    // Try lazy auto-spawn via `swarm broker` when running under the real CLI binary;
    // fall back immediately to an in-process BrokerServer inside test harnesses where
    // `current_exe()` is not the `swarm` binary.
    let is_swarm_cli = std::env::current_exe()
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_os_string()))
        .is_some_and(|n| n == "swarm");
    if is_swarm_cli {
        if let Ok(client) =
            BrokerClient::connect_or_spawn(default_sock.clone(), None, DEFAULT_IDLE_EXIT_SECS)
        {
            eprintln!(
                "{}",
                broker_started_note(&default_sock, DEFAULT_IDLE_EXIT_SECS)
            );
            return Ok((Some(client), Some(default_sock), None));
        }
    }
    let local_sock = if run_dir.join("broker.sock").as_os_str().len() <= 90 {
        run_dir.join("broker.sock")
    } else {
        std::env::temp_dir().join(format!("swarm-broker-{}.sock", std::process::id()))
    };
    let server = BrokerServer::bind(BrokerServerConfig {
        socket_path: local_sock.clone(),
        idle_exit: None,
        base_policy,
    })?;
    let handle = server.spawn();
    let client = BrokerClient::connect(local_sock.clone())?;
    Ok((Some(client), Some(local_sock), Some(handle)))
}

fn governor_poll_interval() -> Duration {
    std::env::var("SWARM_GOVERNOR_INTERVAL_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|&ms| ms > 0)
        .map(Duration::from_millis)
        .unwrap_or(Duration::from_secs(5))
}

const GOVERNOR_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct GovernorLogKey {
    regime: &'static str,
    target_workers: usize,
    target_builds: usize,
    self_check_policy: SelfCheckPolicy,
}

#[derive(Debug)]
struct GovernorEventDedup {
    last_key: Option<GovernorLogKey>,
    last_emitted: Option<Instant>,
    heartbeat: Duration,
}

impl GovernorEventDedup {
    fn new(heartbeat: Duration) -> Self {
        Self {
            last_key: None,
            last_emitted: None,
            heartbeat,
        }
    }

    fn should_emit(&mut self, key: GovernorLogKey, now: Instant) -> bool {
        let changed = self.last_key != Some(key);
        let heartbeat_due = self
            .last_emitted
            .is_none_or(|prev| now.saturating_duration_since(prev) >= self.heartbeat);
        if changed || heartbeat_due {
            self.last_key = Some(key);
            self.last_emitted = Some(now);
            true
        } else {
            false
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run_governor_monitor(
    cfg: GovernorConfig,
    max_sc_queue: usize,
    run_dir: &Path,
    run_id: &str,
    slot_pool: Option<&swarm_workspace::SlotPool>,
    slots: Option<&DynamicSlots>,
    telemetry: &GateTelemetry,
    #[cfg(unix)] broker_control: Option<crate::broker::ControlClient>,
    event_log: &EventLog,
    ctx: &RunContext,
    finished: mpsc::Receiver<()>,
) {
    let poll = governor_poll_interval();
    let floor_gb = cfg.disk_floor_gb;
    let mut gov = ResourceGovernor::new(cfg);
    let mut log_dedup = GovernorEventDedup::new(GOVERNOR_HEARTBEAT_INTERVAL);
    let started = Instant::now();
    #[cfg(unix)]
    let mut control = broker_control;

    while finished.try_recv() == Err(mpsc::TryRecvError::Empty) && !ctx.stopped() {
        let mut watch: Vec<&Path> = vec![run_dir];
        if let Some(pool) = slot_pool {
            watch.push(pool.root());
        }
        let mut sample = sample_host(&watch);
        let (ewma_s, oom_kills) = telemetry.snapshot();
        sample.gate_ewma_s = ewma_s;
        sample.oom_kills = oom_kills;

        let now_ms = started.elapsed().as_millis().min(u64::MAX as u128) as u64;
        let decision = gov.step(&sample, now_ms);
        let free_gb = sample.free_disk_bytes as f64 / GIB as f64;

        if let Some(ds) = slots {
            ds.set_target(decision.target_workers);
        }

        #[cfg(unix)]
        if let Some(ref mut ctrl) = control {
            let _ = ctrl.set_policy(
                run_id,
                RunPolicy {
                    max_builds: decision.target_builds,
                    self_check: decision.self_check_policy,
                    max_sc_queue,
                },
            );
        }

        let log_key = GovernorLogKey {
            regime: decision.regime.as_str(),
            target_workers: decision.target_workers,
            target_builds: decision.target_builds,
            self_check_policy: decision.self_check_policy,
        };
        if log_dedup.should_emit(log_key, Instant::now()) {
            event_log.governor_update(
                decision.regime.as_str(),
                decision.target_workers,
                decision.target_builds,
                decision.self_check_policy.as_str(),
                free_gb,
                &decision.reason,
            );
        }

        let mut trip = decision.trip_breaker;
        if decision.evict_disk {
            if let Some(pool) = slot_pool {
                if pool.evict_to_floor().is_err() {
                    trip = true;
                }
            }
        }
        if trip {
            let msg = format!(
                "resource circuit breaker tripped ({}): free_disk={free_gb:.2} GiB floor={floor_gb:.2} GiB\n",
                decision.reason
            );
            let _ = fs::write(run_dir.join("resource-breaker"), &msg);
            event_log.resource_breaker(&decision.reason, free_gb, floor_gb);
            eprintln!("swarm: {}", msg.trim());
            ctx.request_stop();
            break;
        }

        // Wake immediately on completion and still check for signals during a run.
        let wake = Instant::now() + poll;
        while Instant::now() < wake && !ctx.stopped() {
            let delay = wake
                .saturating_duration_since(Instant::now())
                .min(Duration::from_millis(100));
            if finished.recv_timeout(delay) != Err(mpsc::RecvTimeoutError::Timeout) {
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_initial_effort_uses_plan() {
        for (tier, expected) in [
            ("high", "model_reasoning_effort=\"high\""),
            ("low", "model_reasoning_effort=\"low\""),
        ] {
            let mut runner = vec!["/usr/bin/codex".into(), "exec".into(), "-".into()];
            assert!(dag::apply_planned_codex_effort(&mut runner, tier));
            assert_eq!(runner, ["/usr/bin/codex", "exec", "-c", expected, "-"]);
        }
    }

    #[test]
    fn codex_initial_effort_respects_overrides() {
        let mut explicit = vec![
            "codex".into(),
            "exec".into(),
            "--config=model_reasoning_effort=\"max\"".into(),
            "-".into(),
        ];
        assert!(!dag::apply_planned_codex_effort(&mut explicit, "low"));
        assert_eq!(explicit[2], "--config=model_reasoning_effort=\"max\"");

        let mut frontmatter = dag::apply_task_runner_override(
            &["codex".into(), "exec".into(), "-".into()],
            &TaskMeta {
                effort: Some("high".into()),
                ..TaskMeta::default()
            },
        );
        assert!(!dag::needs_codex_effort(&frontmatter));
        assert!(!dag::apply_planned_codex_effort(&mut frontmatter, "low"));
        assert_eq!(frontmatter[3], "model_reasoning_effort=\"high\"");
    }

    #[test]
    fn git_version_is_parsed_and_checked_against_the_requested_features() {
        assert_eq!(
            parse_git_version("git version 2.39.5 (Apple Git-154)\n"),
            Some((2, 39))
        );
        assert_eq!(
            parse_git_version("git version 2.45.2.windows.1"),
            Some((2, 45))
        );
        assert_eq!(parse_git_version("something else"), None);

        let plain = RunOptions::default();
        assert!(git_version_error((2, 29), &plain).is_none());
        let old = git_version_error((2, 25), &plain).unwrap();
        assert!(
            old.contains("git 2.25 is too old") && old.contains("2.29"),
            "{old}"
        );

        let lanes = RunOptions {
            land: true,
            gate_lanes: 2,
            ..RunOptions::default()
        };
        assert!(git_version_error((2, 39), &lanes)
            .unwrap()
            .contains("--gate-lanes"));
        // A train run never uses the lane pool.
        let train_lanes = RunOptions {
            train: true,
            ..lanes
        };
        assert!(git_version_error((2, 39), &train_lanes).is_none());
    }

    fn runner_temp(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("swarm-runner-check-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir.canonicalize().unwrap()
    }

    #[test]
    fn a_relative_runner_path_is_resolved_where_swarm_was_invoked() {
        let dir = runner_temp("relative");
        fs::write(dir.join("agent.sh"), "#!/bin/sh\n").unwrap();
        assert_eq!(
            absolute_runner_program("./agent.sh", &dir),
            Some(dir.join("./agent.sh").to_string_lossy().into_owned())
        );
        // Not there: left alone. A bare name and an absolute path never change.
        assert_eq!(absolute_runner_program("./other.sh", &dir), None);
        assert_eq!(absolute_runner_program("agent.sh", &dir), None);
        assert_eq!(absolute_runner_program("/bin/sh", &dir), None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_note_for_a_started_broker_names_its_socket_and_idle_exit() {
        let note = broker_started_note(Path::new("/home/u/.swarm/broker.sock"), 300);
        assert!(
            note.starts_with("swarm: started a background build broker"),
            "{note}"
        );
        assert!(note.contains("socket /home/u/.swarm/broker.sock"), "{note}");
        assert!(note.contains("exits by itself after 300 seconds"), "{note}");
    }

    #[test]
    fn an_existing_target_away_from_the_starting_commit_is_warned_about() {
        let base = "1111111111111111111111111111111111111111";
        let tip = "2222222222222222222222222222222222222222";
        // Publishing to the branch the run started from is the normal case.
        assert_eq!(existing_target_warning("main", base, base), None);
        assert_eq!(existing_target_warning("main", "", base), None);
        let warning = existing_target_warning("integration/run1", tip, base).unwrap();
        assert!(
            warning.starts_with(
                "branch integration/run1 already exists at 222222222222, which is not the starting commit 111111111111"
            ),
            "{warning}"
        );
        assert!(warning.contains("use a new branch name"), "{warning}");
    }

    #[test]
    fn runner_program_check_names_the_missing_program() {
        use std::ffi::OsStr;
        use std::os::unix::fs::PermissionsExt;
        let dir = runner_temp("check");
        let bin = dir.join("bin");
        let repo = dir.join("repo");
        fs::create_dir_all(&bin).unwrap();
        fs::create_dir_all(repo.join("scripts")).unwrap();
        fs::write(bin.join("agent"), "#!/bin/sh\n").unwrap();
        fs::set_permissions(bin.join("agent"), fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(bin.join("notes"), "not a program\n").unwrap();
        fs::set_permissions(bin.join("notes"), fs::Permissions::from_mode(0o644)).unwrap();
        fs::write(repo.join("scripts/agent.sh"), "#!/bin/sh\n").unwrap();
        let path = bin.as_os_str();

        assert_eq!(check_runner_program("agent", &repo, Some(path)), Ok(()));
        assert_eq!(
            check_runner_program("claude", &repo, Some(path)),
            Err("runner 'claude' was not found on PATH".to_owned())
        );
        // A file that is not executable is not a program.
        assert!(check_runner_program("notes", &repo, Some(path)).is_err());
        // An unknown PATH, or one with a relative entry, proves nothing.
        assert_eq!(check_runner_program("claude", &repo, None), Ok(()));
        let relative = std::env::join_paths([bin.as_path(), Path::new("tools")]).unwrap();
        assert_eq!(
            check_runner_program("claude", &repo, Some(OsStr::new(&relative))),
            Ok(())
        );
        // A script committed to the repository is found in the checkout.
        assert_eq!(
            check_runner_program("scripts/agent.sh", &repo, Some(path)),
            Ok(())
        );
        let missing = check_runner_program("./nope.sh", &repo, Some(path)).unwrap_err();
        assert!(
            missing.contains("runner ./nope.sh does not exist"),
            "{missing}"
        );
        assert_eq!(
            check_runner_program("/swarm-no-such/agent", &repo, Some(path)),
            Err("runner /swarm-no-such/agent does not exist".to_owned())
        );
        // A path to a file without the execute bit cannot be started.
        let notes = bin.join("notes").to_string_lossy().into_owned();
        let refused = check_runner_program(&notes, &repo, Some(path)).unwrap_err();
        assert!(
            refused.starts_with(&format!("runner {notes} is not executable")),
            "{refused}"
        );
        let agent = bin.join("agent").to_string_lossy().into_owned();
        assert_eq!(check_runner_program(&agent, &repo, Some(path)), Ok(()));
        let _ = fs::remove_dir_all(&dir);
    }

    /// The gate cache key used the toolchain recorded at calibration, so a
    /// pass under the old compiler was served after an upgrade.
    #[test]
    fn gate_cache_toolchain_is_the_one_installed_now() {
        let upgraded = |_: &str| "v22.1.0".to_owned();
        assert_eq!(
            live_toolchain_fingerprint("v20.9.0", "node", upgraded),
            "v22.1.0"
        );
        assert_eq!(
            live_toolchain_fingerprint("v22.1.0", "node", upgraded),
            "v22.1.0"
        );
        assert_eq!(live_toolchain_fingerprint("", "node", upgraded), "v22.1.0");
        // The tool cannot be run now: keep what calibration recorded.
        let unknown = |ecosystem: &str| format!("{ecosystem}-unknown");
        assert_eq!(
            live_toolchain_fingerprint("v20.9.0", "node", unknown),
            "v20.9.0"
        );
        // No ecosystem recorded: nothing to detect.
        let never = |_: &str| -> String { panic!("detection ran without an ecosystem") };
        assert_eq!(live_toolchain_fingerprint("custom", "", never), "custom");
    }

    #[test]
    fn log_tail_keeps_the_last_whole_lines() {
        let dir = runner_temp("tail");
        let log = dir.join("base.log");
        let text: String = (1..=50).map(|n| format!("line {n}\n")).collect();
        fs::write(&log, &text).unwrap();
        assert_eq!(log_tail(&log, 8 * 1024, 3), "line 48\nline 49\nline 50");
        // A byte limit that cuts a line drops the partial one.
        assert_eq!(log_tail(&log, 12, 20), "line 50");
        assert_eq!(log_tail(&dir.join("missing.log"), 64, 5), "");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn governor_event_dedup_emits_on_change_or_heartbeat_only() {
        let t0 = Instant::now();
        let mut dedup = GovernorEventDedup::new(Duration::from_secs(60));
        let red_key = GovernorLogKey {
            regime: "red",
            target_workers: 1,
            target_builds: 1,
            self_check_policy: SelfCheckPolicy::Shed,
        };

        // First observation always emits.
        assert!(dedup.should_emit(red_key, t0));

        // Identical 5s ticks before the 60s heartbeat are suppressed.
        for step in 1..12 {
            assert!(
                !dedup.should_emit(red_key, t0 + Duration::from_secs(step * 5)),
                "duplicate tick at {}s should be suppressed",
                step * 5
            );
        }

        // 60s heartbeat emits even when nothing changed, then resets the timer.
        assert!(dedup.should_emit(red_key, t0 + Duration::from_secs(60)));
        assert!(!dedup.should_emit(red_key, t0 + Duration::from_secs(65)));
        assert!(!dedup.should_emit(red_key, t0 + Duration::from_secs(115)));
        assert!(dedup.should_emit(red_key, t0 + Duration::from_secs(120)));

        // Any change in regime, target_workers, target_builds, or self_check_policy emits immediately.
        let yellow_key = GovernorLogKey {
            regime: "yellow",
            ..red_key
        };
        assert!(dedup.should_emit(yellow_key, t0 + Duration::from_secs(125)));
        assert!(!dedup.should_emit(yellow_key, t0 + Duration::from_secs(130)));

        let more_workers = GovernorLogKey {
            target_workers: 3,
            ..yellow_key
        };
        assert!(dedup.should_emit(more_workers, t0 + Duration::from_secs(135)));

        let more_builds = GovernorLogKey {
            target_builds: 2,
            ..more_workers
        };
        assert!(dedup.should_emit(more_builds, t0 + Duration::from_secs(140)));

        let fast_only = GovernorLogKey {
            self_check_policy: SelfCheckPolicy::FastOnly,
            ..more_builds
        };
        assert!(dedup.should_emit(fast_only, t0 + Duration::from_secs(145)));
        assert!(!dedup.should_emit(fast_only, t0 + Duration::from_secs(150)));
    }
}
