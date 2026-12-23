//! Moving-trunk sync: when trunk (a local branch or a remote one) advances
//! while a run is in flight, replay the integration commits on top of the new
//! tip and re-verify them before accepting the result.

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use crate::process::{
    checked, git, git_command, spawn_in_group, sync_commit_to_objects, wait_limited, RunContext,
};
use crate::publish::RebasedCandidate;

/// Which trunk to follow.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrunkSyncConfig {
    /// Remote name. Empty or `"."` means the local branch.
    pub remote: String,
    pub branch: String,
    /// Fetch from `remote` before reading the tip.
    pub fetch: bool,
}

impl TrunkSyncConfig {
    /// Parse `<remote>/<branch>` or a bare local `<branch>`. The first `/`
    /// separates the remote, so `origin/feature/x` is branch `feature/x`.
    pub fn parse(spec: &str) -> Result<Self, String> {
        let (remote, branch) = match spec.split_once('/') {
            Some((remote, branch)) => (remote, branch),
            None => ("", spec),
        };
        let invalid = |why: &str| Err(format!("invalid trunk spec {spec:?}: {why}"));
        if spec.contains('/') && remote.is_empty() {
            return invalid("empty remote name");
        }
        if remote.starts_with('-') || remote.chars().any(forbidden_ref_char) {
            return invalid("bad remote name");
        }
        if !valid_branch(branch) {
            return invalid("bad branch name");
        }
        Ok(Self {
            remote: remote.to_owned(),
            branch: branch.to_owned(),
            fetch: !remote.is_empty() && remote != ".",
        })
    }
}

fn forbidden_ref_char(ch: char) -> bool {
    ch.is_whitespace() || ch.is_control() || "~^:?*[\\".contains(ch)
}

fn valid_branch(branch: &str) -> bool {
    !branch.starts_with('-')
        && !branch.ends_with('.')
        && !branch.contains("..")
        && !branch.contains("@{")
        && branch != "@"
        && branch != "HEAD"
        && !branch.chars().any(forbidden_ref_char)
        && branch
            .split('/')
            .all(|part| !part.is_empty() && !part.starts_with('.') && !part.ends_with(".lock"))
}

/// Result of one sync attempt. Every variant other than `Advanced` leaves the
/// integration tree at the tip it was given.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TrunkSyncOutcome {
    /// Trunk is still at the run's base.
    UpToDate { tip: String },
    /// The integration commits now sit on `new_trunk` and pass the tests.
    Advanced {
        old_base: String,
        new_trunk: String,
        rebased_tip: String,
        commits_replayed: usize,
        rewritten_commits: HashMap<String, String>,
    },
    /// An integration commit does not apply on `new_trunk`.
    Conflict { new_trunk: String, detail: String },
    /// The commits apply, but the test command fails on the result.
    TestsFailed {
        new_trunk: String,
        log_path: PathBuf,
    },
}

/// Return the commit trunk currently points at, fetching first if configured.
pub fn resolve_trunk_tip(repo: &Path, cfg: &TrunkSyncConfig) -> io::Result<String> {
    let branch_ref = format!("refs/heads/{}", cfg.branch);
    let tip_ref = if cfg.fetch && !cfg.remote.is_empty() && cfg.remote != "." {
        checked(
            git_command(repo)
                .args(["fetch", "--no-tags", "--", &cfg.remote, &branch_ref])
                // Fail rather than wait for credentials nobody will type.
                .env("GIT_TERMINAL_PROMPT", "0")
                .stdin(Stdio::null()),
            &format!("fetch {} {}", cfg.remote, cfg.branch),
        )?;
        "FETCH_HEAD"
    } else {
        &branch_ref
    };
    git(
        repo,
        &["rev-parse", "--verify", &format!("{tip_ref}^{{commit}}")],
    )
}

