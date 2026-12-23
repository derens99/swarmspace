//! Pillar 7: Worktree-safe moving-`main` CAS publisher.
//!
//! Safely publishes verified commits (`<= refs/swarm/verified-watermark`) onto a
//! live target branch (e.g. `refs/heads/main`) without desyncing checked-out
//! worktrees or clobbering uncommitted edits:
//!
//! - 0 checkouts -> lock-free `git update-ref refs/heads/<target> <new> <old>`.
//! - 1 checkout `W` (`PublishPolicy::FfClean`) -> checks no in-progress git
//!   state, clean staged index, and `HEAD == <old>`, then executes
//!   `git -C W merge --ff-only <new>` so Git's own `index.lock` + `unpack_trees`
//!   closes the TOCTOU window (preserving unrelated dirty files and aborting
//!   atomically on overlapping dirty files -> fallback to `refs/swarm/staged/<target>`).
//! - `StageRef`, `DetachBlocked` (when checked out), or `>1` checkouts ->
//!   CAS-updates `refs/swarm/staged/<target>`.
//! - Concurrent outside commits on `<target>` -> `publish_with_cas_retry`
//!   fetches `outside_main`, replays `verified_delta`, verifies via `GateCache`
//!   and callback, replays `unverified_tail`, and retries with jittered backoff.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::gate_cache::{GateCache, GateCacheEntry, GateCacheKeyV2};
use crate::process::{checked, git, git_command, sync_commit_to_objects, RunContext};
use crate::union::{union, unmerged, UnionMode};
use crate::watermark::pin_quarantine_ref;

/// In-progress git operation markers inside a worktree's git dir that block
/// direct fast-forward publication.
/// The fast-forward used on a user's checkout. Without
/// `--no-overwrite-ignore` git replaces a git-ignored local file when the
/// incoming commits add that path.
pub(crate) const FF_ONLY_MERGE: [&str; 3] = ["merge", "--ff-only", "--no-overwrite-ignore"];

/// All linked worktrees share this inode. Never unlink it: closing the file
/// releases the lock even if the publisher dies. Keep user commands outside
/// the critical section, since they can themselves invoke swarm.
pub(crate) fn publication_lock(repo: &Path) -> io::Result<fs::File> {
    let common = git(repo, &["rev-parse", "--git-common-dir"])?;
    let path = repo.join(common).join("swarm-publish.lock");
    let file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .map_err(|e| io::Error::new(e.kind(), format!("cannot open {}: {e}", path.display())))?;
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !swarm_workspace::disk::try_flock_exclusive(&file)? {
        if std::time::Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("timed out waiting for publication lock {}", path.display()),
            ));
        }
        thread::sleep(Duration::from_millis(20));
    }
    Ok(file)
}

/// Outside Git clients do not take our advisory lock. A successful merge
/// alone proves neither which branch moved nor that it reached this commit.
pub(crate) fn verify_destination(
    repo: &Path,
    worktree: &Path,
    target_ref: &str,
    expected: &str,
) -> io::Result<()> {
    let symbolic = git(
        worktree,
        &["symbolic-ref", "--quiet", "--no-recurse", "HEAD"],
    )
    .ok();
    let head = git(worktree, &["rev-parse", "--verify", "HEAD^{commit}"]).ok();
    let target = git(repo, &["show-ref", "--verify", "--hash", target_ref]).ok();
    if symbolic.as_deref() != Some(target_ref)
        || head.as_deref() != Some(expected)
        || target.as_deref() != Some(expected)
    {
        return Err(io::Error::other(format!(
            "destination mismatch in {}: expected HEAD on {target_ref} at {expected}, found HEAD on {} at {}, {target_ref} at {}",
            worktree.display(),
            symbolic.as_deref().unwrap_or("<detached or unavailable>"),
            head.as_deref().unwrap_or("<unavailable>"),
            target.as_deref().unwrap_or("<unavailable>"),
        )));
    }
    Ok(())
}

/// The name a run uses in the refs it leaves in the source repository
/// (`refs/swarm/unpublished/<id>`, `refs/swarm/staged-runs/<id>/<target>`,
/// `refs/swarm/pre-publish/<id>`): the run directory's name plus eight hex
/// digits of a hash of its canonical path, for example `run-3f9a1c2e`.
///
/// The directory name alone is not an identity: `/tmp/a/run` and `/tmp/b/run`
/// are different runs, and used to share `refs/swarm/unpublished/run`, with
/// the second one pushed to `...-2`. The id is stable for one directory, so a
/// run finds its own refs again. Refs written under the older bare names are
/// still found: every reader lists the namespace or uses the ref name a run
/// recorded, and none derives it from the directory.
pub fn run_ref_id(run_dir: &Path) -> String {
    crate::config::repo_id_for(run_dir)
}

/// Per-run staged tips live under `refs/swarm/staged-runs/<run>/<target>`.
const STAGED_RUNS_PREFIX: &str = "refs/swarm/staged-runs/";

const BUSY_GIT_MARKERS: &[&str] = &[
    "MERGE_HEAD",
    "REBASE_HEAD",
    "CHERRY_PICK_HEAD",
    "REVERT_HEAD",
    "BISECT_LOG",
    "rebase-merge",
    "rebase-apply",
];

/// Files inside a worktree's git dir that name the branch a paused rebase or
/// bisect will write back to. `git worktree list` shows such a worktree as
/// detached, so these are the only evidence that the branch is in use.
const PAUSED_BRANCH_MARKERS: &[&str] = &[
    "rebase-merge/head-name",
    "rebase-apply/head-name",
    "BISECT_START",
];

pub use swarm_core::policy::PublishPolicy;

/// Outcome of a single publish attempt by [`CasPublisher`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PublishOutcome {
    /// `refs/heads/<target>` advanced atomically from `old_sha` to `new_sha`.
    Published { old_sha: String, new_sha: String },
    /// Target worktree was dirty/busy, policy requested staging, or retries were
    /// exhausted; verified commit was saved safely via CAS at `ref_name`.
    Staged {
        ref_name: String,
        tip_sha: String,
        reason: String,
    },
    /// Target branch moved concurrently to `observed_tip != expected_old`.
    CasConflict { observed_tip: String },
}

/// Normalize `"refs/heads/main"` or `"main"` to `"main"`.
pub fn short_branch_name(branch: &str) -> &str {
    branch.strip_prefix("refs/heads/").unwrap_or(branch)
}

