#![cfg(unix)]

//! Behaviour of `scripts/self-host.sh`: the plan mode, the checks that decide
//! whether a run may start (task files, disk space, sandbox setting, branch,
//! clean checkout) and what happens to the task files after a run. Each test
//! copies the script into a scratch repository and runs it against a stand-in
//! `swarm` that records its arguments instead of starting anything.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

struct Scratch(PathBuf);

impl Scratch {
    fn new(label: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "self-host-script-{label}-{}-{nonce}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).unwrap();
        Self(path.canonicalize().unwrap())
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Git with a fixed identity and no global or system configuration, so the
/// developer's Git settings cannot change the result.
fn git_command(dir: &Path) -> Command {
    let mut cmd = swarm_queue::process::git_command(dir);
    apply_git_env(&mut cmd);
    cmd
}

fn apply_git_env(cmd: &mut Command) {
    cmd.env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@localhost")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@localhost")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null");
    for var in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"] {
        cmd.env_remove(var);
    }
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = git_command(dir).args(args).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).trim_end().to_owned()
}

/// A scratch repository with the script under `scripts/`, an empty
/// `swarm.toml`, one task file in the backlog and one commit, plus a stand-in
/// `swarm` that exits with `swarm_exit`. Everything lives under the scratch
/// directory; the stand-in's log is `log`, outside the repository.
struct Fixture {
    _scratch: Scratch,
    repo: PathBuf,
    swarm: PathBuf,
    log: PathBuf,
    runs: PathBuf,
    home: PathBuf,
}

impl Fixture {
    fn new(label: &str, swarm_exit: u8) -> Self {
        let scratch = Scratch::new(label);
        let root = scratch.0.clone();
        let repo = root.join("repo");
        let log = root.join("swarm.log");
        let swarm = root.join("swarm");
        let runs = root.join("runs");
        let home = root.join("home");

        fs::create_dir_all(repo.join("scripts")).unwrap();
        fs::create_dir_all(repo.join("selfhost/backlog")).unwrap();
        fs::copy(script(), repo.join("scripts/self-host.sh")).unwrap();
        fs::write(
            repo.join("scripts/check-self-host.sh"),
            "grep -qx fixed result.txt\n",
        )
        .unwrap();
        fs::write(repo.join("swarm.toml"), "").unwrap();
        fs::write(
            repo.join("selfhost/backlog/example.md"),
            "---\nname: example\naccept: \"true\"\n---\nAn example task.\n",
        )
        .unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "Initial commit"]);

        // `--version` prints nothing and is not logged, because the script
        // may ask the installed build for its version.
        let body = format!(
            "#!/bin/sh\n\
             if [ \"$1\" = \"--version\" ]; then\n    exit 0\nfi\n\
             printf '%s\\n' \"$*\" >> '{}'\n\
             exit {swarm_exit}\n",
            log.display()
        );
        fs::write(&swarm, body).unwrap();
        fs::set_permissions(&swarm, fs::Permissions::from_mode(0o755)).unwrap();

        Self {
            _scratch: scratch,
            repo,
            swarm,
            log,
            runs,
            home,
        }
    }

    fn task(&self) -> PathBuf {
        self.repo.join("selfhost/backlog/example.md")
    }
}

fn script() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../scripts/self-host.sh")
        .canonicalize()
        .unwrap()
}

/// Run the copied script in `fx`'s repository. Every `SWARM_SELFHOST_*`
/// variable and `SWARM_GATE_SANDBOX` is removed from the child first, so the
/// caller's environment cannot change the result; `env` then sets what the
/// test needs. The default minimum free space is 0 GiB.
fn run_script(fx: &Fixture, args: &[&str], env: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new("sh");
    cmd.arg(fx.repo.join("scripts/self-host.sh"))
        .args(args)
        .current_dir(&fx.repo);
    apply_git_env(&mut cmd);
    for (key, _) in std::env::vars_os() {
        let Some(name) = key.to_str() else { continue };
        if name.starts_with("SWARM_SELFHOST_") || name == "SWARM_GATE_SANDBOX" {
            cmd.env_remove(&key);
        }
    }
    cmd.env("SWARM_BIN", &fx.swarm)
        .env("CLAUDE_BIN", "/bin/sh")
        .env("SWARM_SELFHOST_RUNS", &fx.runs)
        .env("SWARM_SELFHOST_MIN_FREE_GB", "0")
        .env("SWARM_HOME", &fx.home)
        .envs(env.iter().copied())
        .output()
        .unwrap()
}

