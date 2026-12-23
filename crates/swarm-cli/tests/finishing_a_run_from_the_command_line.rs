//! What a user does after `swarm run` or `swarm goal` returns: look at the
//! run without naming it, merge the review branch so the merge can be undone,
//! undo it, and resume a run whose runner or merge did not work out.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

struct Scratch(PathBuf);

impl Scratch {
    fn new(label: &str) -> Self {
        let id = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("swarm-fin-{}-{id}-{label}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        Self(dir.canonicalize().unwrap())
    }

    /// A repository on `main` with one commit.
    fn repo(&self) -> PathBuf {
        let repo = self.0.join("repo");
        fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["config", "user.name", "Test"]);
        git(&repo, &["config", "user.email", "test@localhost"]);
        git(&repo, &["config", "commit.gpgsign", "false"]);
        fs::write(repo.join("base.txt"), "base\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-qm", "base"]);
        repo
    }

    /// A task file whose text is the shell script the `sh -se` runner runs.
    fn task(&self, name: &str, script: &str) -> PathBuf {
        let path = self.0.join(name);
        fs::write(&path, script).unwrap();
        path
    }

    /// `swarm`, started in the scratch directory with a private `SWARM_HOME`
    /// and no runner or merge preference from the developer's environment.
    fn swarm(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_swarm"));
        cmd.current_dir(&self.0)
            .env("SWARM_HOME", self.0.join("swarm-home"))
            .env_remove("SWARM_DEFAULT_RUNNER");
        cmd
    }

    fn run(&self, args: &[&str]) -> Output {
        self.swarm().args(args).output().unwrap()
    }

    /// `swarm run repo <branch> <run-dir> true [options] <task>... -- sh -se`.
    fn run_tasks(&self, branch: &str, dir: &str, options: &[&str], tasks: &[&Path]) -> Output {
        self.swarm()
            .args(["run", "repo", branch, dir, "true"])
            .args(options)
            .args(tasks)
            .args(["--", "sh", "-se"])
            .output()
            .unwrap()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn git(repo: &Path, args: &[&str]) -> String {
    let out = swarm_queue::process::git_command(repo)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn merge_lands_a_review_branch_and_rollback_undoes_it() {
    let tmp = Scratch::new("merge");
    let repo = tmp.repo();
    let base = git(&repo, &["rev-parse", "HEAD"]);
    let task = tmp.task("one", "echo one > one.txt");
    let out = tmp.run_tasks("review/one", "run", &[], &[&task]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), base);

    // A branch cannot be merged into itself, and a missing one is named.
    let itself = tmp.run(&["merge", "repo", "main"]);
    assert_eq!(itself.status.code(), Some(1), "{itself:?}");
    assert!(
        stderr(&itself).contains("into itself"),
        "{}",
        stderr(&itself)
    );
    let missing = tmp.run(&["merge", "repo", "no/such"]);
    assert_eq!(missing.status.code(), Some(1), "{missing:?}");
    assert!(
        stderr(&missing).contains("branch 'no/such' does not exist"),
        "{}",
        stderr(&missing)
    );
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), base);

    // Uncommitted work in the checkout stops the merge.
    fs::write(repo.join("base.txt"), "edited\n").unwrap();
    let dirty = tmp.run(&["merge", "repo", "review/one", "--run", "run"]);
    assert_eq!(dirty.status.code(), Some(1), "{dirty:?}");
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), base);
    git(&repo, &["checkout", "--", "base.txt"]);

    let merged = tmp.run(&["merge", "repo", "review/one", "--run", "run"]);
    let said = stdout(&merged);
    assert_eq!(merged.status.code(), Some(0), "{}", stderr(&merged));
    assert!(
        said.contains("swarm rollback 'repo' refs/swarm/pre-merge/review-one"),
        "{said}"
    );
    assert_eq!(git(&repo, &["show", "main:one.txt"]), "one");
    assert_eq!(
        git(&repo, &["rev-parse", "refs/swarm/pre-merge/review-one"]),
        base
    );
    // The run now has a merge record, so inspect reports the merge.
    assert!(tmp.0.join("run/auto-merge.json").is_file());

    // A ref that does not exist lists the ones that do and says what a
    // rollback covers.
    let unknown = tmp.run(&["rollback", "repo", "no-such-merge"]);
    let said = stderr(&unknown);
    assert_eq!(unknown.status.code(), Some(1), "{unknown:?}");
    assert!(said.contains("rollback ref not found"), "{said}");
    assert!(said.contains("plain `git merge`"), "{said}");
    assert!(
        said.contains("\n  refs/swarm/pre-merge/review-one"),
        "{said}"
    );

    let undone = tmp.run(&["rollback", "repo", "refs/swarm/pre-merge/review-one"]);
    assert_eq!(undone.status.code(), Some(0), "{}", stderr(&undone));
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), base);
    // Where the tip went is said once.
    let all = format!("{}{}", stdout(&undone), stderr(&undone));
    assert_eq!(
        all.matches("refs/swarm/pre-rollback/review-one at").count()
            + all
                .matches("saved at refs/swarm/pre-rollback/review-one")
                .count(),
        1,
        "{all}"
    );
}