/// Pure parser for `git worktree list --porcelain` returning all worktree paths
/// that currently have `branch` checked out.
pub fn parse_worktree_porcelain(porcelain: &str, branch: &str) -> Vec<PathBuf> {
    let expected_ref = format!("refs/heads/{}", short_branch_name(branch));
    let mut owners = Vec::new();
    let mut current_path: Option<PathBuf> = None;
    let mut current_branch: Option<String> = None;

    let flush = |path: &mut Option<PathBuf>, br: &mut Option<String>, owners: &mut Vec<PathBuf>| {
        if let (Some(p), Some(b)) = (path.take(), br.take()) {
            if b == expected_ref {
                owners.push(p);
            }
        } else {
            *path = None;
            *br = None;
        }
    };

    for line in porcelain.lines() {
        let trimmed = line.trim_end_matches('\r');
        if trimmed.is_empty() {
            flush(&mut current_path, &mut current_branch, &mut owners);
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("worktree ") {
            // Handle back-to-back stanzas even if a trailing blank line was omitted.
            flush(&mut current_path, &mut current_branch, &mut owners);
            current_path = Some(PathBuf::from(rest));
        } else if let Some(rest) = trimmed.strip_prefix("branch ") {
            current_branch = Some(rest.to_owned());
        }
    }
    flush(&mut current_path, &mut current_branch, &mut owners);
    owners
}

/// Enumerate all worktrees in `repo` that currently have `branch` checked out,
/// using `git worktree list --porcelain`.
pub fn detect_branch_checkouts(repo: &Path, branch: &str) -> io::Result<Vec<PathBuf>> {
    let out = checked(
        git_command(repo).args(["worktree", "list", "--porcelain"]),
        "list git worktrees",
    )?;
    let text = String::from_utf8(out.stdout).map_err(io::Error::other)?;
    Ok(parse_worktree_porcelain(&text, branch))
}

/// Fast (~2ms) proactive check: returns `Some(observed_tip)` if `target` in
/// `repo` has moved away from `expected_old`, or `None` if it still matches.
pub fn check_target_moved(
    repo: &Path,
    target: &str,
    expected_old: &str,
) -> io::Result<Option<String>> {
    let target_ref = format!("refs/heads/{}", short_branch_name(target));
    match resolve_ref(repo, &target_ref)? {
        Some(observed) if observed != expected_old => Ok(Some(observed)),
        _ => Ok(None),
    }
}

/// Worktree-safe CAS publisher for advancing a target branch (or staging to
/// `refs/swarm/staged/<target>`).
#[derive(Debug, Clone)]
pub struct CasPublisher {
    /// Source repository directory (primary checkout or any worktree of it).
    pub repo: PathBuf,
    /// Optional isolated per-run bare object store (`<run-dir>/objects.git`).
    /// When set, `new_sha` is fetched into `repo` before ref updates and
    /// `refs/swarm/published` is updated on success.
    pub objects_git: Option<PathBuf>,
    /// Run identifier used in ref names, such as the rollback ref
    /// `refs/swarm/pre-publish/<run-id>`. For a run this is [`run_ref_id`].
    pub run_id: String,
    /// Policy when `target` is checked out in a worktree.
    pub policy: PublishPolicy,
}

impl CasPublisher {
    pub fn new(
        repo: impl Into<PathBuf>,
        objects_git: Option<PathBuf>,
        run_id: impl Into<String>,
        policy: PublishPolicy,
    ) -> Self {
        Self {
            repo: repo.into(),
            objects_git,
            run_id: run_id.into(),
            policy,
        }
    }

    /// Name of the rollback ref saved on the run's first publish.
    pub fn pre_publish_ref(&self) -> String {
        format!("refs/swarm/pre-publish/{}", sanitize_ref_slug(&self.run_id))
    }

    /// Name of the fallback staged ref for `target`.
    pub fn staged_ref(target: &str) -> String {
        format!("refs/swarm/staged/{}", short_branch_name(target))
    }

    /// Where this run keeps a staged tip for `target` when
    /// `refs/swarm/staged/<target>` already holds another run's unlanded work.
    pub fn run_staged_ref(&self, target: &str) -> String {
        format!(
            "{STAGED_RUNS_PREFIX}{}/{}",
            sanitize_ref_slug(&self.run_id),
            short_branch_name(target)
        )
    }

    /// Name of the ref that keeps this run's verified commit alive in the
    /// source repository when publication fails.
    pub fn unpublished_ref(&self) -> String {
        format!("refs/swarm/unpublished/{}", sanitize_ref_slug(&self.run_id))
    }

    /// Fetch `sha` into the source repository and pin it under
    /// [`Self::unpublished_ref`] (or a numbered sibling when that name already
    /// holds different work). Returns the ref that now points at `sha`.
    pub fn pin_unpublished(&self, sha: &str) -> io::Result<String> {
        if let Some(objects_git) = &self.objects_git {
            fetch_commit_into_repo(&self.repo, objects_git, sha)?;
        }
        let base = self.unpublished_ref();
        pin_without_clobber(
            &self.repo,
            |n| numbered(&base, n),
            sha,
            "swarm: keep unpublished verified work",
            |_| false,
        )
    }

    /// Attempt to publish `new_sha` onto `target` expecting `target == expected_old`.
    pub fn publish_once(
        &self,
        target: &str,
        expected_old: &str,
        new_sha: &str,
    ) -> io::Result<PublishOutcome> {
        let short_target = short_branch_name(target);
        let target_ref = format!("refs/heads/{short_target}");
        git(&self.repo, &["check-ref-format", &target_ref])?;

        // Ensure candidate objects exist inside `self.repo` before any ref update
        // or fast-forward merge.
        if let Some(objects_git) = &self.objects_git {
            fetch_commit_into_repo(&self.repo, objects_git, new_sha)?;
        }

        // Save `refs/swarm/pre-publish/<run-id>` once on the run's first publish
        // (pointing at the current tip of `target_ref`, or `expected_old`).
        let current_target_tip = resolve_ref(&self.repo, &target_ref)?;
        if let Some(ref tip) = current_target_tip {
            self.ensure_pre_publish_ref(tip)?;
        }

        let owners = detect_branch_checkouts(&self.repo, short_target)?;

        // A rebase or bisect that started on the target shows up as a detached
        // worktree. Moving the branch now would be undone, or silently
        // discarded, when that operation finishes.
        if let Some((worktree, marker)) = detect_paused_operation_on(&self.repo, short_target)? {
            if let Some(observed) = current_target_tip {
                if observed != expected_old {
                    return Ok(PublishOutcome::CasConflict {
                        observed_tip: observed,
                    });
                }
            }
            return self.stage_commit(
                short_target,
                new_sha,
                format!(
                    "worktree {} has a paused operation on {short_target} ({marker})",
                    worktree.display()
                ),
            );
        }

        // Stage-ref policy or multiple forced checkouts of the same branch.
        if self.policy == PublishPolicy::StageRef || owners.len() > 1 {
            if let Some(observed) = current_target_tip {
                if observed != expected_old {
                    return Ok(PublishOutcome::CasConflict {
                        observed_tip: observed,
                    });
                }
            }
            let reason = if owners.len() > 1 {
                format!(
                    "target branch {short_target} is checked out in {} worktrees",
                    owners.len()
                )
            } else {
                "publish policy is stage-ref".to_owned()
            };
            return self.stage_commit(short_target, new_sha, reason);
        }

        // 0 checkouts: pure lock-free CAS update-ref!
        if owners.is_empty() {
            let output = git_command(&self.repo)
                .args([
                    "update-ref",
                    "-m",
                    "swarm: publish",
                    &target_ref,
                    new_sha,
                    expected_old,
                ])
                .output()?;
            if output.status.success() {
                self.record_published_ref(short_target, new_sha)?;
                return Ok(PublishOutcome::Published {
                    old_sha: expected_old.to_owned(),
                    new_sha: new_sha.to_owned(),
                });
            }
            if let Some(observed) = resolve_ref(&self.repo, &target_ref)? {
                if observed != expected_old {
                    return Ok(PublishOutcome::CasConflict {
                        observed_tip: observed,
                    });
                }
            }
            return Err(io::Error::other(format!(
                "git update-ref {target_ref} failed ({}): {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }

        // Exactly 1 checkout `W`.
        let worktree = &owners[0];

        if self.policy == PublishPolicy::DetachBlocked {
            if let Some(observed) = resolve_ref(&self.repo, &target_ref)? {
                if observed != expected_old {
                    return Ok(PublishOutcome::CasConflict {
                        observed_tip: observed,
                    });
                }
            }
            return self.stage_commit(
                short_target,
                new_sha,
                format!(
                    "target branch {short_target} is checked out at {} (policy=detach-blocked)",
                    worktree.display()
                ),
            );
        }

        // Policy == FfClean: validate worktree state before atomic `merge --ff-only`.
        let _lock = publication_lock(&self.repo)?;
        // A stale publisher needs to reverify even if local edits would
        // otherwise cause us to stage the candidate.
        if let Some(observed) = resolve_ref(&self.repo, &target_ref)? {
            if observed != expected_old {
                return Ok(PublishOutcome::CasConflict {
                    observed_tip: observed,
                });
            }
        }

        if let Some(marker) = detect_busy_git_state(worktree)? {
            return self.stage_commit(
                short_target,
                new_sha,
                format!(
                    "worktree {} has in-progress git state ({marker})",
                    worktree.display()
                ),
            );
        }

        // Staged index must be completely clean (`git diff --cached --quiet`).
        let staged_check = git_command(worktree)
            .args(["diff", "--cached", "--quiet"])
            .output()?;
        if !staged_check.status.success() {
            return self.stage_commit(
                short_target,
                new_sha,
                format!("worktree {} has staged index changes", worktree.display()),
            );
        }

        if let Err(error) = verify_destination(&self.repo, worktree, &target_ref, expected_old) {
            if let Some(observed) = resolve_ref(&self.repo, &target_ref)? {
                if observed != expected_old {
                    return Ok(PublishOutcome::CasConflict {
                        observed_tip: observed,
                    });
                }
            }
            return self.stage_commit(short_target, new_sha, error.to_string());
        }

        // Execute `git -C W merge --ff-only <new_sha>`.
        // Git holds `index.lock` and runs `unpack_trees`:
        // - Unrelated dirty unstaged files stay intact while HEAD/index/changed files advance.
        // - Overlapping dirty files or untracked collisions abort atomically with 0 mutation.
        // - `--no-overwrite-ignore` extends that to git-ignored files: by default a
        //   fast-forward silently replaces an ignored local file (a `.env`, a build
        //   cache) when an incoming commit adds the same path.
        // - A concurrent outside commit causes HEAD to diverge -> detected below as CasConflict.
        let merge_out = git_command(worktree)
            .args(FF_ONLY_MERGE)
            .args(["--quiet", new_sha])
            .output()?;
        if merge_out.status.success() {
            verify_destination(&self.repo, worktree, &target_ref, new_sha).map_err(|error| {
                io::Error::other(format!(
                    "after fast-forward: {error}. Inspect the reflog before retrying (previous tip {expected_old}, rollback ref {})",
                    self.pre_publish_ref()
                ))
            })?;
            self.record_published_ref(short_target, new_sha)?;
            return Ok(PublishOutcome::Published {
                old_sha: expected_old.to_owned(),
                new_sha: new_sha.to_owned(),
            });
        }

        // Re-read branch tip to distinguish a concurrent commit (CAS conflict)
        // from an atomic `unpack_trees` abort due to overlapping dirty files.
        if let Some(observed) = resolve_ref(&self.repo, &target_ref)? {
            if observed != expected_old {
                return Ok(PublishOutcome::CasConflict {
                    observed_tip: observed,
                });
            }
        }

        let detail = String::from_utf8_lossy(&merge_out.stderr).trim().to_owned();
        let reason = if detail.is_empty() {
            format!(
                "worktree {} could not fast-forward cleanly (overlapping local changes)",
                worktree.display()
            )
        } else {
            format!("worktree {} ff-only aborted: {detail}", worktree.display())
        };
        self.stage_commit(short_target, new_sha, reason)
    }

    /// Save `new_sha` under `refs/swarm/staged/<target>` without mutating any
    /// worktree or `refs/heads/<target>`.
    ///
    /// A staged tip that has not landed yet is never replaced by unrelated
    /// work: when the staged ref already holds a commit that `new_sha` does not
    /// contain and that is not on the target branch, `new_sha` is kept under
    /// this run's own [`Self::run_staged_ref`] instead and the returned
    /// `ref_name` says so.
    pub fn stage_commit(
        &self,
        target: &str,
        new_sha: &str,
        reason: impl Into<String>,
    ) -> io::Result<PublishOutcome> {
        let short_target = short_branch_name(target);
        let staged_ref = Self::staged_ref(short_target);
        let reason = reason.into();
        if let Some(objects_git) = &self.objects_git {
            fetch_commit_into_repo(&self.repo, objects_git, new_sha)?;
        }
        let target_tip = resolve_ref(&self.repo, &format!("refs/heads/{short_target}"))?;
        let landed = |sha: &str| {
            target_tip
                .as_deref()
                .is_some_and(|tip| is_ancestor(&self.repo, sha, tip))
        };
        let existing = resolve_ref(&self.repo, &staged_ref)?;
        if let Some(pending) = existing
            .as_deref()
            .filter(|old| !is_ancestor(&self.repo, old, new_sha) && !landed(old))
        {
            let base = self.run_staged_ref(short_target);
            let prefix_len = base.len() - short_target.len() - 1;
            let run_ref = pin_without_clobber(
                &self.repo,
                |n| format!("{}/{short_target}", numbered(&base[..prefix_len], n)),
                new_sha,
                "swarm: stage publish beside another pending tip",
                landed,
            )?;
            return Ok(PublishOutcome::Staged {
                reason: format!(
                    "{reason}; {staged_ref} already holds unlanded {pending} from another run, so this tip is kept at {run_ref}"
                ),
                ref_name: run_ref,
                tip_sha: new_sha.to_owned(),
            });
        }
        let expected_old = existing.unwrap_or_else(|| "0".repeat(new_sha.len()));
        checked(
            git_command(&self.repo).args([
                "update-ref",
                "-m",
                "swarm: stage publish",
                &staged_ref,
                new_sha,
                &expected_old,
            ]),
            "CAS-update staged publish ref",
        )?;
        Ok(PublishOutcome::Staged {
            ref_name: staged_ref,
            tip_sha: new_sha.to_owned(),
            reason,
        })
    }

    fn ensure_pre_publish_ref(&self, initial_target_sha: &str) -> io::Result<()> {
        let pre_ref = self.pre_publish_ref();
        if resolve_ref(&self.repo, &pre_ref)?.is_some() {
            return Ok(());
        }
        let missing = "0".repeat(initial_target_sha.len());
        let output = git_command(&self.repo)
            .args([
                "update-ref",
                "-m",
                "swarm: pre-publish rollback anchor",
                &pre_ref,
                initial_target_sha,
                &missing,
            ])
            .output()?;
        // A concurrent attempt may have created the anchor first, but
        // never proceed without the recovery ref we promise the user.
        if !output.status.success() && resolve_ref(&self.repo, &pre_ref)?.is_none() {
            return Err(io::Error::other(format!(
                "cannot save rollback ref {pre_ref} at {initial_target_sha}: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        Ok(())
    }

    fn record_published_ref(&self, target: &str, new_sha: &str) -> io::Result<()> {
        if let Some(objects_git) = &self.objects_git {
            git(
                objects_git,
                &["update-ref", "refs/swarm/published", new_sha],
            )?;
        }
        // Lets `swarm rollback` check the branch and spot later commits. Best
        // effort: the publish itself already happened.
        let _ = crate::rollback::save_rollback_record(
            &self.repo,
            &self.pre_publish_ref(),
            target,
            new_sha,
        );
        Ok(())
    }
}

/// Configuration for [`publish_with_cas_retry`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublishRetryConfig {
    /// Maximum rebase + CAS retry cycles after the initial publish attempt (default `5`).
    pub max_retries: usize,
    /// Initial retry backoff duration (default `200ms`). Set to `Duration::ZERO`
    /// in tests for instant retries.
    pub base_backoff: Duration,
    /// Upper bound on jittered retry backoff (default `2000ms`).
    pub max_backoff: Duration,
    /// Union strategy when replaying commits onto a moved `outside_main`.
    pub union_mode: UnionMode,
}

impl Default for PublishRetryConfig {
    fn default() -> Self {
        Self {
            max_retries: 5,
            base_backoff: Duration::from_millis(200),
            max_backoff: Duration::from_secs(2),
            union_mode: UnionMode::AppendOnly,
        }
    }
}

/// Optional `GateCache` parameters passed to [`publish_with_cas_retry`].
///
/// A verdict is reused only for the same tree, command, tier, cone and
/// toolchain, so a compiler upgrade or a different gate tier re-verifies.
#[derive(Debug, Clone, Copy)]
pub struct PublishCacheContext<'a> {
    pub cache: &'a GateCache,
    pub test_cmd: &'a str,
    pub cone_fingerprint: &'a str,
    /// Gate tier the verdict belongs to (`"full"`, or `""` when untiered).
    pub tier: &'a str,
    /// Toolchain fingerprint used by the run's gate cache (may be empty).
    pub toolchain_fingerprint: &'a str,
}

impl PublishCacheContext<'_> {
    fn key(&self, tree_hash: &str) -> GateCacheKeyV2 {
        GateCacheKeyV2::new(
            tree_hash,
            self.test_cmd,
            self.tier,
            self.cone_fingerprint,
            self.toolchain_fingerprint,
        )
    }
}

/// What re-verifying a rebased candidate concluded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RebaseVerdict {
    Passed,
    /// The checks ran to completion and failed.
    Failed,
    /// The checks timed out or were killed. The candidate is not published,
    /// and nothing is cached: the same tree may pass on the next attempt.
    Inconclusive,
}

/// Full report returned by [`publish_with_cas_retry`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublishRetryReport {
    /// Final publish outcome (`Published`, `Staged`, or `CasConflict` if
    /// rebased verification failed).
    pub outcome: PublishOutcome,
    /// Latest base commit SHA (`refs/swarm/base`).
    pub base_sha: String,
    /// Latest verified-watermark commit SHA (`refs/swarm/verified-watermark`).
    pub watermark_sha: String,
    /// Latest fast-tip commit SHA (`refs/swarm/fast-tip`).
    pub fast_tip_sha: String,
    /// Total publish attempts executed (`1` on first-try success).
    pub attempts: usize,
    /// Number of times `verified_delta` was rebased onto an outside trunk commit.
    pub rebases: usize,
    /// Number of `GateCache` hits during rebase re-verification.
    pub cache_hits: usize,
    /// Quarantine refs created for any commits that conflicted with `outside_main`.
    pub quarantined_refs: Vec<String>,
    /// Map pre-replay commits to their latest accepted replay.
    pub rewritten_commits: HashMap<String, String>,
    /// Quarantines on the accepted history, keyed by commit before it was dropped.
    pub effective_quarantines: HashMap<String, String>,
    /// True if a rebased watermark failed semantic verification against `outside_main`
    /// (in which case neither `refs/heads/<target>` nor `refs/swarm/staged/<target>`
    /// was updated with the broken commit).
    pub verification_failed: bool,
    /// Set with `verification_failed`: the ref in the source repository that
    /// keeps `watermark_sha` (the verified work as it was before the failed
    /// rebase) alive and findable.
    pub unpublished_ref: Option<String>,
}

/// Publish `watermark_sha` (built on `base_sha`, with optional unverified tail
/// `watermark_sha..fast_tip_sha`) onto `target_branch` with automatic moving-`main`
/// rebase, `GateCache` + callback verification, tail replay, and jittered CAS retry.
#[allow(clippy::too_many_arguments)]
pub fn publish_with_cas_retry<F>(
    publisher: &CasPublisher,
    target_branch: &str,
    objects_git: &Path,
    integration_tree: &Path,
    base_sha: &str,
    watermark_sha: &str,
    fast_tip_sha: &str,
    config: &PublishRetryConfig,
    cache_ctx: Option<PublishCacheContext<'_>>,
    ctx: &RunContext,
    mut verify_rebased: F,
) -> io::Result<PublishRetryReport>
where
    F: FnMut(&Path, &str, &str) -> io::Result<bool>,
{
    publish_with_rebase_verification(
        publisher,
        target_branch,
        objects_git,
        integration_tree,
        base_sha,
        watermark_sha,
        fast_tip_sha,
        config,
        cache_ctx,
        ctx,
        |candidate| {
            if candidate.tip == candidate.base {
                return Ok(RebaseVerdict::Passed);
            }
            let tree_hash = GateCache::git_tree_hash(candidate.tree, candidate.tip)?;
            // A bare `false` cannot say whether the checks failed or were cut
            // short, so only a pass is safe to remember.
            Ok(
                if verify_rebased(candidate.tree, candidate.tip, &tree_hash)? {
                    RebaseVerdict::Passed
                } else {
                    RebaseVerdict::Inconclusive
                },
            )
        },
    )
}

/// The changed candidate and the source commits that survived this replay.
pub(crate) struct RebasedCandidate<'a> {
    pub tree: &'a Path,
    pub base: &'a str,
    pub tip: &'a str,
    pub rewrites: &'a HashMap<String, String>,
    /// Source commits that were rewritten by an earlier CAS retry.
    pub previous_rewrites: &'a HashMap<String, String>,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn publish_with_rebase_verification(
    publisher: &CasPublisher,
    target_branch: &str,
    objects_git: &Path,
    integration_tree: &Path,
    base_sha: &str,
    watermark_sha: &str,
    fast_tip_sha: &str,
    config: &PublishRetryConfig,
    cache_ctx: Option<PublishCacheContext<'_>>,
    ctx: &RunContext,
    mut verify_rebased: impl FnMut(RebasedCandidate<'_>) -> io::Result<RebaseVerdict>,
) -> io::Result<PublishRetryReport> {
    let mut cur_base = base_sha.to_owned();
    let mut cur_watermark = watermark_sha.to_owned();
    let mut cur_fast_tip = fast_tip_sha.to_owned();
    let mut rebases = 0usize;
    let mut cache_hits = 0usize;
    let mut quarantined_refs = Vec::new();
    let mut rewritten_commits = HashMap::new();
    let mut effective_quarantines = HashMap::new();
    let scratch = TempScratch::new("publish-retry")?;

    for attempt in 0..=config.max_retries {
        // Ensure `cur_watermark` exists in `objects_git` before publishing or staging
        // (required when `integration_tree` is a standalone persistent slot checkout).
        sync_commit_to_objects(objects_git, integration_tree, &cur_watermark)?;
        let outcome = publisher.publish_once(target_branch, &cur_base, &cur_watermark)?;
        match outcome {
            PublishOutcome::Published { old_sha, new_sha } => {
                // Anchor internal refs to the published state.
                git(
                    objects_git,
                    &["update-ref", "refs/swarm/published", &new_sha],
                )?;
                return Ok(PublishRetryReport {
                    outcome: PublishOutcome::Published { old_sha, new_sha },
                    base_sha: cur_base,
                    watermark_sha: cur_watermark,
                    fast_tip_sha: cur_fast_tip,
                    attempts: attempt + 1,
                    rebases,
                    cache_hits,
                    quarantined_refs,
                    rewritten_commits,
                    effective_quarantines,
                    verification_failed: false,
                    unpublished_ref: None,
                });
            }
            PublishOutcome::Staged { .. } => {
                return Ok(PublishRetryReport {
                    outcome,
                    base_sha: cur_base,
                    watermark_sha: cur_watermark,
                    fast_tip_sha: cur_fast_tip,
                    attempts: attempt + 1,
                    rebases,
                    cache_hits,
                    quarantined_refs,
                    rewritten_commits,
                    effective_quarantines,
                    verification_failed: false,
                    unpublished_ref: None,
                });
            }
            PublishOutcome::CasConflict { observed_tip } => {
                if attempt != config.max_retries && !ctx.stopped() {
                    sleep_jittered_backoff(attempt, config.base_backoff, config.max_backoff);
                }
                if attempt == config.max_retries || ctx.stopped() {
                    let reason = if ctx.stopped() {
                        "publish interrupted during moving-main CAS retry".to_owned()
                    } else {
                        format!(
                            "CAS retries exhausted ({}) against moving target at {observed_tip}",
                            config.max_retries
                        )
                    };
                    let staged = publisher.stage_commit(target_branch, &cur_watermark, reason)?;
                    return Ok(PublishRetryReport {
                        outcome: staged,
                        base_sha: cur_base,
                        watermark_sha: cur_watermark,
                        fast_tip_sha: cur_fast_tip,
                        attempts: attempt + 1,
                        rebases,
                        cache_hits,
                        quarantined_refs,
                        rewritten_commits,
                        effective_quarantines,
                        verification_failed: false,
                        unpublished_ref: None,
                    });
                }

                // 1. Fetch `outside_main` into `objects_git` and record `refs/swarm/trunk`.
                fetch_commit_from_repo(objects_git, &publisher.repo, &observed_tip)?;
                git(
                    objects_git,
                    &["update-ref", "refs/swarm/trunk", &observed_tip],
                )?;

                // 2. Collect `verified_delta` (`cur_base..cur_watermark`) and
                //    `unverified_tail` (`cur_watermark..cur_fast_tip`).
                let verified_delta =
                    list_first_parent_commits(integration_tree, &cur_base, &cur_watermark)?;
                let unverified_tail =
                    list_first_parent_commits(integration_tree, &cur_watermark, &cur_fast_tip)?;

                // 3. Replay `verified_delta` onto `observed_tip`.
                let delta = replay_commit_list(
                    objects_git,
                    integration_tree,
                    &scratch.0,
                    &observed_tip,
                    &verified_delta,
                    config.union_mode,
                    "rebase-verified",
                    ctx,
                )?;
                quarantined_refs.extend(delta.quarantines.values().cloned());
                let rebased_watermark = delta.head;
                rebases += 1;

                // 4. Re-verify the changed candidate. An empty delta can still
                // carry acceptance checks for work present in the new base.
                {
                    let cache_ctx = cache_ctx.filter(|_| rebased_watermark != observed_tip);
                    let rebased_tree =
                        GateCache::git_tree_hash(integration_tree, &rebased_watermark)?;
                    let cached_verdict =
                        cache_ctx.and_then(|c| c.cache.lookup_v2(&c.key(&rebased_tree)));

                    let passed = if let Some(hit) = cached_verdict {
                        cache_hits += 1;
                        hit.passed
                    } else {
                        let started = SystemTime::now();
                        let verdict = verify_rebased(RebasedCandidate {
                            tree: integration_tree,
                            base: &observed_tip,
                            tip: &rebased_watermark,
                            rewrites: &delta.rewrites,
                            previous_rewrites: &rewritten_commits,
                        })?;
                        let elapsed_s = started.elapsed().map_or(0.0, |d| d.as_secs_f64());
                        restore_worktree(integration_tree, &rebased_watermark, ctx)?;
                        let ok = verdict == RebaseVerdict::Passed;
                        // A timeout or a kill says nothing about the tree, so
                        // it must not become a permanent failure.
                        if let Some(c) = cache_ctx
                            .filter(|_| !ctx.stopped() && verdict != RebaseVerdict::Inconclusive)
                        {
                            let entry = GateCacheEntry {
                                passed: ok,
                                exit_code: if ok { 0 } else { 1 },
                                elapsed_s,
                                created_unix: now_unix(),
                                log_excerpt: String::new(),
                            };
                            let _ = c.cache.store_v2(&c.key(&rebased_tree), &entry);
                        }
                        ok
                    };

                    if !passed || ctx.stopped() {
                        // Roll back integration worktree to pre-rebase `cur_fast_tip`
                        // and refuse to publish or stage unverified code.
                        restore_worktree(integration_tree, &cur_fast_tip, ctx)?;
                        let stopped = ctx.stopped();
                        let mut unpublished_ref = None;
                        let outcome = if stopped {
                            publisher.stage_commit(
                                target_branch,
                                &cur_watermark,
                                "publish interrupted during re-verification",
                            )?
                        } else {
                            // The verified commits exist only in the run's
                            // object store. Keep them reachable from the
                            // source repository before reporting the conflict.
                            unpublished_ref = Some(publisher.pin_unpublished(&cur_watermark)?);
                            PublishOutcome::CasConflict { observed_tip }
                        };
                        return Ok(PublishRetryReport {
                            outcome,
                            base_sha: cur_base,
                            watermark_sha: cur_watermark,
                            fast_tip_sha: cur_fast_tip,
                            attempts: attempt + 1,
                            rebases,
                            cache_hits,
                            quarantined_refs,
                            rewritten_commits,
                            effective_quarantines,
                            verification_failed: !stopped,
                            unpublished_ref,
                        });
                    }
                }

                // 5. Replay `unverified_tail` onto `rebased_watermark`.
                let tail = replay_commit_list(
                    objects_git,
                    integration_tree,
                    &scratch.0,
                    &rebased_watermark,
                    &unverified_tail,
                    config.union_mode,
                    "rebase-tail",
                    ctx,
                )?;
                quarantined_refs.extend(tail.quarantines.values().cloned());
                let rebased_fast_tip = tail.head;
                let rewrites: HashMap<_, _> =
                    delta.rewrites.into_iter().chain(tail.rewrites).collect();
                for commit in rewritten_commits.values_mut() {
                    if let Some(new) = rewrites.get(commit) {
                        *commit = new.clone();
                    }
                }
                rewritten_commits.extend(rewrites);
                effective_quarantines.extend(delta.quarantines);
                effective_quarantines.extend(tail.quarantines);

                // 6. Sync newly created commits from standalone `integration_tree` into
                //    `objects_git` before updating internal refs and retrying CAS.
                sync_commit_to_objects(objects_git, integration_tree, &rebased_watermark)?;
                sync_commit_to_objects(objects_git, integration_tree, &rebased_fast_tip)?;
                git(
                    objects_git,
                    &["update-ref", "refs/swarm/base", &observed_tip],
                )?;
                git(
                    objects_git,
                    &[
                        "update-ref",
                        "refs/swarm/verified-watermark",
                        &rebased_watermark,
                    ],
                )?;
                git(
                    objects_git,
                    &["update-ref", "refs/swarm/fast-tip", &rebased_fast_tip],
                )?;

                cur_base = observed_tip;
                cur_watermark = rebased_watermark;
                cur_fast_tip = rebased_fast_tip;
            }
        }
    }

    unreachable!("loop returns on attempt == config.max_retries")
}

/// A verified tip waiting for `swarm land-staged`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedTip {
    pub ref_name: String,
    pub tip_sha: String,
}

/// Every staged tip waiting to land on `target`: `refs/swarm/staged/<target>`
/// first when it exists, then the per-run refs kept beside it.
pub fn pending_staged_tips(repo: &Path, target: &str) -> io::Result<Vec<StagedTip>> {
    let short_target = short_branch_name(target);
    let mut tips = Vec::new();
    let primary = CasPublisher::staged_ref(short_target);
    if let Some(tip_sha) = resolve_ref(repo, &primary)? {
        tips.push(StagedTip {
            ref_name: primary,
            tip_sha,
        });
    }
    let listed = git(
        repo,
        &[
            "for-each-ref",
            "--format=%(refname) %(objectname)",
            STAGED_RUNS_PREFIX,
        ],
    )?;
    for line in listed.lines() {
        let Some((ref_name, tip_sha)) = line.split_once(' ') else {
            continue;
        };
        // `<prefix><run>/<target>`: a run slug never contains a slash.
        let for_target = ref_name
            .strip_prefix(STAGED_RUNS_PREFIX)
            .and_then(|rest| rest.split_once('/'))
            .is_some_and(|(_, branch)| branch == short_target);
        if for_target {
            tips.push(StagedTip {
                ref_name: ref_name.to_owned(),
                tip_sha: tip_sha.to_owned(),
            });
        }
    }
    Ok(tips)
}

/// Helper for CLI `swarm land-staged`: fast-forward `refs/heads/<target>` to
/// `refs/swarm/staged/<target>` using worktree-safe [`PublishPolicy::FfClean`],
/// removing the staged ref once published.
pub fn land_staged_ref(repo: &Path, target: &str) -> io::Result<PublishOutcome> {
    land_staged_tip(repo, target, None)
}

/// Land one staged tip for `target`. With no `staged_ref`, the tip is
/// `refs/swarm/staged/<target>`, or the only per-run tip when that ref is
/// absent. Several per-run tips with nothing to choose between them is an
/// error that lists them, so none is landed or dropped by accident.
pub fn land_staged_tip(
    repo: &Path,
    target: &str,
    staged_ref: Option<&str>,
) -> io::Result<PublishOutcome> {
    let short_target = short_branch_name(target);
    let target_ref = format!("refs/heads/{short_target}");
    let pending = pending_staged_tips(repo, short_target)?;
    let primary = CasPublisher::staged_ref(short_target);
    let chosen = match staged_ref {
        Some(wanted) => pending
            .iter()
            .find(|tip| tip.ref_name == wanted)
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("{wanted} is not a staged tip for {short_target}"),
                )
            })?,
        None => match pending.as_slice() {
            [] => {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("no staged publish ref found at {primary}"),
                ))
            }
            [first, ..] if first.ref_name == primary => first,
            [only] => only,
            several => {
                let list: Vec<String> = several
                    .iter()
                    .map(|tip| format!("{} ({})", tip.ref_name, tip.tip_sha))
                    .collect();
                return Err(io::Error::other(format!(
                    "{} staged tips are waiting for {short_target} and none is at {primary}; choose one with --ref: {}",
                    several.len(),
                    list.join(", ")
                )));
            }
        },
    };
    let (staged_ref, staged_sha) = (&chosen.ref_name, &chosen.tip_sha);
    // An empty old value tells git update-ref to create the branch only if
    // it is still absent. An existing target must fast-forward.
    let expected_old = resolve_ref(repo, &target_ref)?.unwrap_or_default();
    if !expected_old.is_empty() && !is_ancestor(repo, &expected_old, staged_sha) {
        return Ok(PublishOutcome::CasConflict {
            observed_tip: expected_old,
        });
    }

    // Each landing is its own rollback point, named for the branch it moved.
    let run_id = format!("land-staged-{short_target}");
    let publisher = CasPublisher::new(repo, None, run_id, PublishPolicy::FfClean);
    let outcome = publisher.publish_once(short_target, &expected_old, staged_sha)?;
    if let PublishOutcome::Published { old_sha, new_sha } = &outcome {
        if !old_sha.is_empty() {
            let _ = git_command(repo)
                .args(["update-ref", &publisher.pre_publish_ref(), old_sha])
                .output();
        }
        // Delete via CAS so a newer concurrent stage is never clobbered, and
        // clear any other staged tip this landing already contains.
        for tip in &pending {
            if tip.ref_name == *staged_ref || is_ancestor(repo, &tip.tip_sha, new_sha) {
                let _ = git_command(repo)
                    .args(["update-ref", "-d", &tip.ref_name, &tip.tip_sha])
                    .output();
            }
        }
    }
    Ok(outcome)
}

