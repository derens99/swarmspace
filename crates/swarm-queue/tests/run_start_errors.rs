//! Errors a first run meets before any task starts: a runner that cannot be
//! started, a test command that fails on the starting commit, a repository
//! with no commits, and a configuration file that cannot be read. Each must
//! name what was wrong.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use swarm_queue::config::SwarmConfig;
use swarm_queue::{check_run_request, run_with_context, RunContext, RunOptions};

use super::in_isolated_home;

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        static NONCE: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "swarm-start-errors-{label}-{}-{}",
            std::process::id(),
            NONCE.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir.canonicalize().unwrap())
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn git_ok(repo: &Path, args: &[&str]) -> String {
    let out = swarm_queue::process::git_command(repo)
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {args:?} failed in {}: {}",
        repo.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn init_empty_repo(root: &Path) -> PathBuf {
    let repo = root.join("repo");
    fs::create_dir_all(&repo).unwrap();
    git_ok(&repo, &["init", "--quiet", "-b", "main"]);
    git_ok(&repo, &["config", "user.name", "Swarm Test"]);
    git_ok(&repo, &["config", "user.email", "test@localhost"]);
    git_ok(&repo, &["config", "commit.gpgsign", "false"]);
    repo
}

fn init_repo(root: &Path) -> PathBuf {
    let repo = init_empty_repo(root);
    fs::write(repo.join("base.txt"), "ok\n").unwrap();
    git_ok(&repo, &["add", "--all"]);
    git_ok(&repo, &["commit", "--quiet", "-m", "initial"]);
    repo
}

fn task(root: &Path, name: &str, body: &str) -> String {
    let path = root.join(name);
    fs::write(&path, body).unwrap();
    path.display().to_string()
}

fn run(
    repo: &Path,
    run_dir: &Path,
    test: &str,
    tasks: &[String],
    runner: &[String],
) -> std::io::Result<bool> {
    run_with_context(
        RunOptions {
            repo,
            branch: "integration/start-errors",
            directory: run_dir,
            test,
            tasks,
            runner,
            ..RunOptions::default()
        },
        &RunContext::isolated(true),
    )
}

/// The run used to spend the whole baseline gate, then report every task as
/// `worker_failed` with a bare `No such file or directory (os error 2)`.
#[test]
fn a_runner_that_is_not_on_path_is_named_before_the_baseline_gate_runs() {
    if !in_isolated_home() {
        return;
    }
    let root = TempDir::new("no-runner");
    let repo = init_repo(root.path());
    let tasks = vec![task(root.path(), "one.md", "do something\n")];
    let run_dir = root.path().join("run");
    let marker = root.path().join("gate-ran");
    let gate = format!("touch '{}'", marker.display());
    let runner = vec!["swarm-no-such-runner-xyz".to_owned(), "-p".to_owned()];

    let error = run(&repo, &run_dir, &gate, &tasks, &runner)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("runner 'swarm-no-such-runner-xyz' was not found on PATH"),
        "{error}"
    );
    assert!(!marker.exists(), "the baseline gate ran first");
    assert!(!run_dir.exists(), "the run directory was created");
}

#[test]
fn a_runner_path_that_does_not_exist_is_named_with_the_task_that_set_it() {
    if !in_isolated_home() {
        return;
    }
    let root = TempDir::new("no-runner-path");
    let repo = init_repo(root.path());
    let missing = root.path().join("bin/agent.sh");
    let override_task = task(
        root.path(),
        "two.md",
        &format!("---\nrunner: {} -p\n---\ndo it\n", missing.display()),
    );
    let run_dir = root.path().join("run");

    // As the runner of the whole run.
    let tasks = vec![task(root.path(), "one.md", "do something\n")];
    let runner = vec![missing.display().to_string()];
    let error = run(&repo, &run_dir, "true", &tasks, &runner)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains(&format!("runner {} does not exist", missing.display())),
        "{error}"
    );
    assert!(!run_dir.exists());

    // As one task's own runner.
    let tasks = vec![tasks[0].clone(), override_task.clone()];
    let error = run(&repo, &run_dir, "true", &tasks, &["sh".to_owned()])
        .unwrap_err()
        .to_string();
    assert!(
        error.contains(&format!("runner {} does not exist", missing.display()))
            && error.contains(&override_task),
        "{error}"
    );
    assert!(!run_dir.exists());
}