#[test]
fn merge_checks_the_run_before_recording_an_attempt() {
    let tmp = Scratch::new("merge-record");
    let repo = tmp.repo();
    let base = git(&repo, &["rev-parse", "HEAD"]);
    let task = tmp.task("one", "echo one > one.txt");
    assert!(tmp
        .run_tasks("review/one", "run", &[], &[&task])
        .status
        .success());
    git(&repo, &["branch", "other", "review/one"]);
    let manifest = tmp.0.join("run/run-manifest.tsv");
    let original = fs::read(&manifest).unwrap();
    let wrong = tmp.run(&["merge", "repo", "other", "--run", "run"]);
    assert!(
        !wrong.status.success() && stderr(&wrong).contains("other"),
        "{wrong:?}"
    );
    assert_eq!(fs::read(&manifest).unwrap(), original);

    let merge = || tmp.run(&["merge", "repo", "review/one", "--run", "run"]);
    let results = tmp.0.join("run/results.tsv");
    let saved = fs::read(&results).unwrap();
    fs::remove_file(&results).unwrap();
    assert!(stderr(&merge()).contains("results.tsv"));
    fs::write(&results, saved).unwrap();
    for (key, value, expected) in [
        ("branch_final_check", "failed", "final check"),
        ("goal_session", "goal-123", "branch-only"),
    ] {
        fs::write(&manifest, &original).unwrap();
        swarm_queue::lifecycle::save_manifest_extra(&tmp.0.join("run"), key, value).unwrap();
        let out = merge();
        assert!(
            !out.status.success() && stderr(&out).contains(expected),
            "{out:?}"
        );
    }
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), base);
    assert!(!tmp.0.join("run/auto-merge.json").exists());
}

#[test]
fn merge_without_a_run_refuses_to_combine_diverged_branches_unchecked() {
    let tmp = Scratch::new("merge-diverged");
    let repo = tmp.repo();
    git(&repo, &["branch", "work"]);
    git(&repo, &["checkout", "-q", "work"]);
    fs::write(repo.join("work.txt"), "work\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-qm", "work"]);
    git(&repo, &["checkout", "-q", "main"]);
    fs::write(repo.join("main.txt"), "main\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-qm", "main moved"]);
    let tip = git(&repo, &["rev-parse", "HEAD"]);

    let refused = tmp.run(&["merge", "repo", "work"]);
    let said = stderr(&refused);
    assert_eq!(refused.status.code(), Some(1), "{refused:?}");
    assert!(
        said.contains("--run <dir>") && said.contains("--final-check"),
        "{said}"
    );
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), tip);

    // A check that fails keeps both branches as they were.
    let failed = tmp.run(&["merge", "repo", "work", "--final-check", "false"]);
    assert_eq!(failed.status.code(), Some(1), "{failed:?}");
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), tip);
    git(&repo, &["rev-parse", "--verify", "refs/heads/work"]);

    let merged = tmp.run(&[
        "merge",
        "repo",
        "work",
        "--final-check",
        "test -f work.txt && test -f main.txt",
    ]);
    assert_eq!(merged.status.code(), Some(0), "{}", stderr(&merged));
    assert!(repo.join("work.txt").is_file() && repo.join("main.txt").is_file());
    assert_eq!(git(&repo, &["rev-parse", "refs/swarm/pre-merge/work"]), tip);
}