fn is_ancestor(repo: &Path, ancestor: &str, descendant: &str) -> bool {
    git_command(repo)
        .args(["merge-base", "--is-ancestor", ancestor, descendant])
        .output()
        .is_ok_and(|out| out.status.success())
}

/// `base` for the first candidate, then `base-2`, `base-3`, ...
pub(crate) fn numbered(base: &str, n: usize) -> String {
    if n <= 1 {
        base.to_owned()
    } else {
        format!("{base}-{n}")
    }
}

/// Point the first usable name from `name(1)`, `name(2)`, ... at `sha` and
/// return it. A name is usable when it is free, already at `sha`, or holds a
/// commit that `sha` contains or that `landed` says is safe elsewhere. Work
/// that is reachable only through one of these refs is therefore never
/// replaced.
pub(crate) fn pin_without_clobber(
    repo: &Path,
    name: impl Fn(usize) -> String,
    sha: &str,
    message: &str,
    landed: impl Fn(&str) -> bool,
) -> io::Result<String> {
    for n in 1..=1000 {
        let ref_name = name(n);
        let existing = resolve_ref(repo, &ref_name)?;
        let old = match existing.as_deref() {
            Some(old) if old == sha => return Ok(ref_name),
            Some(old) if is_ancestor(repo, old, sha) || landed(old) => old.to_owned(),
            Some(_) => continue,
            None => "0".repeat(sha.len()),
        };
        let updated = git_command(repo)
            .args(["update-ref", "-m", message, &ref_name, sha, &old])
            .output()?;
        if updated.status.success() {
            return Ok(ref_name);
        }
        // Lost a race for this name, or it clashes with an existing ref
        // directory: try the next one.
    }
    Err(io::Error::other(format!(
        "could not find a free ref name to keep {sha}"
    )))
}