/// The program is there, so the check before the run passes, but it cannot
/// be executed. The worker's error must still name the runner.
#[test]
fn a_runner_that_cannot_be_executed_is_named_in_the_worker_error() {
    if !in_isolated_home() {
        return;
    }
    let root = TempDir::new("bad-interpreter");
    let repo = init_repo(root.path());
    let tasks = vec![task(root.path(), "one.md", "do something\n")];
    let run_dir = root.path().join("run");
    let script = root.path().join("agent.sh");
    fs::write(&script, "#!/swarm-no-such-interpreter\n").unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    let runner = vec![script.display().to_string()];

    let ok = run(&repo, &run_dir, "true", &tasks, &runner).unwrap();
    assert!(!ok);
    let reason = fs::read_to_string(run_dir.join("agent-1/worker-error.log")).unwrap();
    assert!(
        reason.contains(&format!("cannot start runner {}", script.display())),
        "{reason}"
    );
}

/// The whole error used to be `baseline failed: <run-dir>/base.log`.
#[test]
fn a_failing_baseline_names_the_command_its_exit_and_the_end_of_the_log() {
    if !in_isolated_home() {
        return;
    }
    let root = TempDir::new("baseline");
    let repo = init_repo(root.path());
    let head = git_ok(&repo, &["rev-parse", "HEAD"]);
    let tasks = vec![task(root.path(), "one.md", "echo hi > hi.txt\n")];
    let run_dir = root.path().join("run");
    let gate = "echo 'Cannot find module jest' >&2; exit 7";

    let error = run(&repo, &run_dir, gate, &tasks, &["sh".to_owned()])
        .unwrap_err()
        .to_string();
    assert!(error.starts_with("baseline failed: "), "{error}");
    for expected in [
        gate,
        &head[..12],
        "(exit 7)",
        "clean checkout",
        "node_modules",
        "Cannot find module jest",
        &run_dir.join("base.log").display().to_string(),
        &format!("Remove {}", run_dir.display()),
    ] {
        assert!(error.contains(expected), "missing {expected:?} in: {error}");
    }
}

#[test]
fn a_repository_without_commits_or_without_git_is_refused_in_plain_words() {
    if !in_isolated_home() {
        return;
    }
    let root = TempDir::new("unborn");
    let repo = init_empty_repo(root.path());
    let run_dir = root.path().join("run");

    let error = check_run_request(&repo, "integration/x", &run_dir)
        .unwrap_err()
        .to_string();
    assert!(error.contains("has no commits yet"), "{error}");
    assert!(error.contains(&repo.display().to_string()), "{error}");
    assert!(!error.contains("rev-parse"), "{error}");

    let plain = root.path().join("not-a-repo");
    fs::create_dir_all(&plain).unwrap();
    let error = check_run_request(&plain, "integration/x", &run_dir)
        .unwrap_err()
        .to_string();
    assert!(error.contains("is not a Git repository"), "{error}");
    assert!(error.contains(&plain.display().to_string()), "{error}");

    fs::write(repo.join("base.txt"), "ok\n").unwrap();
    git_ok(&repo, &["add", "--all"]);
    git_ok(&repo, &["commit", "--quiet", "-m", "initial"]);
    check_run_request(&repo, "integration/x", &run_dir).unwrap();
}

/// An unreadable `swarm.toml` used to fail with `stream did not contain valid
/// UTF-8` and no file name.
#[test]
fn a_configuration_file_that_cannot_be_read_is_named() {
    if !in_isolated_home() {
        return;
    }
    let root = TempDir::new("config");
    let path = root.path().join("swarm.toml");
    fs::write(&path, [0xff, 0xfe, 0x00, 0xff]).unwrap();
    let error = SwarmConfig::load_layered(Some(&path), None)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains(&format!("cannot read {}", path.display())),
        "{error}"
    );
    let error = SwarmConfig::load_layered(None, Some(&path))
        .unwrap_err()
        .to_string();
    assert!(error.contains(&path.display().to_string()), "{error}");
}