#[test]
fn inspect_and_next_use_the_latest_run_recorded_for_the_repository() {
    let tmp = Scratch::new("latest");
    let repo = tmp.repo();
    let nothing = tmp
        .swarm()
        .current_dir(&repo)
        .args(["inspect", "."])
        .output()
        .unwrap();
    assert!(
        stdout(&nothing).contains("No runs selected"),
        "{}",
        stdout(&nothing)
    );

    let first = tmp.task("first", "echo first > first.txt");
    let second = tmp.task("second", "echo second > second.txt");
    // The repository is named relatively; the registry keeps it absolute.
    assert!(tmp
        .run_tasks("review/first", "run-first", &[], &[&first])
        .status
        .success());
    assert!(tmp
        .run_tasks("review/second", "run-second", &[], &[&second])
        .status
        .success());
    let registry = fs::read_to_string(tmp.0.join("swarm-home/runs.tsv")).unwrap();
    for line in registry.lines() {
        assert_eq!(
            line.split('\t').nth(1),
            Some(repo.to_str().unwrap()),
            "{registry}"
        );
    }

    let latest = tmp.0.join("run-second");
    for command in ["inspect", "next"] {
        // From inside the repository, as `.`.
        let out = tmp
            .swarm()
            .current_dir(&repo)
            .args([command, "."])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
        assert!(
            stderr(&out).contains(&format!(
                "using the most recent run recorded for this repository, {}",
                latest.display()
            )),
            "{}",
            stderr(&out)
        );
        assert!(stdout(&out).contains("review/second"), "{}", stdout(&out));
        assert!(!stdout(&out).contains("review/first"), "{}", stdout(&out));
    }
    // An explicit --run is used as given, without the note.
    let chosen = tmp.run(&["inspect", "repo", "--run", "run-first"]);
    assert!(
        stdout(&chosen).contains("review/first"),
        "{}",
        stdout(&chosen)
    );
    assert!(
        !stderr(&chosen).contains("most recent run"),
        "{}",
        stderr(&chosen)
    );
}

#[test]
fn resume_says_which_run_directory_is_wrong_and_why() {
    let tmp = Scratch::new("resume-errors");
    tmp.repo();
    let absent = tmp.run(&["resume", "no-such-run"]);
    assert_eq!(absent.status.code(), Some(1), "{absent:?}");
    assert!(
        stderr(&absent).contains("run directory no-such-run does not exist"),
        "{}",
        stderr(&absent)
    );

    fs::create_dir(tmp.0.join("notes")).unwrap();
    let not_a_run = tmp.run(&["resume", "notes"]);
    assert_eq!(not_a_run.status.code(), Some(1), "{not_a_run:?}");
    assert!(
        stderr(&not_a_run).contains("notes is not a run directory"),
        "{}",
        stderr(&not_a_run)
    );
    // Nothing was created inside a directory that is not a run.
    assert_eq!(fs::read_dir(tmp.0.join("notes")).unwrap().count(), 0);

    let task = tmp.task("one", "echo one > one.txt");
    let baseline = tmp
        .swarm()
        .args(["run", "repo", "review/base", "run-base", "false"])
        .arg(&task)
        .args(["--", "sh", "-se"])
        .output()
        .unwrap();
    assert_eq!(baseline.status.code(), Some(1), "{baseline:?}");
    let stopped = tmp.run(&["resume", "run-base"]);
    let said = stderr(&stopped);
    assert_eq!(stopped.status.code(), Some(1), "{stopped:?}");
    assert!(said.contains("stopped before any task started"), "{said}");
    assert!(said.contains("run-base/run-manifest.tsv"), "{said}");
    assert!(said.contains("`swarm run` again"), "{said}");
    assert!(!said.contains("os error"), "{said}");
}

#[test]
fn resume_takes_a_runner_that_replaces_a_broken_one() {
    let tmp = Scratch::new("resume-runner");
    let repo = tmp.repo();
    let task = tmp.task("one", "echo one > one.txt");
    // `sh` starts, but the script it is told to run does not exist.
    let broken = tmp
        .swarm()
        .args(["run", "repo", "review/one", "run", "true"])
        .arg(&task)
        .args(["--", "sh", "no-such-agent.sh"])
        .output()
        .unwrap();
    assert_eq!(broken.status.code(), Some(1), "{broken:?}");

    let empty = tmp.run(&["resume", "run", "--"]);
    assert_eq!(empty.status.code(), Some(2), "{empty:?}");
    assert!(
        stderr(&empty).contains("no runner command after '--'"),
        "{}",
        stderr(&empty)
    );
    assert!(!tmp.0.join("run-resume").exists());

    let fixed = tmp.run(&["resume", "run", "--", "sh", "-se"]);
    assert_eq!(fixed.status.code(), Some(0), "{}", stderr(&fixed));
    assert_eq!(git(&repo, &["show", "review/one-resume:one.txt"]), "one");
    // The replacement is what a later resume would start.
    let manifest = fs::read_to_string(tmp.0.join("run-resume/run-manifest.tsv")).unwrap();
    assert!(manifest.contains("runner\tsh\t-se\n"), "{manifest}");
}