/// The worktree and marker of a rebase or bisect that will write back to
/// `branch` when it finishes, if any worktree of `repo` has one paused.
fn detect_paused_operation_on(
    repo: &Path,
    branch: &str,
) -> io::Result<Option<(PathBuf, &'static str)>> {
    let short = short_branch_name(branch);
    let full = format!("refs/heads/{short}");
    let out = checked(
        git_command(repo).args(["worktree", "list", "--porcelain"]),
        "list git worktrees",
    )?;
    let text = String::from_utf8(out.stdout).map_err(io::Error::other)?;
    for line in text.lines() {
        let Some(path) = line.trim_end_matches('\r').strip_prefix("worktree ") else {
            continue;
        };
        let worktree = PathBuf::from(path);
        // A worktree whose directory is gone has nothing in progress.
        let Ok(git_dir) = git(&worktree, &["rev-parse", "--absolute-git-dir"]) else {
            continue;
        };
        for &marker in PAUSED_BRANCH_MARKERS {
            let Ok(recorded) = fs::read_to_string(Path::new(&git_dir).join(marker)) else {
                continue;
            };
            let recorded = recorded.trim();
            if recorded == full || (marker == "BISECT_START" && recorded == short) {
                return Ok(Some((worktree, marker)));
            }
        }
    }
    Ok(None)
}

fn resolve_ref(repo: &Path, ref_name: &str) -> io::Result<Option<String>> {
    let out = git_command(repo)
        .args([
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{ref_name}^{{commit}}"),
        ])
        .output()?;
    if out.status.success() {
        Ok(Some(String::from_utf8_lossy(&out.stdout).trim().to_owned()))
    } else {
        Ok(None)
    }
}

fn detect_busy_git_state(worktree: &Path) -> io::Result<Option<&'static str>> {
    let raw_git_dir = git(worktree, &["rev-parse", "--git-dir"])?;
    let git_dir = {
        let p = PathBuf::from(raw_git_dir);
        if p.is_absolute() {
            p
        } else {
            worktree.join(p)
        }
    };
    for &marker in BUSY_GIT_MARKERS {
        if git_dir.join(marker).exists() {
            return Ok(Some(marker));
        }
    }
    Ok(None)
}

fn fetch_commit_into_repo(repo: &Path, objects_git: &Path, sha: &str) -> io::Result<()> {
    // Fast-path: already present in source repo.
    let present = git_command(repo)
        .args(["cat-file", "-e", &format!("{sha}^{{commit}}")])
        .output()?
        .status
        .success();
    if present {
        return Ok(());
    }
    git(
        objects_git,
        &["update-ref", "refs/swarm/publish-candidate", sha],
    )?;
    checked(
        git_command(repo)
            .args([
                "fetch",
                "--no-tags",
                "--no-write-fetch-head",
                "--no-auto-maintenance",
                "--",
            ])
            .arg(objects_git)
            .arg("refs/swarm/publish-candidate"),
        "fetch verified commit into source repository",
    )?;
    Ok(())
}

fn fetch_commit_from_repo(objects_git: &Path, repo: &Path, sha: &str) -> io::Result<()> {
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
            .arg(sha),
        "fetch moved target tip into isolated object store",
    )?;
    Ok(())
}

fn list_first_parent_commits(tree: &Path, from_sha: &str, to_sha: &str) -> io::Result<Vec<String>> {
    if from_sha == to_sha {
        return Ok(Vec::new());
    }
    let range = format!("{from_sha}..{to_sha}");
    let out = git(
        tree,
        &[
            "rev-list",
            "--reverse",
            "--topo-order",
            "--first-parent",
            &range,
        ],
    )?;
    Ok(out
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .collect())
}

struct ReplayedCommits {
    head: String,
    rewrites: HashMap<String, String>,
    quarantines: HashMap<String, String>,
}

