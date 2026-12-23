//! Verified work must never be lost or reported as delivered when it was not:
//! pruning, publication conflicts, staged tips, rollback and resume.
#![cfg(unix)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

struct Scratch(PathBuf);

impl Scratch {
    fn new(label: &str) -> Self {
        let id = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("swarm-rec-{}-{id}-{label}", std::process::id()));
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

    fn task(&self, name: &str, script: &str) -> PathBuf {
        let path = self.0.join(name);
        fs::write(&path, script).unwrap();
        path
    }

    fn swarm(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_swarm"));
        cmd.current_dir(&self.0)
            .env("SWARM_HOME", self.0.join("swarm-home"));
        cmd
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

fn commit(repo: &Path, file: &str, body: &str, message: &str) -> String {
    fs::write(repo.join(file), body).unwrap();
    git(repo, &["add", "--", file]);
    git(repo, &["commit", "-qm", message]);
    git(repo, &["rev-parse", "HEAD"])
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn prune_workspaces_keeps_a_run_that_is_not_finished_and_published() {
    // One task lands; the other fails the gate and still needs `swarm resume`.
    let partial = Scratch::new("prune-partial");
    let repo = partial.repo();
    let out = partial
        .swarm()
        .args([
            "run",
            "repo",
            "integration/partial",
            "run",
            "! test -f bad.txt",
        ])
        .arg("--prune-workspaces")
        .arg(partial.task("good", "echo good > good.txt"))
        .arg(partial.task("bad", "echo bad > bad.txt"))
        .args(["--", "sh", "-se"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let run = partial.0.join("run");
    assert!(
        run.join("objects.git").is_dir(),
        "a partial run must keep its object store: {}",
        stderr(&out)
    );
    let said = stderr(&out);
    assert!(said.contains("--prune-workspaces skipped"), "{said}");
    assert!(said.contains("1 of 2 tasks have not landed"), "{said}");
    assert_eq!(
        git(&repo, &["show", "integration/partial:good.txt"]),
        "good"
    );

    // A finished, published run is pruned, and its work stays on the branch.
    let green = Scratch::new("prune-green");
    let repo = green.repo();
    let out = green
        .swarm()
        .args(["run", "repo", "integration/green", "run", "true"])
        .arg("--prune-workspaces")
        .arg(green.task("good", "echo good > good.txt"))
        .args(["--", "sh", "-se"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let run = green.0.join("run");
    assert!(!run.join("objects.git").exists());
    assert!(!run.join("agent-1/tree").exists());
    assert!(run.join("results.tsv").is_file());
    assert!(!stderr(&out).contains("skipped"), "{}", stderr(&out));
    assert_eq!(git(&repo, &["show", "integration/green:good.txt"]), "good");
}

#[test]
fn a_publication_conflict_keeps_the_verified_work_and_is_not_complete() {
    let tmp = Scratch::new("conflict");
    let repo = tmp.repo();
    let go = tmp.0.join("go");
    // The worker waits until `main` has moved underneath the run. Its change
    // passes alone, but not together with what landed on `main` meanwhile.
    let task = tmp.task(
        "task",
        &format!(
            "while [ ! -f '{}' ]; do sleep 0.05; done\necho mine > mine.txt\n",
            go.display()
        ),
    );
    let child = tmp
        .swarm()
        .args(["run", "repo", "main", "run"])
        .arg("! { test -f poison.txt && test -f mine.txt; }")
        .args(["--publish-policy", "ff-clean", "--prune-workspaces"])
        .arg(&task)
        .args(["--", "sh", "-se"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let run = tmp.0.join("run");
    let deadline = Instant::now() + Duration::from_secs(60);
    while !run.join("agent-1").exists() {
        assert!(Instant::now() < deadline, "the run never started a worker");
        thread::sleep(Duration::from_millis(20));
    }
    let outside = commit(&repo, "poison.txt", "poison\n", "outside change");
    fs::write(&go, "").unwrap();
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");

    // Nothing broken reached main, and the verified commit is not stranded.
    assert_eq!(git(&repo, &["rev-parse", "main"]), outside);
    // The ref is named for this run directory, not just its basename: an
    // unrelated run that is also called `run` gets a different name.
    let refs = git(
        &repo,
        &[
            "for-each-ref",
            "--format=%(refname)",
            "refs/swarm/unpublished/",
        ],
    );
    let kept = refs.trim();
    let id = kept
        .strip_prefix("refs/swarm/unpublished/run-")
        .unwrap_or_else(|| panic!("unexpected unpublished ref name: {refs:?}"));
    assert!(
        id.len() == 8 && id.bytes().all(|b| b.is_ascii_hexdigit()),
        "{kept}"
    );
    assert_eq!(git(&repo, &["show", &format!("{kept}:mine.txt")]), "mine");
    let tip = git(&repo, &["rev-parse", kept]);
    let results = fs::read_to_string(run.join("results.tsv")).unwrap();
    assert!(
        results.contains(&format!("# conflict\t{kept}\t{tip}\t")),
        "{results}"
    );
    let said = stderr(&out);
    assert!(
        said.contains(kept) && said.contains("Nothing was published"),
        "{said}"
    );
    // The run still depends on its records, so pruning was refused.
    assert!(run.join("objects.git").is_dir());
    assert!(said.contains("--prune-workspaces skipped"), "{said}");
    assert!(said.contains("publication ended in a conflict"), "{said}");

    // Every task is verified, yet the run is not complete.
    let resumed = tmp.swarm().args(["resume", "run"]).output().unwrap();
    assert_eq!(resumed.status.code(), Some(1), "{resumed:?}");
    assert!(
        !stdout(&resumed).contains("complete"),
        "{}",
        stdout(&resumed)
    );
    let said = stderr(&resumed);
    assert!(said.contains("the run is not complete"), "{said}");
    assert!(said.contains(kept) && said.contains(&tip), "{said}");

    let inspect = tmp
        .swarm()
        .args(["inspect", "repo", "--run", "run"])
        .output()
        .unwrap();
    let text = stdout(&inspect);
    assert!(inspect.status.success(), "{inspect:?}");
    assert!(
        text.contains("the run is not complete") && text.contains(kept),
        "{text}"
    );
    let next = tmp
        .swarm()
        .args(["next", "repo", "--run", "run"])
        .output()
        .unwrap();
    let text = stdout(&next);
    assert!(next.status.success(), "{next:?}");
    assert!(
        text.contains("publication conflict") && text.contains(kept),
        "{text}"
    );
    assert!(!text.contains("Goal satisfied"), "{text}");
}

/// A run directory whose only task failed its gate, written by hand.
fn failed_run(tmp: &Scratch, repo: &Path) -> PathBuf {
    let run = tmp.0.join("run");
    fs::create_dir(&run).unwrap();
    let base = git(repo, &["rev-parse", "HEAD"]);
    fs::write(
        run.join("run-manifest.tsv"),
        format!(
            "repo\t{}\nbranch\tintegration/x\nbase\t{base}\ntest\ttrue\nrunner\tsh\t-se\ntasks\t1\ntask\t{}\n",
            repo.display(),
            tmp.task("task", "echo x > x.txt").display()
        ),
    )
    .unwrap();
    fs::write(
        run.join("results.tsv"),
        format!("# base\t{base}\nagent-1\ttests_failed\n# published\trefs/heads/integration/x\t{base}\tverified_tip={base}\n"),
    )
    .unwrap();
    run
}

#[test]
fn resume_refuses_a_run_directory_that_is_in_use() {
    use swarm_workspace::disk::try_lock_slot;

    let tmp = Scratch::new("resume-live");
    let repo = tmp.repo();
    let run = failed_run(&tmp, &repo);
    let resume = || tmp.swarm().args(["resume", "run"]).output().unwrap();

    // The original run is still going: it holds its queue lock.
    let queue = run.join(".activity-queue");
    fs::create_dir(&queue).unwrap();
    let live = try_lock_slot(&queue).unwrap().expect("lock is free");
    let out = resume();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(stderr(&out).contains("is still active"), "{}", stderr(&out));
    assert!(!tmp.0.join("run-resume").exists());
    drop(live);

    // Another resume of the same directory is under way.
    let other = run.join(".activity-resume");
    fs::create_dir(&other).unwrap();
    let held = try_lock_slot(&other).unwrap().expect("lock is free");
    let out = resume();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(
        stderr(&out).contains("another `swarm resume`"),
        "{}",
        stderr(&out)
    );
    assert!(!tmp.0.join("run-resume").exists());
    drop(held);

    // With the directory free, the resume gets as far as starting its run.
    resume();
    assert!(tmp.0.join("run-resume/results.tsv").is_file());
}

#[test]
fn resume_rejects_a_damaged_manifest_instead_of_reporting_success() {
    let tmp = Scratch::new("resume-truncated");
    let repo = tmp.repo();
    let run = failed_run(&tmp, &repo);
    let manifest = run.join("run-manifest.tsv");
    let whole = fs::read_to_string(&manifest).unwrap();
    let before_tasks = whole.find("tasks\t").unwrap();
    for (damaged, expected) in [
        // An old-style manifest cut off before its task lines.
        (whole[..before_tasks].to_owned(), "lists no tasks"),
        // Cut between the task count and the task it announces.
        (
            whole[..whole.find("task\t").unwrap()].to_owned(),
            "is truncated",
        ),
        // Cut in the middle of a line.
        (whole[..whole.len() - 4].to_owned(), "is truncated"),
    ] {
        fs::write(&manifest, damaged).unwrap();
        let out = tmp.swarm().args(["resume", "run"]).output().unwrap();
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        assert!(stderr(&out).contains(expected), "{}", stderr(&out));
        assert!(!stdout(&out).contains("complete"), "{}", stdout(&out));
    }
}

#[test]
fn land_staged_names_every_pending_tip_and_drops_none() {
    let tmp = Scratch::new("land-staged");
    let repo = tmp.repo();
    let base = git(&repo, &["rev-parse", "HEAD"]);
    // Two runs left unrelated verified tips for `main`.
    git(&repo, &["checkout", "-q", "--detach"]);
    let first = commit(&repo, "first.txt", "1\n", "first run");
    git(&repo, &["checkout", "-q", "--detach", &base]);
    let second = commit(&repo, "second.txt", "2\n", "second run");
    git(&repo, &["checkout", "-q", "main"]);
    git(&repo, &["update-ref", "refs/swarm/staged/main", &first]);
    let other = "refs/swarm/staged-runs/run-b/main";
    git(&repo, &["update-ref", other, &second]);

    let out = tmp.swarm().args(["land-staged", "repo"]).output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(stdout(&out).contains(&format!("published main: {base} -> {first}")));
    let said = stderr(&out);
    assert!(
        said.contains("2 staged tips are waiting for main"),
        "{said}"
    );
    assert!(said.contains("1 more staged tip(s) for main"), "{said}");
    assert!(said.contains(&format!("{other} {second}")), "{said}");
    assert_eq!(git(&repo, &["rev-parse", "main"]), first);
    assert_eq!(git(&repo, &["rev-parse", other]), second);

    // The remaining tip cannot fast-forward: it is reported and kept.
    let out = tmp
        .swarm()
        .args(["land-staged", "repo", "--ref", other])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(stderr(&out).contains("diverged"), "{}", stderr(&out));
    assert_eq!(git(&repo, &["rev-parse", other]), second);
    assert_eq!(git(&repo, &["rev-parse", "main"]), first);
}

#[test]
fn rollback_cli_guards_the_branch_and_later_commits() {
    let tmp = Scratch::new("rollback");
    let repo = tmp.repo();
    let base = git(&repo, &["rev-parse", "HEAD"]);
    let out = tmp
        .swarm()
        .args([
            "run",
            "repo",
            "integration/work",
            "run",
            "true",
            "--auto-merge",
            "--final-check",
            "grep -qx feature feature.txt",
        ])
        .arg(tmp.task("task", "echo feature > feature.txt"))
        .args(["--", "sh", "-se"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let rollback_ref = "refs/swarm/pre-merge/integration-work";
    assert_eq!(git(&repo, &["rev-parse", rollback_ref]), base);
    let merged = git(&repo, &["rev-parse", "main"]);
    assert_ne!(merged, base);
    let rollback = |args: &[&str]| {
        tmp.swarm()
            .args(["rollback", "repo"])
            .args(args)
            .output()
            .unwrap()
    };

    // Not a rollback ref: any branch, or a revision expression.
    for bad in ["refs/heads/main", "refs/swarm/pre-merge/integration-work~1"] {
        let out = rollback(&[bad]);
        assert_eq!(out.status.code(), Some(1), "{bad}: {out:?}");
        assert!(
            stderr(&out).contains("is not a rollback ref"),
            "{}",
            stderr(&out)
        );
        assert_eq!(git(&repo, &["rev-parse", "main"]), merged);
    }

    let later = commit(&repo, "later.txt", "later\n", "work after the merge");
    let out = rollback(&[rollback_ref]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let said = stderr(&out);
    assert!(said.contains("work after the merge"), "{said}");
    assert!(said.contains("--discard-later-commits"), "{said}");
    assert_eq!(git(&repo, &["rev-parse", "main"]), later);

    let out = rollback(&[rollback_ref, "--discard-later-commits"]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(git(&repo, &["rev-parse", "main"]), base);
    let saved = "refs/swarm/pre-rollback/integration-work";
    assert!(stdout(&out).contains(saved), "{}", stdout(&out));
    assert_eq!(git(&repo, &["rev-parse", saved]), later);
}