#[test]
fn resume_does_not_merge_for_the_first_runs_auto_merge_and_says_how_to() {
    let tmp = Scratch::new("resume-merge");
    let repo = tmp.repo();
    let base = git(&repo, &["rev-parse", "HEAD"]);
    let marker = tmp.0.join("second-try");
    // Fails the first time it runs and works the second.
    let flaky = tmp.task(
        "flaky",
        &format!(
            "if [ ! -f '{0}' ]; then : > '{0}'; exit 3; fi\necho done > flaky.txt\n",
            marker.display()
        ),
    );
    let first = tmp.run_tasks(
        "review/flaky",
        "run",
        &["--auto-merge", "--final-check", "grep -qx done flaky.txt"],
        &[&flaky],
    );
    assert_eq!(first.status.code(), Some(1), "{first:?}");
    assert!(
        stderr(&first).contains("skipping --auto-merge"),
        "{}",
        stderr(&first)
    );

    let resumed = tmp.run(&["resume", "run"]);
    let said = stderr(&resumed);
    assert_eq!(resumed.status.code(), Some(0), "{said}");
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), base, "resume merged");
    let command = format!(
        "swarm merge '{}' 'review/flaky-resume' --run 'run-resume'",
        repo.display()
    );
    assert!(said.contains("started with --auto-merge"), "{said}");
    assert!(said.contains(&command), "{said}");

    // The printed command does the merge.
    let merged = tmp.run(&[
        "merge",
        repo.to_str().unwrap(),
        "review/flaky-resume",
        "--run",
        "run-resume",
    ]);
    assert_eq!(merged.status.code(), Some(0), "{}", stderr(&merged));
    assert_eq!(git(&repo, &["show", "main:flaky.txt"]), "done");
}

#[test]
fn resume_on_the_first_directory_follows_the_chain_of_resumes() {
    let tmp = Scratch::new("resume-chain");
    tmp.repo();
    let tries = tmp.0.join("tries");
    // Fails on its first two runs and works on the third.
    let stubborn = tmp.task(
        "stubborn",
        &format!(
            "echo x >> '{0}'\n[ \"$(wc -l < '{0}')\" -ge 3 ] || exit 3\necho done > done.txt\n",
            tries.display()
        ),
    );
    let first = tmp.run_tasks("review/chain", "run", &[], &[&stubborn]);
    assert_eq!(first.status.code(), Some(1), "{first:?}");
    assert_eq!(tmp.run(&["resume", "run"]).status.code(), Some(1));
    let third = tmp.run(&["resume", "run-resume"]);
    assert_eq!(third.status.code(), Some(0), "{}", stderr(&third));

    let again = tmp.run(&["resume", "run"]);
    let said = stderr(&again);
    assert_eq!(again.status.code(), Some(1), "{again:?}");
    assert!(said.contains("the latest is run-resume-resume"), "{said}");
    assert!(said.contains("(review/chain-resume-resume)"), "{said}");
    assert!(said.contains("All tasks are complete"), "{said}");
    assert!(!said.contains("Tasks are still pending"), "{said}");
    assert!(!tmp.0.join("run-resume-resume-resume").exists());
}