#[allow(clippy::too_many_arguments)]
fn replay_commit_list(
    objects_git: &Path,
    tree: &Path,
    scratch: &Path,
    onto: &str,
    commits: &[String],
    union_mode: UnionMode,
    quarantine_tag: &str,
    ctx: &RunContext,
) -> io::Result<ReplayedCommits> {
    restore_worktree(tree, onto, ctx)?;
    let mut head = onto.to_owned();
    let mut quarantines = HashMap::new();
    let mut rewrites = HashMap::new();

    for commit in commits {
        let parents = git(tree, &["rev-list", "--parents", "-n", "1", commit])?;
        let is_merge = parents.split_whitespace().count() > 2;
        let mut pick = git_command(tree);
        pick.args(["cherry-pick", "--no-commit"]);
        if is_merge {
            pick.args(["-m", "1"]);
        }
        let merged = pick.arg(commit).output()?;
        if !merged.status.success() {
            let open = unmerged(tree)?;
            if open.is_empty() {
                restore_worktree(tree, &head, ctx)?;
                return Err(io::Error::other(format!(
                    "cherry-pick {commit} failed ({}): {}",
                    merged.status,
                    String::from_utf8_lossy(&merged.stderr).trim()
                )));
            }
            let open = union(tree, scratch, open, union_mode)?;
            if !open.is_empty() {
                restore_worktree(tree, &head, ctx)?;
                sync_commit_to_objects(objects_git, tree, commit)?;
                let qref = pin_quarantine_ref(objects_git, quarantine_tag, commit)?;
                quarantines.insert(commit.clone(), qref);
                continue;
            }
        }
        let current_tree = git(tree, &["write-tree"])?;
        let before_tree = git(tree, &["rev-parse", &format!("{head}^{{tree}}")])?;
        if current_tree == before_tree {
            restore_worktree(tree, &head, ctx)?;
        } else {
            git(tree, &["commit", "--quiet", "--no-verify", "-C", commit])?;
            head = git(tree, &["rev-parse", "HEAD"])?;
        }
        rewrites.insert(commit.clone(), head.clone());
    }

    Ok(ReplayedCommits {
        head,
        rewrites,
        quarantines,
    })
}

fn restore_worktree(worktree: &Path, commit: &str, ctx: &RunContext) -> io::Result<()> {
    let _ = git_command(worktree)
        .args(["cherry-pick", "--abort"])
        .output();
    git(
        worktree,
        &["checkout", "--quiet", "--force", "--detach", commit],
    )?;
    let clean = if ctx.keep_ignored() { "-fdq" } else { "-fdxq" };
    git(worktree, &["clean", clean])?;
    Ok(())
}