/// Replay `old_base..current_tip` onto the latest trunk in `integration_tree`
/// (a worktree backed by `objects_git`) and re-run `test_cmd`. Merge commits
/// are replayed as their change against the first parent.
#[allow(clippy::too_many_arguments)]
pub fn sync_integration_onto_trunk(
    repo: &Path,
    objects_git: &Path,
    integration_tree: &Path,
    old_base: &str,
    current_tip: &str,
    cfg: &TrunkSyncConfig,
    test_cmd: &str,
    test_timeout: Option<Duration>,
    log_dir: &Path,
    ctx: &RunContext,
) -> io::Result<TrunkSyncOutcome> {
    sync_integration_onto_trunk_with_verifier(
        repo,
        objects_git,
        integration_tree,
        old_base,
        current_tip,
        cfg,
        log_dir,
        ctx,
        |candidate, log| run_test(candidate.tree, test_cmd, test_timeout, log, ctx),
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn sync_integration_onto_trunk_with_verifier(
    repo: &Path,
    objects_git: &Path,
    integration_tree: &Path,
    old_base: &str,
    current_tip: &str,
    cfg: &TrunkSyncConfig,
    log_dir: &Path,
    ctx: &RunContext,
    verify: impl FnOnce(RebasedCandidate<'_>, &Path) -> io::Result<bool>,
) -> io::Result<TrunkSyncOutcome> {
    let new_trunk = resolve_trunk_tip(repo, cfg)?;
    if new_trunk == old_base {
        return Ok(TrunkSyncOutcome::UpToDate {
            tip: current_tip.to_owned(),
        });
    }

    let source = fs::canonicalize(repo)?;
    checked(
        git_command(objects_git)
            .args([
                "-c",
                "protocol.version=2",
                "fetch",
                "--no-tags",
                "--no-write-fetch-head",
                "--no-auto-maintenance",
                "--",
            ])
            .arg(&source)
            .arg(&new_trunk),
        "fetch new trunk into object store",
    )?;
    git(objects_git, &["update-ref", "refs/swarm/trunk", &new_trunk])?;

    // Only `old_base..current_tip` is replayed. That is the whole run only if
    // the new trunk already contains `old_base`; otherwise every commit that
    // is on the run's base but not on that trunk (local commits that were
    // never pushed, say) would silently vanish from the result.
    let trunk_name = if cfg.remote.is_empty() || cfg.remote == "." {
        cfg.branch.clone()
    } else {
        format!("{}/{}", cfg.remote, cfg.branch)
    };
    if !is_ancestor(objects_git, integration_tree, old_base, &new_trunk)? {
        if is_ancestor(objects_git, integration_tree, &new_trunk, old_base)? {
            // Trunk is simply behind the base: it has nothing new to pick up.
            eprintln!(
                "swarm: {trunk_name} ({new_trunk}) is behind the run's base {old_base}; nothing to sync"
            );
            return Ok(TrunkSyncOutcome::UpToDate {
                tip: current_tip.to_owned(),
            });
        }
        let missing = git(
            objects_git,
            &["rev-list", "--count", old_base, &format!("^{new_trunk}")],
        )
        .unwrap_or_else(|_| "some".to_owned());
        return Err(io::Error::other(format!(
            "{trunk_name} ({new_trunk}) has diverged from the run's base {old_base}: {missing} commit(s) on the base are not on {trunk_name}, and replaying the run onto it would drop them. Bring {trunk_name} and the base back together (push, pull or merge) and retry; the run's work is unchanged"
        )));
    }

    let range = format!("{old_base}..{current_tip}");
    let listed = git(
        integration_tree,
        &[
            "rev-list",
            "--reverse",
            "--topo-order",
            "--first-parent",
            "--parents",
            &range,
        ],
    )?;

    let result = replay_and_test(integration_tree, &listed, &new_trunk, log_dir, ctx, verify)
        .and_then(|replayed| match replayed {
            Replay::Passed { tip, rewrites } => {
                sync_commit_to_objects(objects_git, integration_tree, &tip)?;
                git(objects_git, &["update-ref", "refs/swarm/tip", &tip])?;
                Ok(TrunkSyncOutcome::Advanced {
                    old_base: old_base.to_owned(),
                    new_trunk: new_trunk.clone(),
                    rebased_tip: tip,
                    commits_replayed: rewrites.len(),
                    rewritten_commits: rewrites,
                })
            }
            Replay::Rejected(outcome) => {
                restore(integration_tree, current_tip, ctx)?;
                Ok(outcome)
            }
        });
    if result.is_err() {
        // Keep the original error; restoring is best effort here.
        let _ = restore(integration_tree, current_tip, ctx);
    }
    result
}

/// Whether `ancestor` is reachable from `tip`. The object store is asked
/// first; a standalone integration checkout answers when the store cannot.
fn is_ancestor(objects_git: &Path, tree: &Path, ancestor: &str, tip: &str) -> io::Result<bool> {
    let mut failure = String::new();
    for repo in [objects_git, tree] {
        let out = git_command(repo)
            .args(["merge-base", "--is-ancestor", ancestor, tip])
            .output()?;
        match out.status.code() {
            Some(0) => return Ok(true),
            Some(1) => return Ok(false),
            _ => failure = String::from_utf8_lossy(&out.stderr).trim().to_owned(),
        }
    }
    Err(io::Error::other(format!(
        "could not compare trunk {tip} with the run's base {ancestor}: {failure}"
    )))
}

enum Replay {
    Passed {
        tip: String,
        rewrites: HashMap<String, String>,
    },
    Rejected(TrunkSyncOutcome),
}

/// Check out `commit` detached, discarding any in-progress cherry-pick, local
/// edits, and untracked files.
fn restore(tree: &Path, commit: &str, ctx: &RunContext) -> io::Result<()> {
    // Fails harmlessly when no cherry-pick is in progress.
    let _ = git_command(tree).args(["cherry-pick", "--abort"]).output();
    git(
        tree,
        &["checkout", "--quiet", "--force", "--detach", commit],
    )?;
    let clean = if ctx.keep_ignored() { "-fdq" } else { "-fdxq" };
    git(tree, &["clean", clean])?;
    Ok(())
}

/// Cherry-pick `listed` (`rev-list --parents` lines) onto `new_trunk`, then
/// run the test command on the result.
fn replay_and_test(
    tree: &Path,
    listed: &str,
    new_trunk: &str,
    log_dir: &Path,
    ctx: &RunContext,
    verify: impl FnOnce(RebasedCandidate<'_>, &Path) -> io::Result<bool>,
) -> io::Result<Replay> {
    restore(tree, new_trunk, ctx)?;

    let mut rewrites = HashMap::new();
    for line in listed.lines() {
        let mut ids = line.split_whitespace();
        let Some(commit) = ids.next() else {
            continue;
        };
        let mut pick = git_command(tree);
        pick.args([
            "cherry-pick",
            "--allow-empty",
            "--allow-empty-message",
            "--keep-redundant-commits",
        ]);
        if ids.count() > 1 {
            pick.args(["-m", "1"]);
        }
        let output = pick.arg(commit).output()?;
        if !output.status.success() {
            let files = git(tree, &["diff", "--name-only", "--diff-filter=U"])?;
            if files.is_empty() {
                return Err(io::Error::other(format!(
                    "cherry-pick {commit} failed ({}): {}",
                    output.status,
                    String::from_utf8_lossy(&output.stderr).trim()
                )));
            }
            let subject = git(tree, &["log", "-1", "--format=%s", commit])?;
            return Ok(Replay::Rejected(TrunkSyncOutcome::Conflict {
                new_trunk: new_trunk.to_owned(),
                detail: format!(
                    "cherry-pick of {commit} ({subject}) conflicts in: {}",
                    files.lines().collect::<Vec<_>>().join(", ")
                ),
            }));
        }
        rewrites.insert(commit.to_owned(), git(tree, &["rev-parse", "HEAD"])?);
    }
    let tip = git(tree, &["rev-parse", "HEAD"])?;

    fs::create_dir_all(log_dir)?;
    let log_path = log_dir.join("trunk-sync-test.log");
    let passed = verify(
        RebasedCandidate {
            tree,
            base: new_trunk,
            tip: &tip,
            rewrites: &rewrites,
            previous_rewrites: &HashMap::new(),
        },
        &log_path,
    )?;
    if ctx.stopped() {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "trunk sync interrupted",
        ));
    }
    if !passed {
        return Ok(Replay::Rejected(TrunkSyncOutcome::TestsFailed {
            new_trunk: new_trunk.to_owned(),
            log_path,
        }));
    }
    // Drop anything verification wrote or committed.
    restore(tree, &tip, ctx)?;
    Ok(Replay::Passed { tip, rewrites })
}

fn run_test(
    tree: &Path,
    test_cmd: &str,
    test_timeout: Option<Duration>,
    log_path: &Path,
    ctx: &RunContext,
) -> io::Result<bool> {
    let log = File::create(log_path)?;
    let mut cmd = crate::process::gate_shell(ctx, test_cmd, tree);
    cmd.stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log);
    ctx.record_gate();
    let mut child = spawn_in_group(&mut cmd)?;
    let status = wait_limited(&mut child, test_timeout, ctx)?;
    if status.is_none() {
        let mut log = OpenOptions::new().append(true).open(log_path)?;
        writeln!(log, "swarm: test command timed out")?;
    }
    Ok(status.is_some_and(|s| s.success()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A bare remote, the user's clone of it, an outside writer's clone, and a
    /// run directory laid out like `swarm run` (isolated object store plus an
    /// integration worktree holding two landed commits).
    struct Fixture {
        root: PathBuf,
        repo: PathBuf,
        outside: PathBuf,
        objects: PathBuf,
        tree: PathBuf,
        base: String,
        tip: String,
    }

    impl Fixture {
        fn new(tag: &str) -> Self {
            let root = std::env::temp_dir().join(format!(
                "swarm-trunk-{tag}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_nanos()
            ));
            fs::create_dir_all(&root).unwrap();
            let run = |args: &[&str]| git(&root, args).unwrap();
            run(&["init", "--quiet", "--bare", "remote.git"]);
            run(&[
                "--git-dir=remote.git",
                "symbolic-ref",
                "HEAD",
                "refs/heads/main",
            ]);
            run(&["clone", "--quiet", "remote.git", "repo"]);
            let repo = root.join("repo");
            git(&repo, &["checkout", "--quiet", "-B", "main"]).unwrap();
            let base = commit(&repo, "shared.txt", "base\n", "base");
            git(&repo, &["push", "--quiet", "origin", "main"]).unwrap();
            run(&["clone", "--quiet", "remote.git", "outside"]);
            let outside = root.join("outside");

            let objects = root.join("objects.git");
            run(&["init", "--quiet", "--bare", "objects.git"]);
            fs::create_dir_all(objects.join("objects/info")).unwrap();
            fs::write(
                objects.join("objects/info/alternates"),
                format!("{}\n", repo.join(".git/objects").display()),
            )
            .unwrap();
            let tree = root.join("integration");
            let tree_arg = tree.to_string_lossy().into_owned();
            git(
                &objects,
                &["worktree", "add", "--quiet", "--detach", &tree_arg, &base],
            )
            .unwrap();
            commit(&tree, "one.txt", "one\n", "first\n\nSwarm-Agent: agent-1");
            let tip = commit(
                &tree,
                "shared.txt",
                "ours\n",
                "second\n\nSwarm-Agent: agent-2",
            );

            Self {
                root,
                repo,
                outside,
                objects,
                tree,
                base,
                tip,
            }
        }

        fn push_outside(&self, file: &str, body: &str) -> String {
            let sha = commit(&self.outside, file, body, "outside change");
            git(&self.outside, &["push", "--quiet", "origin", "HEAD:main"]).unwrap();
            sha
        }

        fn sync(&self, test_cmd: &str) -> TrunkSyncOutcome {
            sync_integration_onto_trunk(
                &self.repo,
                &self.objects,
                &self.tree,
                &self.base,
                &self.tip,
                &TrunkSyncConfig::parse("origin/main").unwrap(),
                test_cmd,
                Some(Duration::from_secs(30)),
                &self.root.join("logs"),
                &RunContext::isolated(true),
            )
            .unwrap()
        }

        fn assert_rolled_back(&self) {
            assert_eq!(git(&self.tree, &["rev-parse", "HEAD"]).unwrap(), self.tip);
            assert_eq!(git(&self.tree, &["status", "--porcelain"]).unwrap(), "");
            assert_eq!(
                fs::read_to_string(self.tree.join("shared.txt")).unwrap(),
                "ours\n"
            );
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn commit(dir: &Path, file: &str, body: &str, message: &str) -> String {
        fs::write(dir.join(file), body).unwrap();
        git(dir, &["add", "--all"]).unwrap();
        git(dir, &["commit", "--quiet", "-m", message]).unwrap();
        git(dir, &["rev-parse", "HEAD"]).unwrap()
    }

    #[test]
    fn parses_trunk_specs() {
        let cfg = |remote: &str, branch: &str, fetch| TrunkSyncConfig {
            remote: remote.into(),
            branch: branch.into(),
            fetch,
        };
        let parse = TrunkSyncConfig::parse;
        assert_eq!(parse("origin/main"), Ok(cfg("origin", "main", true)));
        assert_eq!(
            parse("upstream/develop"),
            Ok(cfg("upstream", "develop", true))
        );
        assert_eq!(parse("main"), Ok(cfg("", "main", false)));
        assert_eq!(parse("./main"), Ok(cfg(".", "main", false)));
        assert_eq!(parse("origin/feat/x"), Ok(cfg("origin", "feat/x", true)));
        for bad in [
            "",
            "/main",
            "origin/",
            "origin//main",
            "-x/main",
            "origin/-x",
            "ma in",
            "a..b",
            "main:other",
            "HEAD",
            "x.lock",
        ] {
            assert!(parse(bad).is_err(), "{bad:?} should be rejected");
        }
    }

    #[test]
    fn unmoved_trunk_is_up_to_date() {
        let f = Fixture::new("same");
        assert_eq!(
            f.sync("false"),
            TrunkSyncOutcome::UpToDate { tip: f.tip.clone() }
        );
    }

    #[test]
    fn rebases_onto_outside_commit_and_reverifies() {
        let f = Fixture::new("clean");
        let pushed = f.push_outside("other.txt", "other\n");
        let outcome = f.sync("test -f one.txt && test -f other.txt && echo x > junk");
        let TrunkSyncOutcome::Advanced {
            old_base,
            new_trunk,
            rebased_tip,
            commits_replayed,
            ..
        } = outcome
        else {
            panic!("unexpected outcome: {outcome:?}");
        };
        assert_eq!(old_base, f.base);
        assert_eq!(new_trunk, pushed);
        assert_eq!(commits_replayed, 2);
        assert_eq!(git(&f.tree, &["rev-parse", "HEAD"]).unwrap(), rebased_tip);
        assert_eq!(git(&f.tree, &["rev-parse", "HEAD~2"]).unwrap(), pushed);
        assert_eq!(
            git(&f.objects, &["rev-parse", "refs/swarm/tip"]).unwrap(),
            rebased_tip
        );
        let messages = git(&f.tree, &["log", "--format=%B", "HEAD~2..HEAD"]).unwrap();
        assert!(messages.contains("first\n\nSwarm-Agent: agent-1"));
        assert!(messages.contains("second\n\nSwarm-Agent: agent-2"));
        assert!(!f.tree.join("junk").exists());
    }

    #[test]
    fn local_branch_is_followed_without_fetch() {
        let f = Fixture::new("local");
        let moved = commit(&f.repo, "local.txt", "local\n", "local change");
        let cfg = TrunkSyncConfig::parse("main").unwrap();
        assert_eq!(resolve_trunk_tip(&f.repo, &cfg).unwrap(), moved);
    }

    #[test]
    fn trunk_that_lacks_the_base_never_drops_base_only_commits() {
        // The run starts from local main, which is one unpushed commit ahead
        // of origin/main. Replaying only base..tip onto origin/main would
        // lose that commit.
        let mut f = Fixture::new("ahead");
        let local_only = commit(
            &f.repo,
            "local-only.txt",
            "unpushed\n",
            "unpushed base commit",
        );
        let tree_arg = f.root.join("integration-2");
        git(
            &f.objects,
            &[
                "worktree",
                "add",
                "--quiet",
                "--detach",
                &tree_arg.to_string_lossy(),
                &local_only,
            ],
        )
        .unwrap();
        let tip = commit(&tree_arg, "one.txt", "one\n", "first");
        f.tree = tree_arg;
        f.base = local_only.clone();
        f.tip = tip.clone();

        // origin/main is merely behind: there is nothing to sync.
        assert_eq!(
            f.sync("false"),
            TrunkSyncOutcome::UpToDate { tip: tip.clone() }
        );
        assert_eq!(git(&f.tree, &["rev-parse", "HEAD"]).unwrap(), tip);

        // origin/main gains its own commit: the histories have diverged.
        let pushed = f.push_outside("other.txt", "other\n");
        let error = sync_integration_onto_trunk(
            &f.repo,
            &f.objects,
            &f.tree,
            &f.base,
            &f.tip,
            &TrunkSyncConfig::parse("origin/main").unwrap(),
            "true",
            Some(Duration::from_secs(30)),
            &f.root.join("logs"),
            &RunContext::isolated(true),
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("origin/main"), "{error}");
        assert!(error.contains(&pushed), "{error}");
        assert!(
            error.contains("1 commit(s) on the base are not on"),
            "{error}"
        );
        // Nothing moved, and the unpushed commit is still under the run's tip.
        assert_eq!(git(&f.tree, &["rev-parse", "HEAD"]).unwrap(), tip);
        assert!(f.tree.join("local-only.txt").exists());
    }

    #[test]
    fn conflicting_outside_commit_rolls_back() {
        let f = Fixture::new("conflict");
        let pushed = f.push_outside("shared.txt", "theirs\n");
        let outcome = f.sync("true");
        let TrunkSyncOutcome::Conflict { new_trunk, detail } = outcome else {
            panic!("unexpected outcome: {outcome:?}");
        };
        assert_eq!(new_trunk, pushed);
        assert!(detail.contains("shared.txt"), "{detail}");
        f.assert_rolled_back();
    }

    #[test]
    fn semantic_break_reports_tests_failed_and_rolls_back() {
        let f = Fixture::new("semantic");
        let pushed = f.push_outside("poison.txt", "poison\n");
        let outcome = f.sync("echo checking; test ! -f poison.txt");
        let TrunkSyncOutcome::TestsFailed {
            new_trunk,
            log_path,
        } = outcome
        else {
            panic!("unexpected outcome: {outcome:?}");
        };
        assert_eq!(new_trunk, pushed);
        assert!(log_path.ends_with("trunk-sync-test.log"));
        assert!(fs::read_to_string(log_path).unwrap().contains("checking"));
        f.assert_rolled_back();
        assert!(!f.tree.join("poison.txt").exists());
    }
}