/// The lines the stand-in logged. Empty when it was never run.
fn logged_lines(fx: &Fixture) -> Vec<String> {
    fs::read_to_string(&fx.log)
        .map(|text| text.lines().map(str::to_owned).collect())
        .unwrap_or_default()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn plan_runs_swarm_plan_and_starts_no_run() {
    let fx = Fixture::new("plan", 0);
    let out = run_script(&fx, &["--plan"], &[]);
    assert!(out.status.success(), "{out:?}");

    let lines = logged_lines(&fx);
    let plans = lines.iter().filter(|l| l.starts_with("plan")).count();
    assert_eq!(plans, 1, "expected one plan line in {lines:?}");
    assert!(
        !lines.iter().any(|l| l.starts_with("run")),
        "plan must not start a run: {lines:?}"
    );
    assert!(
        fx.task().is_file(),
        "the task file must stay in the backlog"
    );
}

#[test]
fn missing_task_file_stops_with_status_2_naming_the_path() {
    let fx = Fixture::new("missing", 0);
    let out = run_script(&fx, &["selfhost/backlog/missing.md"], &[]);
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert!(
        stderr(&out).contains("selfhost/backlog/missing.md"),
        "{out:?}"
    );
    assert!(logged_lines(&fx).is_empty(), "the stand-in must not run");
}

#[test]
fn disk_preflight_refuses_when_free_space_is_below_the_minimum() {
    let fx = Fixture::new("space", 0);
    let out = run_script(&fx, &[], &[("SWARM_SELFHOST_MIN_FREE_GB", "100000000")]);
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert!(
        stderr(&out).contains("SWARM_SELFHOST_MIN_FREE_GB"),
        "{out:?}"
    );
    assert!(logged_lines(&fx).is_empty(), "the stand-in must not run");
}

#[test]
fn disk_preflight_rejects_a_minimum_that_is_not_a_number() {
    let fx = Fixture::new("space-abc", 0);
    let out = run_script(&fx, &[], &[("SWARM_SELFHOST_MIN_FREE_GB", "abc")]);
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert!(stderr(&out).contains("abc"), "{out:?}");
    assert!(logged_lines(&fx).is_empty(), "the stand-in must not run");
}

#[test]
fn sandbox_value_other_than_0_or_1_is_refused() {
    let fx = Fixture::new("sandbox", 0);
    let out = run_script(&fx, &[], &[("SWARM_SELFHOST_SANDBOX", "2")]);
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert!(stderr(&out).contains("SWARM_SELFHOST_SANDBOX"), "{out:?}");
    assert!(logged_lines(&fx).is_empty(), "the stand-in must not run");
}

#[test]
fn checkout_on_another_branch_is_refused() {
    let fx = Fixture::new("branch", 0);
    git(&fx.repo, &["checkout", "-q", "-b", "feature/other"]);
    let out = run_script(&fx, &[], &[]);
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert!(stderr(&out).contains("feature/other"), "{out:?}");
    assert!(logged_lines(&fx).is_empty(), "the stand-in must not run");
}

#[test]
fn checkout_with_an_uncommitted_change_is_refused() {
    let fx = Fixture::new("dirty", 0);
    fs::write(fx.repo.join("swarm.toml"), "# local edit\n").unwrap();
    let out = run_script(&fx, &[], &[]);
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert!(stderr(&out).contains("uncommitted changes"), "{out:?}");
    assert!(logged_lines(&fx).is_empty(), "the stand-in must not run");
}

#[test]
fn successful_run_archives_its_task_files_in_one_commit() {
    let fx = Fixture::new("success", 0);
    let out = run_script(&fx, &[], &[]);
    assert!(out.status.success(), "{out:?}");

    let lines = logged_lines(&fx);
    let run = lines
        .iter()
        .find(|l| l.starts_with("run "))
        .unwrap_or_else(|| panic!("no run line in {lines:?}"));
    assert!(run.contains("--train"), "{run}");
    assert!(run.contains("--auto-merge"), "{run}");
    assert!(
        run.contains("--final-check") && run.contains("scripts/check-self-host.sh"),
        "{run}"
    );
    assert!(
        run.contains(fx.task().to_str().unwrap()),
        "the task file path must be passed: {run}"
    );
    let (_, worker) = run
        .split_once(" -- ")
        .unwrap_or_else(|| panic!("no worker command after `--`: {run}"));
    assert!(worker.contains("--model haiku"), "{run}");

    assert!(!fx.task().exists(), "the backlog task must be moved");
    assert!(fx.repo.join("selfhost/landed/example.md").is_file());
    assert_eq!(git(&fx.repo, &["status", "--porcelain"]), "");
    let subject = git(&fx.repo, &["log", "-1", "--format=%s"]);
    assert!(
        subject.starts_with("Archive 1 landed self-host task(s)"),
        "{subject}"
    );
}

#[test]
fn failed_run_keeps_its_task_files_and_names_resume() {
    let fx = Fixture::new("failure", 3);
    let head_before = git(&fx.repo, &["rev-parse", "HEAD"]);
    let out = run_script(&fx, &[], &[]);
    assert_eq!(out.status.code(), Some(3), "{out:?}");

    assert!(
        logged_lines(&fx).iter().any(|l| l.starts_with("run ")),
        "the stand-in must have been asked to run"
    );
    assert!(fx.task().is_file(), "a failed run must not move the task");
    assert_eq!(git(&fx.repo, &["rev-parse", "HEAD"]), head_before);
    assert!(stderr(&out).contains("resume"), "{out:?}");
}

#[test]
fn resume_merges_the_real_retry_before_archiving_backlog_tasks() {
    let fx = Fixture::new("retry", 0);
    let binary = env!("CARGO_BIN_EXE_swarm");
    let marker = fx.home.join("ready");
    fs::create_dir_all(&fx.home).unwrap();
    let dir = fx.runs.join("original");
    fs::create_dir_all(&fx.runs).unwrap();
    let mut cmd = Command::new(binary);
    apply_git_env(&mut cmd);
    let out = cmd
        .current_dir(&fx.repo)
        .env("SWARM_HOME", &fx.home)
        .args(["run", ".", "integration/selfhost-example"])
        .arg(&dir)
        .args([
            "--test",
            "true",
            "--auto-merge",
            "--final-check",
            "grep -qx fixed result.txt",
            "--no-slots",
            "--no-broker",
            "--no-governor",
        ])
        .arg(fx.task())
        .args([
            "--",
            "sh",
            "-c",
            "cat >/dev/null; test -f \"$1\" || exit 7; echo fixed > result.txt",
            "retry",
        ])
        .arg(&marker)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(dir.join("run-manifest.tsv").exists(), "{out:?}");
    fs::write(&marker, "ready").unwrap();
    let out = run_script(
        &fx,
        &["--resume", dir.to_str().unwrap()],
        &[("SWARM_BIN", binary)],
    );
    assert!(out.status.success(), "{out:?}");
    assert_eq!(git(&fx.repo, &["show", "main^:result.txt"]), "fixed");
    assert!(fx.repo.join("selfhost/landed/example.md").is_file());
    assert_eq!(git(&fx.repo, &["status", "--porcelain"]), "");
}

#[test]
fn resume_refuses_a_foreign_checkout_or_a_success_without_a_publication() {
    let fx = Fixture::new("no-merge", 0);
    fs::create_dir_all(&fx.runs).unwrap();
    let manifest = fx.runs.join("run-manifest.tsv");
    let args = ["--resume", fx.runs.to_str().unwrap()];
    for repo in [&fx.home, &fx.repo] {
        fs::write(
            &manifest,
            format!("repo\t{}\ntask\t{}\n", repo.display(), fx.task().display()),
        )
        .unwrap();
        let out = run_script(&fx, &args, &[]);
        assert_eq!(out.status.code(), Some(2), "{out:?}");
        if repo == &fx.home {
            assert!(logged_lines(&fx).is_empty());
            assert!(stderr(&out).contains("belongs to"), "{out:?}");
        } else {
            assert!(stderr(&out).contains("Nothing was archived"), "{out:?}");
        }
        assert!(fx.task().is_file());
    }
}

#[test]
fn codex_runner_rejects_invalid_runner_and_missing_codex_bin() {
    let fx = Fixture::new("codex-err", 0);
    let bogus = run_script(&fx, &[], &[("SWARM_SELFHOST_RUNNER", "bogus")]);
    assert_eq!(bogus.status.code(), Some(2), "{bogus:?}");
    let err = stderr(&bogus);
    assert!(
        err.contains("SWARM_SELFHOST_RUNNER") && err.contains("bogus"),
        "{err}"
    );
    assert!(logged_lines(&fx).is_empty());

    let missing = run_script(
        &fx,
        &[],
        &[
            ("SWARM_SELFHOST_RUNNER", "codex"),
            ("CODEX_BIN", "/nonexistent/codex-bin"),
        ],
    );
    assert_eq!(missing.status.code(), Some(2), "{missing:?}");
    let err = stderr(&missing);
    assert!(err.contains("CODEX_BIN"), "{err}");
    assert!(logged_lines(&fx).is_empty());
}

#[test]
fn codex_runner_dispatches_codex_with_default_model_and_archives_on_success() {
    let fx = Fixture::new("codex-ok", 0);
    let out = run_script(
        &fx,
        &[],
        &[
            ("SWARM_SELFHOST_RUNNER", "codex"),
            ("CODEX_BIN", "/bin/sh"),
            ("CLAUDE_BIN", "/nonexistent/claude"),
        ],
    );
    assert!(out.status.success(), "{out:?}");
    let lines = logged_lines(&fx);
    assert_eq!(lines.len(), 1, "{lines:?}");
    let run_line = &lines[0];
    assert!(run_line.contains("-- /bin/sh -a never exec"), "{run_line}");
    assert!(
        run_line.contains("--final-check") && run_line.contains("scripts/check-self-host.sh"),
        "{run_line}"
    );
    assert!(run_line.contains("--skip-git-repo-check"), "{run_line}");
    assert!(
        !run_line
            .split_whitespace()
            .any(|arg| matches!(arg, "-m" | "--model")),
        "{run_line}"
    );
    assert!(run_line.contains("--sandbox workspace-write"), "{run_line}");
    assert!(run_line.contains("--add-dir"), "{run_line}");
    assert!(fx.repo.join("selfhost/landed/example.md").is_file());
    assert!(!fx.task().exists());
}

#[test]
fn codex_effort_defaults_to_planner() {
    let fx = Fixture::new("codex-effort-default", 0);
    let out = run_script(
        &fx,
        &[],
        &[("SWARM_SELFHOST_RUNNER", "codex"), ("CODEX_BIN", "/bin/sh")],
    );
    assert!(out.status.success(), "{out:?}");
    let run = logged_lines(&fx)
        .into_iter()
        .next()
        .expect("run was not logged");
    let runner = run.split_once(" -- ").expect("runner argv missing").1;
    assert!(!runner.contains("model_reasoning_effort"), "{runner}");
    assert!(runner.ends_with(" -"), "final stdin dash missing: {runner}");
}

#[test]
fn codex_effort_forwards_explicit_level() {
    let fx = Fixture::new("codex-effort-high", 0);
    let out = run_script(
        &fx,
        &[],
        &[
            ("SWARM_SELFHOST_RUNNER", "codex"),
            ("CODEX_BIN", "/bin/sh"),
            ("SWARM_SELFHOST_MODEL", "account-model"),
            ("SWARM_SELFHOST_EFFORT", "high"),
        ],
    );
    assert!(out.status.success(), "{out:?}");
    let run = logged_lines(&fx)
        .into_iter()
        .next()
        .expect("run was not logged");
    let runner = run.split_once(" -- ").expect("runner argv missing").1;
    assert_eq!(runner.matches("-m account-model").count(), 1, "{runner}");
    assert_eq!(
        runner.matches("-c model_reasoning_effort=\"high\"").count(),
        1,
        "{runner}"
    );
    assert!(runner.ends_with(" -"), "final stdin dash missing: {runner}");
}