pub(crate) fn sanitize_ref_slug(raw: &str) -> String {
    let mapped: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '-'
            }
        })
        .collect();
    let collapsed = mapped.replace("..", "-");
    let trimmed = collapsed.trim_matches(['.', '-']);
    if trimmed.is_empty() {
        "run".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn sleep_jittered_backoff(attempt: usize, base: Duration, max: Duration) {
    if base.is_zero() || max.is_zero() {
        return;
    }
    let shift = (attempt as u32).min(6);
    let factor = 1u32 << shift;
    let exp = base.saturating_mul(factor).min(max);
    // Lightweight std-only pseudo-jitter in [50%, 100%] of `exp`.
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos() as u64);
    let mix = nanos ^ ((std::process::id() as u64).wrapping_mul(2_654_435_761));
    let jitter_pct = 50 + (mix % 51); // 50..=100
    let ms = (exp.as_millis() as u64).saturating_mul(jitter_pct) / 100;
    thread::sleep(Duration::from_millis(ms.max(1)));
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

struct TempScratch(PathBuf);

impl TempScratch {
    fn new(label: &str) -> io::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "swarm-publish-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for TempScratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Multi-worktree git fixture mirroring a real Swarmspace run (`repo`,
    /// isolated `objects.git`, `integration` worktree).
    struct PublishFixture {
        root: PathBuf,
        repo: PathBuf,
        objects: PathBuf,
        integration: PathBuf,
        base: String,
    }

    impl PublishFixture {
        fn new(tag: &str) -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let root = std::env::temp_dir().join(format!(
                "swarm-pub-{tag}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&root);
            let repo = root.join("repo");
            fs::create_dir_all(&repo).unwrap();

            git(&repo, &["init", "--quiet"]).unwrap();
            git(&repo, &["checkout", "--quiet", "-B", "main"]).unwrap();
            let base = commit_file(&repo, "shared.txt", "base\n", "initial base");

            let objects = root.join("objects.git");
            git(&root, &["init", "--quiet", "--bare", "objects.git"]).unwrap();
            fs::create_dir_all(objects.join("objects/info")).unwrap();
            fs::write(
                objects.join("objects/info/alternates"),
                format!("{}\n", repo.join(".git/objects").display()),
            )
            .unwrap();

            let integration = root.join("integration");
            git(
                &objects,
                &[
                    "worktree",
                    "add",
                    "--quiet",
                    "--detach",
                    integration.to_str().unwrap(),
                    &base,
                ],
            )
            .unwrap();
            git(&objects, &["update-ref", "refs/swarm/base", &base]).unwrap();

            Self {
                root,
                repo,
                objects,
                integration,
                base,
            }
        }
    }

    impl Drop for PublishFixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn commit_file(dir: &Path, rel: &str, body: &str, msg: &str) -> String {
        let full = dir.join(rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(full, body).unwrap();
        git(dir, &["add", "--", rel]).unwrap();
        git(dir, &["commit", "--quiet", "-m", msg]).unwrap();
        git(dir, &["rev-parse", "HEAD"]).unwrap()
    }

    #[test]
    fn parses_worktree_list_porcelain_for_multiple_worktrees() {
        let porcelain = "\
worktree /tmp/repo
HEAD 1111111111111111111111111111111111111111
branch refs/heads/main

worktree /tmp/wt detached
HEAD 2222222222222222222222222222222222222222
detached

worktree /tmp/wt-feature
HEAD 3333333333333333333333333333333333333333
branch refs/heads/feature/x
";
        assert_eq!(
            parse_worktree_porcelain(porcelain, "main"),
            vec![PathBuf::from("/tmp/repo")]
        );
        assert_eq!(
            parse_worktree_porcelain(porcelain, "refs/heads/feature/x"),
            vec![PathBuf::from("/tmp/wt-feature")]
        );
        assert!(parse_worktree_porcelain(porcelain, "other").is_empty());
    }

    #[test]
    fn publish_policy_parses_all_variants() {
        assert_eq!(PublishPolicy::parse("ff-clean"), Ok(PublishPolicy::FfClean));
        assert_eq!(
            PublishPolicy::parse("stage-ref"),
            Ok(PublishPolicy::StageRef)
        );
        assert_eq!(
            PublishPolicy::parse("detach-blocked"),
            Ok(PublishPolicy::DetachBlocked)
        );
        assert!(PublishPolicy::parse("bogus").is_err());
    }

    #[test]
    fn unattached_branch_publishes_via_cas_and_saves_pre_publish_ref() {
        let f = PublishFixture::new("unattached");
        // Switch primary checkout off `main` onto a separate branch so `main` has 0 checkouts.
        git(&f.repo, &["checkout", "--quiet", "-b", "dev"]).unwrap();
        assert!(detect_branch_checkouts(&f.repo, "main").unwrap().is_empty());

        let landed = commit_file(&f.integration, "feature.rs", "fn hi() {}\n", "add feature");
        let publisher = CasPublisher::new(
            &f.repo,
            Some(f.objects.clone()),
            "run-001",
            PublishPolicy::FfClean,
        );

        let out = publisher.publish_once("main", &f.base, &landed).unwrap();
        assert_eq!(
            out,
            PublishOutcome::Published {
                old_sha: f.base.clone(),
                new_sha: landed.clone(),
            }
        );
        assert_eq!(
            git(&f.repo, &["rev-parse", "refs/heads/main"]).unwrap(),
            landed
        );
        assert_eq!(
            git(&f.repo, &["rev-parse", "refs/swarm/pre-publish/run-001"]).unwrap(),
            f.base
        );
        assert_eq!(
            git(&f.objects, &["rev-parse", "refs/swarm/published"]).unwrap(),
            landed
        );

        // Stale expected_old now triggers CasConflict.
        let second = commit_file(
            &f.integration,
            "feature2.rs",
            "fn hi2() {}\n",
            "add feature 2",
        );
        let conflict = publisher.publish_once("main", &f.base, &second).unwrap();
        assert_eq!(
            conflict,
            PublishOutcome::CasConflict {
                observed_tip: landed.clone()
            }
        );
        // Pre-publish rollback ref remains pinned to original base!
        assert_eq!(
            git(&f.repo, &["rev-parse", "refs/swarm/pre-publish/run-001"]).unwrap(),
            f.base
        );
    }

    #[test]
    fn checked_out_main_with_unrelated_dirty_file_fast_forwards_and_preserves_dirty_file() {
        let f = PublishFixture::new("dirty-unrelated");
        assert_eq!(detect_branch_checkouts(&f.repo, "main").unwrap().len(), 1);

        // User edits an UNRELATED tracked file (unstaged) and has an untracked note in primary checkout.
        fs::write(f.repo.join("shared.txt"), "base\nuser wip line\n").unwrap();
        fs::write(f.repo.join("scratch.notes"), "keep me\n").unwrap();

        // Swarmspace lands a new file `new_module.swift`.
        let landed = commit_file(
            &f.integration,
            "new_module.swift",
            "struct Mod {}\n",
            "add new module",
        );

        let publisher = CasPublisher::new(
            &f.repo,
            Some(f.objects.clone()),
            "run-002",
            PublishPolicy::FfClean,
        );
        let out = publisher.publish_once("main", &f.base, &landed).unwrap();
        assert_eq!(
            out,
            PublishOutcome::Published {
                old_sha: f.base.clone(),
                new_sha: landed.clone(),
            }
        );

        // HEAD, index, and new file advanced atomically...
        assert_eq!(git(&f.repo, &["rev-parse", "HEAD"]).unwrap(), landed);
        assert_eq!(
            fs::read_to_string(f.repo.join("new_module.swift")).unwrap(),
            "struct Mod {}\n"
        );
        // ...while user's unrelated dirty edit & untracked file survived untouched!
        assert_eq!(
            fs::read_to_string(f.repo.join("shared.txt")).unwrap(),
            "base\nuser wip line\n"
        );
        assert_eq!(
            fs::read_to_string(f.repo.join("scratch.notes")).unwrap(),
            "keep me\n"
        );
        // No staged reverse-deletions in index (`git diff --cached` is empty!).
        assert!(git_command(&f.repo)
            .args(["diff", "--cached", "--quiet"])
            .status()
            .unwrap()
            .success());
    }

    #[test]
    fn landing_a_staged_new_branch_creates_only_the_requested_branch() {
        let f = PublishFixture::new("new-staged-branch");
        let landed = commit_file(&f.integration, "new.txt", "new\n", "add file");
        let publisher = CasPublisher::new(
            &f.repo,
            Some(f.objects.clone()),
            "new-branch",
            PublishPolicy::StageRef,
        );
        publisher
            .stage_commit("feature/demo", &landed, "stage first")
            .unwrap();
        assert_eq!(
            resolve_ref(&f.repo, "refs/heads/feature/demo").unwrap(),
            None
        );
        assert!(matches!(
            land_staged_ref(&f.repo, "feature/demo").unwrap(),
            PublishOutcome::Published { new_sha, .. } if new_sha == landed
        ));
        assert_eq!(
            git(&f.repo, &["rev-parse", "feature/demo"]).unwrap(),
            landed
        );
        assert_eq!(git(&f.repo, &["rev-parse", "HEAD"]).unwrap(), f.base);
        assert_eq!(
            resolve_ref(&f.repo, "refs/swarm/staged/feature/demo").unwrap(),
            None
        );
    }

    #[test]
    fn checked_out_main_with_overlapping_dirty_or_staged_edit_does_not_mutate_and_stages_ref() {
        let f = PublishFixture::new("dirty-overlap");
        let landed = commit_file(
            &f.integration,
            "shared.txt",
            "swarm change\n",
            "edit shared",
        );
        let publisher = CasPublisher::new(
            &f.repo,
            Some(f.objects.clone()),
            "run-003",
            PublishPolicy::FfClean,
        );

        // Case 1: Overlapping unstaged edit in `shared.txt`.
        fs::write(f.repo.join("shared.txt"), "user local overlap\n").unwrap();
        let out = publisher.publish_once("main", &f.base, &landed).unwrap();
        match out {
            PublishOutcome::Staged {
                ref_name, tip_sha, ..
            } => {
                assert_eq!(ref_name, "refs/swarm/staged/main");
                assert_eq!(tip_sha, landed);
            }
            other => panic!("expected Staged on overlapping dirty file, got {other:?}"),
        }
        // Zero mutation to HEAD or user's working tree!
        assert_eq!(git(&f.repo, &["rev-parse", "HEAD"]).unwrap(), f.base);
        assert_eq!(
            fs::read_to_string(f.repo.join("shared.txt")).unwrap(),
            "user local overlap\n"
        );
        assert_eq!(
            git(&f.repo, &["rev-parse", "refs/swarm/staged/main"]).unwrap(),
            landed
        );

        // Case 2: Clean working file, but user has a STAGED index edit on an unrelated file.
        git(&f.repo, &["checkout", "--", "shared.txt"]).unwrap();
        fs::write(f.repo.join("staged_file.txt"), "staged\n").unwrap();
        git(&f.repo, &["add", "staged_file.txt"]).unwrap();
        let out2 = publisher.publish_once("main", &f.base, &landed).unwrap();
        assert!(
            matches!(out2, PublishOutcome::Staged { ref ref_name, .. } if ref_name == "refs/swarm/staged/main"),
            "expected Staged on staged index edit, got {out2:?}"
        );
        assert_eq!(git(&f.repo, &["rev-parse", "HEAD"]).unwrap(), f.base);

        // Case 3: Once user unstages/cleans, `land_staged_ref` lands `refs/swarm/staged/main`
        // cleanly and removes the staged ref!
        git(&f.repo, &["reset", "--quiet", "HEAD", "staged_file.txt"]).unwrap();
        fs::remove_file(f.repo.join("staged_file.txt")).unwrap();
        let landed_out = land_staged_ref(&f.repo, "main").unwrap();
        assert_eq!(
            landed_out,
            PublishOutcome::Published {
                old_sha: f.base.clone(),
                new_sha: landed.clone(),
            }
        );
        assert_eq!(git(&f.repo, &["rev-parse", "HEAD"]).unwrap(), landed);
        assert_eq!(
            resolve_ref(&f.repo, "refs/swarm/staged/main").unwrap(),
            None
        );
    }

    #[test]
    fn concurrent_outside_commit_triggers_rebase_verify_tail_replay_and_cas_retry() {
        let f = PublishFixture::new("moving-main");
        let cache = GateCache::open(f.root.join("cache")).unwrap();
        let ctx = RunContext::isolated(true);

        // Swarmspace lands 2 verified commits (watermark) + 1 unverified tail commit on fast-tip.
        let v1 = commit_file(&f.integration, "swarm_v1.rs", "pub fn v1() {}\n", "v1");
        let v2 = commit_file(&f.integration, "swarm_v2.rs", "pub fn v2() {}\n", "v2");
        let tail1 = commit_file(
            &f.integration,
            "swarm_tail.rs",
            "pub fn tail() {}\n",
            "tail",
        );
        git(
            &f.objects,
            &["update-ref", "refs/swarm/verified-watermark", &v2],
        )
        .unwrap();
        git(&f.objects, &["update-ref", "refs/swarm/fast-tip", &tail1]).unwrap();

        // Meanwhile, an outside writer commits directly onto `main`!
        let outside_sha = commit_file(&f.repo, "outside.rs", "pub fn outside() {}\n", "outside");
        assert_eq!(
            check_target_moved(&f.repo, "main", &f.base).unwrap(),
            Some(outside_sha.clone())
        );

        let publisher = CasPublisher::new(
            &f.repo,
            Some(f.objects.clone()),
            "run-004",
            PublishPolicy::FfClean,
        );
        let retry_cfg = PublishRetryConfig {
            max_retries: 3,
            base_backoff: Duration::ZERO,
            max_backoff: Duration::ZERO,
            union_mode: UnionMode::AppendOnly,
        };
        let mut verify_calls = 0usize;
        let report = publish_with_cas_retry(
            &publisher,
            "main",
            &f.objects,
            &f.integration,
            &f.base,
            &v2,
            &tail1,
            &retry_cfg,
            Some(PublishCacheContext {
                cache: &cache,
                test_cmd: "verify-full",
                cone_fingerprint: "full:",
                tier: "full",
                toolchain_fingerprint: "",
            }),
            &ctx,
            |wt, _rebased_wm, _tree_hash| {
                verify_calls += 1;
                // Must contain BOTH outside commit and both verified swarm commits,
                // and must NOT yet contain the unverified tail commit!
                assert!(wt.join("outside.rs").exists());
                assert!(wt.join("swarm_v1.rs").exists());
                assert!(wt.join("swarm_v2.rs").exists());
                assert!(!wt.join("swarm_tail.rs").exists());
                Ok(true)
            },
        )
        .unwrap();

        assert_eq!(verify_calls, 1);
        assert_eq!(report.attempts, 2);
        assert_eq!(report.rebases, 1);
        assert!(!report.verification_failed);
        assert!(report.quarantined_refs.is_empty());
        assert_eq!(report.base_sha, outside_sha);

        let PublishOutcome::Published { old_sha, new_sha } = report.outcome else {
            panic!("expected Published after retry, got {:?}", report.outcome);
        };
        assert_eq!(old_sha, outside_sha);
        assert_eq!(new_sha, report.watermark_sha);

        // `main` now sits cleanly on top of `outside_sha` with v1 & v2 (and NOT unverified tail).
        assert_eq!(
            git(&f.repo, &["rev-parse", "refs/heads/main"]).unwrap(),
            new_sha
        );
        assert_eq!(
            git(&f.repo, &["rev-parse", "refs/heads/main~2"]).unwrap(),
            outside_sha
        );
        assert!(f.repo.join("outside.rs").exists());
        assert!(f.repo.join("swarm_v1.rs").exists());
        assert!(f.repo.join("swarm_v2.rs").exists());
        assert!(!f.repo.join("swarm_tail.rs").exists());

        // `fast-tip` in objects.git has the replayed unverified tail sitting cleanly on `new_sha`!
        assert_eq!(
            git(
                &f.objects,
                &["rev-parse", &format!("{}~1", report.fast_tip_sha)]
            )
            .unwrap(),
            new_sha
        );
        assert!(f.integration.join("swarm_tail.rs").exists());
        assert!(f.integration.join("outside.rs").exists());
        let _ = v1;
    }

    #[test]
    fn p0_publish_rejects_another_branch_even_at_the_same_commit() {
        let f = PublishFixture::new("wrong-branch");
        git(&f.repo, &["checkout", "--quiet", "-b", "other"]).unwrap();
        let _lock = publication_lock(&f.repo).unwrap();
        let error = verify_destination(&f.repo, &f.repo, "refs/heads/main", &f.base)
            .unwrap_err()
            .to_string();
        assert!(error.contains("refs/heads/main"));
        assert!(error.contains("refs/heads/other"));
    }

    #[test]
    fn p0_publish_git_success_without_exact_tip_keeps_rollback() {
        let f = PublishFixture::new("already-ahead");
        let ahead = commit_file(&f.repo, "ahead", "keep", "advance main");
        let publisher = CasPublisher::new(&f.repo, None, "ahead", PublishPolicy::FfClean);
        // Git exits successfully for an ancestor without moving HEAD.
        let error = publisher
            .publish_once("main", &ahead, &f.base)
            .unwrap_err()
            .to_string();
        assert!(error.contains(&publisher.pre_publish_ref()));
        assert!(error.contains(&f.base));
        assert_eq!(git(&f.repo, &["rev-parse", "HEAD"]).unwrap(), ahead);
        assert_eq!(
            git(&f.repo, &["rev-parse", &publisher.pre_publish_ref()]).unwrap(),
            ahead
        );
    }

    #[test]
    fn p0_publish_manual_merge_advances_main_and_saves_previous_tip() {
        let f = PublishFixture::new("manual");
        git(&f.repo, &["checkout", "--quiet", "-b", "integration"]).unwrap();
        let tip = commit_file(&f.repo, "feature", "new", "feature");
        git(&f.repo, &["checkout", "--quiet", "main"]).unwrap();
        let run = f.root.join("run");
        fs::create_dir(&run).unwrap();
        let outcome = crate::lifecycle::manual_merge_branch(
            &f.repo,
            "integration",
            &f.base,
            None,
            None,
            &run,
            None,
            &RunContext::isolated(true),
        )
        .unwrap();
        assert_eq!(outcome.merged_tip, tip);
        verify_destination(&f.repo, &f.repo, "refs/heads/main", &tip).unwrap();
        assert_eq!(
            git(&f.repo, &["rev-parse", &outcome.rollback_ref]).unwrap(),
            f.base
        );
        assert_eq!(
            resolve_ref(&f.repo, "refs/heads/integration").unwrap(),
            None
        );
    }

    #[test]
    fn p0_publish_linked_worktree_checkout_is_detected_and_respected() {
        let f = PublishFixture::new("linked-wt");
        // Move primary repo off `main`, then attach a linked worktree to `main`.
        git(&f.repo, &["checkout", "--quiet", "-b", "other"]).unwrap();
        let linked = f.root.join("linked-main");
        git(
            &f.repo,
            &[
                "worktree",
                "add",
                "--quiet",
                linked.to_str().unwrap(),
                "main",
            ],
        )
        .unwrap();

        let owners = detect_branch_checkouts(&f.repo, "main").unwrap();
        assert_eq!(owners.len(), 1);
        assert_eq!(
            fs::canonicalize(&owners[0]).unwrap(),
            fs::canonicalize(&linked).unwrap()
        );

        let landed = commit_file(&f.integration, "wt_file.txt", "hello\n", "add wt_file");
        let lock = publication_lock(&linked).unwrap();
        let primary = fs::File::open(f.repo.join(".git/swarm-publish.lock")).unwrap();
        assert!(!swarm_workspace::disk::try_flock_exclusive(&primary).unwrap());
        drop(lock);
        drop(primary);
        // Concurrent fork/exec can briefly retain the locked descriptor.
        // Exercise the publisher's bounded acquisition after release.
        drop(publication_lock(&f.repo).unwrap());
        let publisher = CasPublisher::new(
            &f.repo,
            Some(f.objects.clone()),
            "run-005",
            PublishPolicy::FfClean,
        );
        let out = publisher.publish_once("main", &f.base, &landed).unwrap();
        assert_eq!(
            out,
            PublishOutcome::Published {
                old_sha: f.base.clone(),
                new_sha: landed.clone(),
            }
        );
        // Linked worktree itself was fast-forwarded in lockstep!
        assert_eq!(git(&linked, &["rev-parse", "HEAD"]).unwrap(), landed);
        assert_eq!(
            fs::read_to_string(linked.join("wt_file.txt")).unwrap(),
            "hello\n"
        );
    }

    #[test]
    fn busy_git_state_and_stage_ref_and_detach_blocked_never_mutate_worktree() {
        let f = PublishFixture::new("busy-policies");
        let landed = commit_file(&f.integration, "clean_new.rs", "fn a() {}\n", "add clean");

        // 1. In-progress MERGE_HEAD blocks FfClean with 0 mutation.
        let git_dir = f.repo.join(".git");
        fs::write(git_dir.join("MERGE_HEAD"), format!("{}\n", f.base)).unwrap();
        let ff_pub = CasPublisher::new(
            &f.repo,
            Some(f.objects.clone()),
            "run-busy",
            PublishPolicy::FfClean,
        );
        let out = ff_pub.publish_once("main", &f.base, &landed).unwrap();
        assert!(
            matches!(out, PublishOutcome::Staged { ref reason, .. } if reason.contains("MERGE_HEAD")),
            "expected Staged for MERGE_HEAD, got {out:?}"
        );
        assert_eq!(git(&f.repo, &["rev-parse", "HEAD"]).unwrap(), f.base);
        fs::remove_file(git_dir.join("MERGE_HEAD")).unwrap();

        // 2. StageRef stages even when worktree is clean.
        let stage_pub = CasPublisher::new(
            &f.repo,
            Some(f.objects.clone()),
            "run-stage",
            PublishPolicy::StageRef,
        );
        let out2 = stage_pub.publish_once("main", &f.base, &landed).unwrap();
        assert!(matches!(out2, PublishOutcome::Staged { .. }));
        assert_eq!(git(&f.repo, &["rev-parse", "HEAD"]).unwrap(), f.base);

        // 3. DetachBlocked stages when target is checked out.
        let detach_pub = CasPublisher::new(
            &f.repo,
            Some(f.objects.clone()),
            "run-detach",
            PublishPolicy::DetachBlocked,
        );
        let out3 = detach_pub.publish_once("main", &f.base, &landed).unwrap();
        assert!(
            matches!(out3, PublishOutcome::Staged { ref reason, .. } if reason.contains("detach-blocked")),
            "expected Staged for detach-blocked, got {out3:?}"
        );
        assert_eq!(git(&f.repo, &["rev-parse", "HEAD"]).unwrap(), f.base);
    }

    #[test]
    fn moving_main_semantic_failure_refuses_to_publish_or_stage_broken_commit() {
        let f = PublishFixture::new("moving-semantic-fail");
        let ctx = RunContext::isolated(true);

        let v1 = commit_file(&f.integration, "swarm_a.rs", "fn a() {}\n", "a");
        let outside = commit_file(&f.repo, "outside_break.rs", "fn break_it() {}\n", "outside");

        let publisher = CasPublisher::new(
            &f.repo,
            Some(f.objects.clone()),
            "run-sem-fail",
            PublishPolicy::FfClean,
        );
        let retry_cfg = PublishRetryConfig {
            max_retries: 2,
            base_backoff: Duration::ZERO,
            max_backoff: Duration::ZERO,
            union_mode: UnionMode::AppendOnly,
        };
        let report = publish_with_cas_retry(
            &publisher,
            "main",
            &f.objects,
            &f.integration,
            &f.base,
            &v1,
            &v1,
            &retry_cfg,
            None,
            &ctx,
            |_wt, _rebased, _tree| Ok(false),
        )
        .unwrap();

        assert!(report.verification_failed);
        assert_eq!(
            report.outcome,
            PublishOutcome::CasConflict {
                observed_tip: outside.clone()
            }
        );
        // Neither main nor staged ref was polluted with the unverified rebased commit.
        assert_eq!(
            git(&f.repo, &["rev-parse", "refs/heads/main"]).unwrap(),
            outside
        );
        assert_eq!(
            resolve_ref(&f.repo, "refs/swarm/staged/main").unwrap(),
            None
        );
        // The verified commit is not stranded in the run's object store: the
        // source repository holds it under a ref the report names.
        assert_eq!(
            report.unpublished_ref.as_deref(),
            Some("refs/swarm/unpublished/run-sem-fail")
        );
        assert_eq!(report.watermark_sha, v1);
        let source_only = |args: &[&str]| {
            git_command(&f.repo)
                .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", "")
                .args(args)
                .output()
                .unwrap()
        };
        let kept = source_only(&["rev-parse", "refs/swarm/unpublished/run-sem-fail"]);
        assert_eq!(String::from_utf8_lossy(&kept.stdout).trim(), v1);
        assert!(source_only(&["cat-file", "-e", &format!("{v1}^{{tree}}")])
            .status
            .success());

        // A second conflicted run that happens to share the run id keeps its
        // own work beside the first instead of replacing it.
        git(
            &f.integration,
            &["checkout", "--quiet", "--detach", &f.base],
        )
        .unwrap();
        let other = commit_file(&f.integration, "swarm_b.rs", "fn b() {}\n", "b");
        let again = publish_with_cas_retry(
            &publisher,
            "main",
            &f.objects,
            &f.integration,
            &f.base,
            &other,
            &other,
            &retry_cfg,
            None,
            &ctx,
            |_wt, _rebased, _tree| Ok(false),
        )
        .unwrap();
        assert_eq!(
            again.unpublished_ref.as_deref(),
            Some("refs/swarm/unpublished/run-sem-fail-2")
        );
        assert_eq!(
            git(
                &f.repo,
                &["rev-parse", "refs/swarm/unpublished/run-sem-fail"]
            )
            .unwrap(),
            v1
        );
    }

    #[test]
    fn a_later_run_never_replaces_an_unlanded_staged_tip() {
        let f = PublishFixture::new("staged-twice");
        let first = commit_file(&f.integration, "first.rs", "fn first() {}\n", "first run");
        git(
            &f.integration,
            &["checkout", "--quiet", "--detach", &f.base],
        )
        .unwrap();
        let second = commit_file(
            &f.integration,
            "second.rs",
            "fn second() {}\n",
            "second run",
        );
        let stage = |run: &str, sha: &str| {
            CasPublisher::new(
                &f.repo,
                Some(f.objects.clone()),
                run,
                PublishPolicy::StageRef,
            )
            .publish_once("main", &f.base, sha)
            .unwrap()
        };

        let PublishOutcome::Staged { ref_name, .. } = stage("run-a", &first) else {
            panic!("first run should stage");
        };
        assert_eq!(ref_name, "refs/swarm/staged/main");

        // The second run's tip does not contain the first run's work.
        let PublishOutcome::Staged {
            ref_name,
            tip_sha,
            reason,
        } = stage("run-b", &second)
        else {
            panic!("second run should stage");
        };
        assert_eq!(ref_name, "refs/swarm/staged-runs/run-b/main");
        assert_eq!(tip_sha, second);
        assert!(
            reason.contains("refs/swarm/staged/main already holds unlanded"),
            "{reason}"
        );
        assert!(reason.contains(&first), "{reason}");
        assert_eq!(
            git(&f.repo, &["rev-parse", "refs/swarm/staged/main"]).unwrap(),
            first,
            "the first run's staged work must survive"
        );
        assert_eq!(
            pending_staged_tips(&f.repo, "main").unwrap(),
            vec![
                StagedTip {
                    ref_name: "refs/swarm/staged/main".into(),
                    tip_sha: first.clone()
                },
                StagedTip {
                    ref_name: "refs/swarm/staged-runs/run-b/main".into(),
                    tip_sha: second.clone()
                },
            ]
        );

        // A third run with the same id as the second, and unrelated work, gets
        // its own name too.
        git(
            &f.integration,
            &["checkout", "--quiet", "--detach", &f.base],
        )
        .unwrap();
        let third = commit_file(&f.integration, "third.rs", "fn third() {}\n", "third run");
        let PublishOutcome::Staged { ref_name, .. } = stage("run-b", &third) else {
            panic!("third run should stage");
        };
        assert_eq!(ref_name, "refs/swarm/staged-runs/run-b-2/main");

        // Landing takes the first tip and leaves the other two pending.
        assert_eq!(
            land_staged_ref(&f.repo, "main").unwrap(),
            PublishOutcome::Published {
                old_sha: f.base.clone(),
                new_sha: first.clone()
            }
        );
        let left: Vec<String> = pending_staged_tips(&f.repo, "main")
            .unwrap()
            .into_iter()
            .map(|tip| tip.tip_sha)
            .collect();
        assert_eq!(left, vec![third.clone(), second.clone()]);
        // With two candidates and no default, nothing is picked silently.
        let ambiguous = land_staged_ref(&f.repo, "main").unwrap_err().to_string();
        assert!(ambiguous.contains("--ref"), "{ambiguous}");
        assert!(
            ambiguous.contains("refs/swarm/staged-runs/run-b/main"),
            "{ambiguous}"
        );
        // A chosen tip that cannot fast-forward is reported, not dropped.
        assert_eq!(
            land_staged_tip(&f.repo, "main", Some("refs/swarm/staged-runs/run-b/main")).unwrap(),
            PublishOutcome::CasConflict {
                observed_tip: first.clone()
            }
        );
        assert_eq!(
            git(&f.repo, &["rev-parse", "refs/swarm/staged-runs/run-b/main"]).unwrap(),
            second
        );

        // Work that builds on what is staged, or on what already landed,
        // still moves the shared ref forward.
        git(&f.integration, &["checkout", "--quiet", "--detach", &first]).unwrap();
        let next = commit_file(&f.integration, "next.rs", "fn next() {}\n", "next");
        let PublishOutcome::Staged { ref_name, .. } = stage_on(&f, "run-c", &first, &next) else {
            panic!("fourth run should stage");
        };
        assert_eq!(ref_name, "refs/swarm/staged/main");
        let after = commit_file(&f.integration, "after.rs", "fn after() {}\n", "after");
        let PublishOutcome::Staged { ref_name, .. } = stage_on(&f, "run-d", &first, &after) else {
            panic!("fifth run should stage");
        };
        assert_eq!(ref_name, "refs/swarm/staged/main");
        assert_eq!(
            git(&f.repo, &["rev-parse", "refs/swarm/staged/main"]).unwrap(),
            after
        );
    }

    fn stage_on(f: &PublishFixture, run: &str, expected_old: &str, sha: &str) -> PublishOutcome {
        CasPublisher::new(
            &f.repo,
            Some(f.objects.clone()),
            run,
            PublishPolicy::StageRef,
        )
        .publish_once("main", expected_old, sha)
        .unwrap()
    }

    #[test]
    fn fast_forward_never_overwrites_a_git_ignored_local_file() {
        let f = PublishFixture::new("ignored");
        git(
            &f.integration,
            &["checkout", "--quiet", "--detach", &f.base],
        )
        .unwrap();
        commit_file(&f.repo, ".gitignore", "local.cfg\n", "ignore local config");
        let base = git(&f.repo, &["rev-parse", "HEAD"]).unwrap();
        fs::write(f.repo.join("local.cfg"), "my secret settings\n").unwrap();
        assert_eq!(git(&f.repo, &["status", "--porcelain"]).unwrap(), "");

        // The run's commit adds the very path the user keeps ignored.
        git(
            &f.objects,
            &["fetch", "--quiet", f.repo.to_str().unwrap(), "main"],
        )
        .unwrap();
        git(&f.integration, &["checkout", "--quiet", "--detach", &base]).unwrap();
        fs::write(f.integration.join("local.cfg"), "from the run\n").unwrap();
        git(&f.integration, &["add", "--force", "--", "local.cfg"]).unwrap();
        git(
            &f.integration,
            &["commit", "--quiet", "-m", "add local.cfg"],
        )
        .unwrap();
        let landed = git(&f.integration, &["rev-parse", "HEAD"]).unwrap();

        let publisher = CasPublisher::new(
            &f.repo,
            Some(f.objects.clone()),
            "run-ignored",
            PublishPolicy::FfClean,
        );
        let outcome = publisher.publish_once("main", &base, &landed).unwrap();
        let PublishOutcome::Staged {
            ref_name, reason, ..
        } = outcome
        else {
            panic!("an ignored-file collision must stage, got {outcome:?}");
        };
        assert_eq!(ref_name, "refs/swarm/staged/main");
        assert!(reason.contains("local.cfg"), "{reason}");
        assert_eq!(
            fs::read_to_string(f.repo.join("local.cfg")).unwrap(),
            "my secret settings\n"
        );
        assert_eq!(git(&f.repo, &["rev-parse", "HEAD"]).unwrap(), base);
        assert_eq!(
            git(&f.repo, &["rev-parse", "refs/swarm/staged/main"]).unwrap(),
            landed
        );
    }

    #[test]
    fn a_paused_rebase_or_bisect_on_the_target_blocks_direct_publication() {
        let f = PublishFixture::new("paused");
        let raw = |args: &[&str]| git_command(&f.repo).args(args).output().unwrap();

        // `topic` and `main` both rewrite shared.txt, so the rebase stops.
        git(&f.repo, &["checkout", "--quiet", "-b", "topic"]).unwrap();
        let topic = commit_file(&f.repo, "shared.txt", "topic\n", "topic change");
        git(&f.repo, &["checkout", "--quiet", "main"]).unwrap();
        commit_file(&f.repo, "shared.txt", "main\n", "main change");
        git(&f.repo, &["checkout", "--quiet", "topic"]).unwrap();
        assert!(!raw(&["rebase", "main"]).status.success());
        // Git reports the rebasing worktree as detached: nothing "owns" topic.
        assert!(detect_branch_checkouts(&f.repo, "topic")
            .unwrap()
            .is_empty());

        git(
            &f.objects,
            &["fetch", "--quiet", f.repo.to_str().unwrap(), "topic"],
        )
        .unwrap();
        git(&f.integration, &["checkout", "--quiet", "--detach", &topic]).unwrap();
        let landed = commit_file(&f.integration, "new.rs", "fn new() {}\n", "run work");
        let publisher = CasPublisher::new(
            &f.repo,
            Some(f.objects.clone()),
            "run-paused",
            PublishPolicy::FfClean,
        );
        let outcome = publisher.publish_once("topic", &topic, &landed).unwrap();
        let PublishOutcome::Staged {
            ref_name, reason, ..
        } = outcome
        else {
            panic!("a paused rebase must stage, got {outcome:?}");
        };
        assert_eq!(ref_name, "refs/swarm/staged/topic");
        assert!(reason.contains("rebase-merge/head-name"), "{reason}");
        assert_eq!(
            git(&f.repo, &["rev-parse", "refs/heads/topic"]).unwrap(),
            topic,
            "the branch under the rebase must not move"
        );
        assert!(raw(&["rebase", "--abort"]).status.success());

        // The same holds for a bisect that started on the branch.
        git(&f.repo, &["update-ref", "-d", "refs/swarm/staged/topic"]).unwrap();
        git(&f.repo, &["checkout", "--quiet", "topic"]).unwrap();
        assert!(raw(&["bisect", "start", &topic, &f.base]).status.success());
        let outcome = publisher.publish_once("topic", &topic, &landed).unwrap();
        assert!(
            matches!(&outcome, PublishOutcome::Staged { reason, .. } if reason.contains("BISECT_START")),
            "a bisect must stage, got {outcome:?}"
        );
        assert_eq!(
            git(&f.repo, &["rev-parse", "refs/heads/topic"]).unwrap(),
            topic
        );
        assert!(raw(&["bisect", "reset"]).status.success());

        // With nothing paused, the same publish goes straight through.
        git(&f.repo, &["checkout", "--quiet", "main"]).unwrap();
        git(&f.repo, &["update-ref", "-d", "refs/swarm/staged/topic"]).unwrap();
        assert!(matches!(
            publisher.publish_once("topic", &topic, &landed).unwrap(),
            PublishOutcome::Published { .. }
        ));
    }

    #[test]
    fn reverify_cache_skips_timeouts_and_is_keyed_by_toolchain() {
        let f = PublishFixture::new("verdict-cache");
        let cache = GateCache::open(f.root.join("cache")).unwrap();
        let ctx = RunContext::isolated(true);
        let v1 = commit_file(&f.integration, "swarm_a.rs", "fn a() {}\n", "a");
        commit_file(&f.repo, "outside.rs", "fn outside() {}\n", "outside");
        let retry_cfg = PublishRetryConfig {
            max_retries: 2,
            base_backoff: Duration::ZERO,
            max_backoff: Duration::ZERO,
            union_mode: UnionMode::AppendOnly,
        };
        // Every attempt rebases the same commit onto the same tip, so the
        // candidate tree, and with it the cache key, is identical each time.
        let attempt = |toolchain: &str, verdict: RebaseVerdict| {
            let publisher = CasPublisher::new(
                &f.repo,
                Some(f.objects.clone()),
                "run-cache",
                PublishPolicy::StageRef,
            );
            let mut calls = 0usize;
            let report = publish_with_rebase_verification(
                &publisher,
                "main",
                &f.objects,
                &f.integration,
                &f.base,
                &v1,
                &v1,
                &retry_cfg,
                Some(PublishCacheContext {
                    cache: &cache,
                    test_cmd: "verify-full",
                    cone_fingerprint: "publish-reverify",
                    tier: "full",
                    toolchain_fingerprint: toolchain,
                }),
                &ctx,
                |_candidate| {
                    calls += 1;
                    Ok(verdict)
                },
            )
            .unwrap();
            (calls, report)
        };

        // A timed-out gate fails this publication but is not remembered.
        let (calls, report) = attempt("rustc-1", RebaseVerdict::Inconclusive);
        assert_eq!((calls, report.cache_hits), (1, 0));
        assert!(report.verification_failed);
        // So a genuine failure on the next try is a fresh run, and is cached.
        let (calls, report) = attempt("rustc-1", RebaseVerdict::Failed);
        assert_eq!((calls, report.cache_hits), (1, 0));
        assert!(report.verification_failed);
        let (calls, report) = attempt("rustc-1", RebaseVerdict::Passed);
        assert_eq!((calls, report.cache_hits), (0, 1), "the failure is reused");
        assert!(report.verification_failed);
        // A different toolchain does not inherit that verdict.
        let (calls, report) = attempt("rustc-2", RebaseVerdict::Passed);
        assert_eq!((calls, report.cache_hits), (1, 0));
        assert!(!report.verification_failed);
        assert!(matches!(report.outcome, PublishOutcome::Staged { .. }));
    }

    #[test]
    fn standalone_slot_repo_moving_main_cas_rebase_syncs_objects_and_advances_refs() {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "swarm-pub-standalone-slot-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&root);
        let repo = root.join("repo");
        fs::create_dir_all(&repo).unwrap();

        git(&repo, &["init", "--quiet"]).unwrap();
        git(&repo, &["checkout", "--quiet", "-B", "main"]).unwrap();
        let base = commit_file(&repo, "shared.txt", "base\n", "initial base");

        // Isolated per-run bare objects.git reading repo/.git/objects via alternates.
        let objects = root.join("objects.git");
        git(&root, &["init", "--quiet", "--bare", "objects.git"]).unwrap();
        fs::create_dir_all(objects.join("objects/info")).unwrap();
        fs::write(
            objects.join("objects/info/alternates"),
            format!("{}\n", repo.join(".git/objects").display()),
        )
        .unwrap();
        git(&objects, &["update-ref", "refs/swarm/base", &base]).unwrap();

        // Standalone persistent gate/tree repo (NOT a linked git worktree) with alternates
        // pointing to objects.git/objects and repo/.git/objects, matching SlotPool.
        let gate_tree = root.join("slots/gate/tree");
        fs::create_dir_all(&gate_tree).unwrap();
        git(&gate_tree, &["init", "--quiet"]).unwrap();
        assert!(
            gate_tree.join(".git").is_dir(),
            "gate/tree must be a standalone git repo, not a linked worktree"
        );
        fs::create_dir_all(gate_tree.join(".git/objects/info")).unwrap();
        fs::write(
            gate_tree.join(".git/objects/info/alternates"),
            format!(
                "{}\n{}\n",
                objects.join("objects").display(),
                repo.join(".git/objects").display()
            ),
        )
        .unwrap();
        git(&gate_tree, &["checkout", "--quiet", "--detach", &base]).unwrap();

        // Commits created inside standalone gate/tree live only in gate/tree/.git/objects.
        let _v1 = commit_file(&gate_tree, "swarm_v1.rs", "pub fn v1() {}\n", "v1");
        let v_conflict = commit_file(
            &gate_tree,
            "shared.txt",
            "base\nswarm conflicting edit\n",
            "v_conflict",
        );
        let v2 = commit_file(&gate_tree, "swarm_v2.rs", "pub fn v2() {}\n", "v2");
        let tail1 = commit_file(&gate_tree, "swarm_tail.rs", "pub fn tail() {}\n", "tail");

        // Confirm objects.git does NOT yet contain commits created in standalone gate/tree.
        assert!(!git_command(&objects)
            .args(["cat-file", "-e", &format!("{v2}^{{commit}}")])
            .status()
            .unwrap()
            .success());

        // Outside writer commits directly onto `main` (touching shared.txt to also exercise quarantine).
        let outside_sha = commit_file(
            &repo,
            "shared.txt",
            "base\noutside conflicting edit\n",
            "outside",
        );

        let cache = GateCache::open(root.join("cache")).unwrap();
        let ctx = RunContext::isolated(true);
        let publisher = CasPublisher::new(
            &repo,
            Some(objects.clone()),
            "run-standalone",
            PublishPolicy::FfClean,
        );
        let retry_cfg = PublishRetryConfig {
            max_retries: 3,
            base_backoff: Duration::ZERO,
            max_backoff: Duration::ZERO,
            union_mode: UnionMode::Off,
        };
        let mut verify_calls = 0usize;
        let report = publish_with_cas_retry(
            &publisher,
            "main",
            &objects,
            &gate_tree,
            &base,
            &v2,
            &tail1,
            &retry_cfg,
            Some(PublishCacheContext {
                cache: &cache,
                test_cmd: "verify-full",
                cone_fingerprint: "full:",
                tier: "full",
                toolchain_fingerprint: "",
            }),
            &ctx,
            |wt, _rebased_wm, _tree_hash| {
                verify_calls += 1;
                assert!(wt.join("swarm_v1.rs").exists());
                assert!(wt.join("swarm_v2.rs").exists());
                assert!(!wt.join("swarm_tail.rs").exists());
                Ok(true)
            },
        )
        .unwrap();

        assert_eq!(verify_calls, 1);
        assert_eq!(report.attempts, 2);
        assert_eq!(report.rebases, 1);
        assert!(!report.verification_failed);
        assert_eq!(report.base_sha, outside_sha);
        assert_eq!(report.quarantined_refs.len(), 1);
        assert_eq!(
            git(&objects, &["rev-parse", &report.quarantined_refs[0]]).unwrap(),
            v_conflict
        );

        let PublishOutcome::Published { old_sha, new_sha } = report.outcome else {
            panic!("expected Published after retry, got {:?}", report.outcome);
        };
        assert_eq!(old_sha, outside_sha);
        assert_eq!(new_sha, report.watermark_sha);

        // All refs in objects.git and refs/heads/main in repo advanced cleanly!
        assert_eq!(
            git(&objects, &["rev-parse", "refs/swarm/verified-watermark"]).unwrap(),
            report.watermark_sha
        );
        assert_eq!(
            git(&objects, &["rev-parse", "refs/swarm/fast-tip"]).unwrap(),
            report.fast_tip_sha
        );
        assert_eq!(
            git(&objects, &["rev-parse", "refs/swarm/published"]).unwrap(),
            report.watermark_sha
        );
        assert_eq!(
            git(
                &objects,
                &["rev-parse", &format!("{}~1", report.fast_tip_sha)]
            )
            .unwrap(),
            report.watermark_sha
        );
        assert_eq!(
            git(&repo, &["rev-parse", "refs/heads/main"]).unwrap(),
            report.watermark_sha
        );
        assert_eq!(
            git(&repo, &["rev-parse", "refs/heads/main~2"]).unwrap(),
            outside_sha
        );
        assert!(repo.join("swarm_v1.rs").exists());
        assert!(repo.join("swarm_v2.rs").exists());
        assert!(!repo.join("swarm_tail.rs").exists());
        assert_eq!(
            fs::read_to_string(repo.join("shared.txt")).unwrap(),
            "base\noutside conflicting edit\n"
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn run_ref_ids_tell_apart_runs_that_share_a_directory_name() {
        let root = std::env::temp_dir().join(format!(
            "swarm-run-ref-id-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        let (a, b) = (root.join("a/run"), root.join("b/run"));
        fs::create_dir_all(&a).unwrap();
        fs::create_dir_all(&b).unwrap();
        let (id_a, id_b) = (run_ref_id(&a), run_ref_id(&b));
        assert_ne!(id_a, id_b);
        for id in [&id_a, &id_b] {
            let hash = id.strip_prefix("run-").expect("named for the directory");
            assert!(hash.len() == 8 && hash.bytes().all(|b| b.is_ascii_hexdigit()));
        }
        // Stable, however the same directory is spelled.
        assert_eq!(run_ref_id(&a), id_a);
        assert_eq!(run_ref_id(&root.join("b/../a/run")), id_a);
        // So two publishers never meet on one name and need no `-2` suffix.
        let first = CasPublisher::new(&root, None, id_a, PublishPolicy::FfClean);
        let second = CasPublisher::new(&root, None, id_b, PublishPolicy::FfClean);
        assert_ne!(first.unpublished_ref(), second.unpublished_ref());
        assert_ne!(first.pre_publish_ref(), second.pre_publish_ref());
        assert_ne!(first.run_staged_ref("main"), second.run_staged_ref("main"));
        let _ = fs::remove_dir_all(&root);
    }
}