/// A stand-in for Claude Code that records its arguments and answers as a
/// planner. No model is ever started.
fn fake_claude(tmp: &Scratch) -> PathBuf {
    let bin = tmp.0.join("bin");
    fs::create_dir(&bin).unwrap();
    let claude = bin.join("claude");
    fs::write(
        &claude,
        format!(
            "#!/bin/sh\necho \"$@\" > '{}/claude-args'\ncat >/dev/null\ncat <<'END'\n\
             === TASK: one ===\n---\nname: one\ndepends_on: []\nmodel: opus\n---\nWrite one.\n\
             === TASK: two ===\n---\nname: two\ndepends_on: []\n---\nWrite two.\nEND\n",
            tmp.0.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&claude, fs::Permissions::from_mode(0o755)).unwrap();
    bin
}

#[test]
fn goal_sets_the_model_and_effort_of_the_built_in_runner_and_names_them() {
    let tmp = Scratch::new("goal-model");
    tmp.repo();
    let bin = fake_claude(&tmp);
    let home = tmp.0.join("home");
    fs::create_dir(&home).unwrap();
    let goal = |extra: &[&str]| {
        tmp.swarm()
            .env("HOME", &home)
            .env(
                "PATH",
                super::fixture_path::fixture_path(&format!("{}:/usr/bin:/bin", bin.display())),
            )
            .args(["goal", "add two files", "repo"])
            .args(extra)
            .output()
            .unwrap()
    };

    let out = goal(&["--out-dir", "plan", "--model", "haiku", "--effort", "low"]);
    let said = stderr(&out);
    assert_eq!(out.status.code(), Some(0), "{said}");
    let args = fs::read_to_string(tmp.0.join("claude-args")).unwrap();
    assert!(args.contains("--model haiku --effort low "), "{args}");
    let planned = fs::read_to_string(tmp.0.join("plan/01-one.md")).unwrap();
    assert!(
        planned.contains("model: haiku") && !planned.contains("opus"),
        "{planned}"
    );
    assert!(
        said.contains(&format!("Claude Code ({})", bin.join("claude").display()))
            && said.contains("model haiku, effort low"),
        "{said}"
    );

    // Without the options the defaults are used, and still named.
    let out = goal(&["--out-dir", "plan-default"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let args = fs::read_to_string(tmp.0.join("claude-args")).unwrap();
    assert!(args.contains("--model sonnet --effort medium "), "{args}");
    assert!(
        stderr(&out).contains("model sonnet, effort medium"),
        "{}",
        stderr(&out)
    );

    // They belong to the built-in runner only.
    fs::remove_file(tmp.0.join("claude-args")).unwrap();
    let explicit = goal(&[
        "--out-dir",
        "p3",
        "--model",
        "haiku",
        "--",
        "sh",
        "-c",
        "true",
    ]);
    assert_eq!(explicit.status.code(), Some(2), "{explicit:?}");
    assert!(
        stderr(&explicit).contains("cannot be combined with a runner after '--'"),
        "{}",
        stderr(&explicit)
    );
    let configured = tmp
        .swarm()
        .env("HOME", &home)
        .env(
            "PATH",
            super::fixture_path::fixture_path(&format!("{}:/usr/bin:/bin", bin.display())),
        )
        .env("SWARM_DEFAULT_RUNNER", "sh -c true")
        .args(["goal", "add two files", "repo", "--out-dir", "p4"])
        .args(["--effort", "high"])
        .output()
        .unwrap();
    assert_eq!(configured.status.code(), Some(1), "{configured:?}");
    assert!(
        stderr(&configured).contains("SWARM_DEFAULT_RUNNER (sh)"),
        "{}",
        stderr(&configured)
    );
    let bad = goal(&["--effort", "enormous"]);
    assert_eq!(bad.status.code(), Some(2), "{bad:?}");
    assert!(
        stderr(&bad).contains("--effort needs low, medium, high, xhigh or max"),
        "{}",
        stderr(&bad)
    );
    // None of the refused commands started a planner.
    assert!(!tmp.0.join("claude-args").exists());
}

#[test]
fn a_failed_planner_is_named_with_the_end_of_its_output() {
    let tmp = Scratch::new("planner-fails");
    tmp.repo();
    let silent = tmp.run(&[
        "goal",
        "add a file",
        "repo",
        "--out-dir",
        "plan",
        "--",
        "sh",
        "-c",
        "exit 1",
    ]);
    let said = stderr(&silent);
    assert_eq!(silent.status.code(), Some(1), "{silent:?}");
    assert!(said.contains("the runner given after '--': sh"), "{said}");
    assert!(
        said.contains("the planner failed (exit status: 1): sh was started"),
        "{said}"
    );
    assert!(said.contains("it printed nothing"), "{said}");
    assert!(said.contains("SWARM_DEFAULT_RUNNER"), "{said}");

    let loud = tmp.run(&[
        "goal",
        "add a file",
        "repo",
        "--out-dir",
        "plan",
        "--",
        "sh",
        "-c",
        "echo not signed in >&2; exit 4",
    ]);
    let said = stderr(&loud);
    assert_eq!(loud.status.code(), Some(1), "{loud:?}");
    assert!(
        said.contains("its output ended with:\nnot signed in"),
        "{said}"
    );
}
