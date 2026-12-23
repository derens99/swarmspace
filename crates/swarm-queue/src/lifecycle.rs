//! End-to-end automated run lifecycle helpers: pre-flight clean check,
//! run manifest persistence for `swarm resume`, `--final-check` + `--auto-merge`
//! (with rollback refs and moved-HEAD merge+reverify), `--post-merge`, and
//! `--prune-workspaces`.

use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::Path;
#[cfg(test)]
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use crate::activity;
#[cfg(test)]
use crate::assist::AssistSettings;
use crate::process::{
    checked, git, git_command, read_git, spawn_in_group, wait_limited, RunContext,
};

use crate::publish::{publication_lock, verify_destination, FF_ONLY_MERGE};
pub use crate::run_record::*;

/// Outcome of an automated merge into the repository's current branch (`main`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AutoMergeOutcome {
    pub target_branch: String,
    pub rollback_ref: String,
    pub previous_tip: String,
    pub merged_tip: String,
    pub fast_forwarded: bool,
}

/// Automatic integration is a local checkout preference. A cloned repository
/// cannot turn it on through committed project settings.
pub fn auto_merge_main_enabled(repo: &Path) -> bool {
    git(
        repo,
        &[
            "config",
            "--local",
            "--bool",
            "--get",
            "swarm.autoMergeMain",
        ],
    )
    .is_ok_and(|value| value == "true")
        && git(repo, &["symbolic-ref", "--quiet", "HEAD"])
            .is_ok_and(|head| head == "refs/heads/main")
}

pub use crate::repository::check_clean_worktree;

fn sanitize_ref_slug(raw: &str) -> String {
    let mut slug = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
            slug.push(ch);
        } else {
            slug.push('-');
        }
    }
    let trimmed = slug.trim_matches(['-', '.']);
    if trimmed.is_empty() {
        "run".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Manual merges and branch checks may run in a different process. Restore
/// the saved policy before running any command from the candidate.
fn restore_check_policy(repo: &Path, run_dir: &Path, ctx: &RunContext) -> io::Result<()> {
    let flags = load_run_flags(run_dir);
    let wrapper = ctx
        .gate_wrapper()
        .or_else(|| flags.as_ref()?.gate_wrapper.clone());
    if ctx.gate_sandbox().is_none() {
        let cfg = crate::config::SwarmConfig::load_for_repo(repo)?;
        ctx.configure_checks(
            repo,
            run_dir,
            cfg.as_ref(),
            flags.as_ref().map(|f| f.sandbox_mode.as_str()),
        )?;
    }
    if wrapper.is_some() {
        ctx.set_gate_wrapper(wrapper.as_deref());
    }
    Ok(())
}

pub(crate) fn run_shell_check(
    cwd: &Path,
    script: &str,
    log_path: &Path,
    timeout: Option<Duration>,
    ctx: &RunContext,
) -> io::Result<bool> {
    Ok(shell_check_code(cwd, script, log_path, timeout, ctx)? == Some(0))
}

fn shell_check_code(
    cwd: &Path,
    script: &str,
    log_path: &Path,
    timeout: Option<Duration>,
    ctx: &RunContext,
) -> io::Result<Option<i32>> {
    let log = File::create(log_path)?;
    let mut cmd = crate::process::gate_shell(ctx, script, cwd);
    cmd.stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log);
    let mut child = spawn_in_group(&mut cmd)?;
    let status = wait_limited(&mut child, timeout, ctx)?;
    Ok(status.and_then(|s| s.code()))
}

fn refresh_static_html(dir: &Path) {
    let html = dir.join("blocks.html");
    if html.is_file() {
        if let Ok(page) = crate::blocks::render_viz_html(dir, None) {
            let _ = swarm_workspace::write_atomic(&html, page.as_bytes());
        }
    }
}

/// Check the combined result once, after integration, even when there is no
/// merge: every landed task's `accept:` command again (when the run has more
/// than one task), then the requested outcome check if there is one. Check the
/// recorded commit in isolation, never a moving branch or the user's working
/// directory. A deferred check follows unfinished tasks.
pub fn branch_final_check(
    run_dir: &Path,
    check: Option<&str>,
    complete: bool,
    timeout: Option<Duration>,
) -> io::Result<bool> {
    let dir = run_dir.canonicalize()?;
    if check.is_some_and(|check| check.trim().is_empty()) {
        return Err(io::Error::other("empty final check"));
    }
    if !complete {
        if let Some(check) = check {
            write_atomic(&dir.join("branch-final-check.sh"), check.as_bytes())?;
            save_manifest_extra(&dir, "branch_final_check", "deferred")?;
            eprintln!("swarm: final check deferred until the remaining tasks land");
        }
        return Ok(false);
    }
    let recheck_acceptance = acceptance_needs_recheck(&dir)?;
    if check.is_none() && !recheck_acceptance {
        return Ok(true);
    }
    let manifest = load_run_manifest(&dir)?;
    let tip = verified_resume_base(&dir, &manifest)?;
    let _activity = activity::acquire(&dir, "final")?;
    let tracking = crate::progress::Final::start(&dir, refresh_static_html);
    let log = dir.join("branch-final-check.log");
    let tree = dir.join("branch-final-check");
    save_manifest_extra(&dir, "branch_final_check", "checking")?;
    save_manifest_extra(&dir, "branch_final_candidate", &tip)?;
    let mut check_error = false;
    // Without an outcome check only the tasks' acceptance checks run again,
    // each into its own log; `branch-final-check.log` is then written only
    // when one of them fails.
    let shown_log = if check.is_some() {
        log.clone()
    } else {
        dir.join("branch-accept-<task number>.log")
    };
    eprintln!(
        "swarm: checking the combined result at {tip} (see {})",
        shown_log.display()
    );
    let outcome = (|| -> io::Result<bool> {
        let ctx = RunContext::nested_check();
        restore_check_policy(&manifest.repo, &dir, &ctx)?;
        let source = if read_git(&manifest.repo, &["cat-file", "-t", &tip]).is_ok() {
            manifest.repo
        } else {
            dir.join("objects.git")
        };
        // The check runs worker-authored code in this checkout. Its Git
        // directory stays with the coordinator, outside the tree, and the
        // tree's `.git` leads to no repository's configuration.
        fs::create_dir(&tree)?;
        crate::worker_git::create_detached_checkout(&source, &tree, &tip)?;
        let mut passed = true;
        if recheck_acceptance {
            if let Some(failed) =
                rerun_acceptance(&dir, &tree, "branch-accept", timeout, &tracking, &ctx)?
            {
                // The one log `swarm next` and `swarm review` point to.
                write_atomic(&log, format!("{failed}\n").as_bytes())?;
                eprintln!("swarm: {failed}");
                passed = false;
            }
        }
        if passed {
            if let Some(check) = check {
                let _activity = crate::progress::final_span(&tracking, "Final check", "");
                let code = shell_check_code(&tree, check, &log, timeout, &ctx)?;
                check_error = !matches!(code, Some(0 | 1));
                passed = code == Some(0);
            }
        }
        if git(&tree, &["rev-parse", "HEAD"])? != tip
            || !git(&tree, &["status", "--porcelain", "--untracked-files=no"])?.is_empty()
        {
            return Err(io::Error::other(
                "final check changed the candidate checkout",
            ));
        }
        Ok(passed)
    })();
    crate::worker_git::remove_checkout(&tree)?;
    let passed = matches!(outcome, Ok(true));
    save_manifest_extra(
        &dir,
        "branch_check_error",
        if check_error || outcome.is_err() {
            "true"
        } else {
            "false"
        },
    )?;
    save_manifest_extra(
        &dir,
        "branch_final_check",
        if passed { "passed" } else { "failed" },
    )?;
    if !passed {
        eprintln!("swarm: final check failed. Regroup at {tip}. Review {} and assign the failed outcome as a new task. No workers will be retried.", log.display());
    } else {
        let what = if check.is_some() {
            "final check"
        } else {
            "acceptance checks"
        };
        eprintln!("swarm: {what} passed at {tip}");
    }
    outcome
}

fn verify_combined_tree(
    run_dir: &Path,
    tree: &Path,
    branch: &str,
    timeout: Option<Duration>,
    tracking: &Option<crate::progress::Final<'_>>,
    ctx: &RunContext,
) -> io::Result<()> {
    // A merge with no run still gets a manifest here: it holds only the
    // `extra` lines that record the merge, and names no test command.
    let records_a_run = run_dir.join("results.tsv").try_exists()?
        || fs::read_to_string(run_dir.join("run-manifest.tsv"))?
            .lines()
            .any(|line| !line.starts_with("extra\t"));
    if records_a_run {
        let manifest = load_run_manifest(run_dir)?;
        let log = run_dir.join("merge-test.log");
        let combined = crate::progress::final_span(tracking, "Combined tests", "");
        let passed = run_shell_check(tree, &manifest.test, &log, timeout, ctx)?;
        drop(combined);
        if !passed {
            return Err(io::Error::other(format!(
                "combined tree failed tests; kept {branch} (see {})",
                log.display()
            )));
        }
        if let Some(failed) =
            rerun_acceptance(run_dir, tree, "merge-accept", timeout, tracking, ctx)?
        {
            return Err(io::Error::other(format!(
                "combined tree failed acceptance; kept {branch} ({failed})"
            )));
        }
    }
    Ok(())
}

/// One task's `accept:` command, to run again on a combined commit.
struct LandedAcceptance {
    /// 1-based task number: the task ran as `agent-<number>`.
    number: usize,
    task: String,
    check: String,
}

/// The `accept:` command of every task of the run that has one and is not
/// recorded as rejected. The second value is how many tasks the run has.
fn landed_acceptance(run_dir: &Path) -> io::Result<(Vec<LandedAcceptance>, usize)> {
    let results_path = run_dir.join("results.tsv");
    let manifest_path = run_dir.join("run-manifest.tsv");
    let saved = resume::read_optional(&manifest_path)?;
    let results = resume::read_optional(&results_path)?;
    // A standalone merge can have just the publication record (including
    // legacy writers without a final newline) and an extras-only manifest.
    let publication_only = results
        .strip_suffix('\n')
        .unwrap_or(&results)
        .strip_prefix("# published\trefs/heads/")
        .and_then(|line| line.split_once('\t'))
        .is_some_and(|(branch, sha)| {
            !branch.is_empty()
                && !branch.contains('\n')
                && swarm_workspace::nofollow::is_object_id(sha)
        });
    if (publication_only || !results_path.try_exists()?)
        && (saved.ends_with('\n') || !manifest_path.try_exists()?)
        && saved.lines().all(|line| {
            line.starts_with("extra\tauto_merge_") || line.starts_with("extra\trollback_ref\t")
        })
    {
        return Ok((Vec::new(), 0));
    }
    let manifest = parse_manifest(run_dir, &saved)?;
    if !publication_only && !results.is_empty() && !results.ends_with('\n') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("incomplete last record in {}", results_path.display()),
        ));
    }
    let run = disposition(&results, manifest_extra(&saved, "completed_tasks"));
    // Follow-ups can invalidate earlier checks, including after resume. Their
    // worker-written frontmatter can never authorize a shell command.
    let (spawned, _) = resume::spawned_tasks(run_dir, manifest.tasks.len(), &results, &saved)?;
    let count = manifest.tasks.len() + spawned.len();
    for agent in run.rows.keys() {
        let slot = agent.strip_suffix("-rescue").unwrap_or(agent);
        if run.task_completed(slot)
            && slot
                .strip_prefix("agent-")
                .and_then(|s| s.parse::<usize>().ok())
                .is_none_or(|n| !(1..=count).contains(&n))
        {
            return Err(io::Error::other(format!(
                "missing task record for {agent} in {}",
                run_dir.display()
            )));
        }
    }
    let snapshots = manifest_extra(&saved, "task_snapshots");
    let legacy_without_inputs = snapshots.is_none() && !run_dir.join("task-inputs").try_exists()?;
    let mut checks = Vec::new();
    for (i, path) in manifest.tasks.iter().enumerate() {
        let agent = format!("agent-{}", i + 1);
        let completed = run.task_completed(&agent);
        if !completed
            && (run.rows.contains_key(&agent) || run.rows.contains_key(&format!("{agent}-rescue")))
        {
            continue;
        }
        // A resumed legacy task may have completed before snapshots existed.
        // Never read a newly planted file for an input we did not save.
        if run
            .rows
            .get(&agent)
            .is_some_and(|row| row.outcome == "carried")
            && snapshots
                .as_ref()
                .is_some_and(|list| !list.split(',').any(|n| n.parse::<usize>() == Ok(i)))
        {
            continue;
        }
        let snapshot = user_task_snapshot_path(Path::new(""), i, Path::new(path));
        let task = match crate::worker_git::read_tree_file(run_dir, &snapshot, u64::MAX) {
            Ok(bytes) => String::from_utf8(bytes).map_err(|_| {
                io::Error::other(format!("invalid UTF-8 in {}", snapshot.display()))
            })?,
            // Legacy manifests may have neither results nor recorded inputs.
            Err(error) if error.kind() == io::ErrorKind::NotFound && legacy_without_inputs => {
                continue
            }
            Err(error) => {
                return Err(io::Error::new(
                    error.kind(),
                    format!("reading {}: {error}", run_dir.join(snapshot).display()),
                ))
            }
        };
        if let Some(check) = crate::dag::parse_task_file(&task, path).0.accept {
            checks.push(LandedAcceptance {
                number: i + 1,
                task: path.clone(),
                check,
            });
        }
    }
    Ok((checks, count))
}

/// True when a run's acceptance checks need another pass on its final commit:
/// it has more than one task, so a task that landed later can have undone what
/// an earlier task's check proved.
fn acceptance_needs_recheck(run_dir: &Path) -> io::Result<bool> {
    let (checks, tasks) = landed_acceptance(run_dir)?;
    Ok(tasks > 1 && !checks.is_empty())
}

/// Run every landed task's `accept:` command in `tree`, each with its own log
/// `<log_stem>-<number>.log` in the run directory, and record the results in
/// `final-acceptance.tsv`. `Some(description)` names the first task whose
/// command fails.
fn rerun_acceptance(
    run_dir: &Path,
    tree: &Path,
    log_stem: &str,
    timeout: Option<Duration>,
    tracking: &Option<crate::progress::Final<'_>>,
    ctx: &RunContext,
) -> io::Result<Option<String>> {
    let commit = git(tree, &["rev-parse", "HEAD"])?;
    let mut record = format!("commit\t{commit}\n");
    let mut failed = None;
    for accept in landed_acceptance(run_dir)?.0 {
        // Every check runs, also after one fails: the report lists them all.
        let name = format!("{log_stem}-{}.log", accept.number);
        let log = run_dir.join(&name);
        let cmd = format!(
            "export SWARM_ACCEPT_TASK=agent-{}\n{}",
            accept.number, accept.check
        );
        let _activity = crate::progress::final_span(
            tracking,
            "Final acceptance",
            &format!("agent-{}", accept.number),
        );
        // Each acceptance check sees the same committed input. A file left
        // by one check must not satisfy the next check or the final check.
        let passed = crate::repository::in_checkout(
            &crate::worker_git::fetch_source(tree),
            run_dir,
            &commit,
            |clean| {
                let passed = run_shell_check(clean, &cmd, &log, timeout, ctx)?;
                if git(clean, &["rev-parse", "HEAD"])? != commit
                    || !git(clean, &["status", "--porcelain", "--untracked-files=no"])?.is_empty()
                {
                    return Err(io::Error::other(format!(
                        "acceptance check of agent-{} changed the candidate checkout",
                        accept.number
                    )));
                }
                Ok(passed)
            },
        )?;
        let result = if passed { "passed" } else { "failed" };
        let _ = writeln!(record, "agent-{}\t{result}\t{name}", accept.number);
        if !passed && failed.is_none() {
            failed = Some(format!(
                "acceptance check of agent-{} ({}) fails on the combined commit; see {}",
                accept.number,
                accept.task,
                log.display()
            ));
        }
    }
    // What the run report cites: which commit was checked, and each result.
    write_atomic(&run_dir.join(FINAL_ACCEPTANCE), record.as_bytes())?;
    Ok(failed)
}

/// Check the caller's choice before a manual merge writes any run records.
/// The merge itself checks the publication and both branch tips again.
pub fn manual_merge_run(repo: &Path, branch: &str, dir: &Path) -> io::Result<RunManifest> {
    let manifest = load_run_manifest(dir)?;
    let refuse =
        |reason: &str| io::Error::other(format!("cannot merge run {}: {reason}", dir.display()));
    if repo.canonicalize()? != manifest.repo.canonicalize()? {
        return Err(refuse(&format!(
            "the run belongs to {}, not {}",
            manifest.repo.display(),
            repo.display()
        )));
    }
    if load_manifest_extra(dir, "goal_session").is_some() {
        return Err(refuse(
            "goal sessions are branch-only and use pinned checks",
        ));
    }
    if activity::live(dir, 0) || activity::resume_reserved(dir) {
        return Err(refuse("the run is still active"));
    }
    if dir.join("auto-merge.json").exists() || load_manifest_extra(dir, "rollback_ref").is_some() {
        return Err(refuse("the run already has a recorded merge"));
    }
    if matches!(
        load_manifest_extra(dir, "branch_final_check").as_deref(),
        Some("failed" | "checking")
    ) {
        return Err(refuse(
            "the branch final check has no passing result. Review branch-final-check.log",
        ));
    }
    let short = branch.strip_prefix("refs/heads/").unwrap_or(branch);
    let recorded = manifest
        .branch
        .strip_prefix("refs/heads/")
        .unwrap_or(&manifest.branch);
    let run = load_run_disposition(dir)?;
    let reference = format!("refs/heads/{short}");
    let Some(published) = run.publication else {
        return Err(refuse("no final publication in results.tsv"));
    };
    if recorded != short
        || published.status != "published"
        || (published.ref_name != reference && published.ref_name != short)
        || (!run.verified_tip.is_empty() && run.verified_tip != published.tip)
        || git(repo, &["show-ref", "--verify", "--hash", &reference])
            .ok()
            .as_ref()
            != Some(&published.tip)
    {
        return Err(refuse(&format!(
            "{reference} does not match the verified publication of {recorded} at {}",
            published.tip
        )));
    }
    Ok(manifest)
}

// Recognize common shell lists without expanding or running anything. Keep the
// original spelling of words so quoted spaces and escaped syntax stay significant.
fn check_words(script: &str) -> Vec<&str> {
    let mut words = Vec::new();
    let mut chars = script.char_indices().peekable();
    let mut start = None;
    let mut quote = None;
    while let Some((i, ch)) = chars.next() {
        if ch == '\\' && quote != Some('\'') {
            if start.is_none() && chars.next_if(|&(_, c)| c == '\n').is_some() {
                continue;
            }
            start.get_or_insert(i);
            chars.next();
        } else if let Some(q) = quote {
            if ch == q {
                quote = None;
            }
        } else if matches!(ch, '\'' | '"' | '`') {
            start.get_or_insert(i);
            quote = Some(ch);
        } else if ch == '#' && start.is_none() {
            while chars.next_if(|&(_, c)| c != '\n').is_some() {}
        } else if ch.is_whitespace()
            || matches!(ch, ';' | '|')
            || (ch == '&' && chars.peek().is_some_and(|&(_, c)| c == '&'))
        {
            if let Some(begin) = start.take() {
                words.push(&script[begin..i]);
            }
            match ch {
                '&' | '|' if chars.next_if(|&(_, c)| c == ch).is_some() => {
                    words.push(&script[i..i + 2]);
                }
                '|' => words.push("|"),
                ';' | '\n'
                    if !matches!(words.last().copied(), None | Some(";" | "&&" | "||" | "|")) =>
                {
                    words.push(";");
                }
                _ => {}
            }
        } else {
            start.get_or_insert(i);
        }
    }
    if let Some(begin) = start {
        words.push(&script[begin..]);
    }
    if words.last() == Some(&";") {
        words.pop();
    }
    words
}

fn normalized_check(script: &str) -> Vec<&str> {
    fn separator(word: &&str) -> bool {
        matches!(*word, ";" | "&&" | "||" | "|")
    }
    fn succeeds(words: &[&str]) -> bool {
        matches!(
            words,
            ["true" | "/bin/true" | "/usr/bin/true" | ":", ..] | ["exit", "0"]
        )
    }

    let mut words = check_words(script);
    let mut first = 0;
    while let Some(len) = words[first..].iter().position(separator) {
        let end = first + len;
        if !succeeds(&words[first..end]) {
            break;
        }
        if words[end] == "|" {
            break;
        }
        if words[first] == "exit" {
            return Vec::new();
        }
        first = end + 1;
        // Skip unreachable fallbacks, keeping any subsequent check.
        while words[first - 1] == "||" {
            let Some(next) = words[first..]
                .iter()
                .position(|w| matches!(*w, ";" | "&&" | "||"))
            else {
                return Vec::new();
            };
            first += next + 1;
        }
    }
    words.drain(..first);
    // A trailing && true preserves the previous status. A fallback like
    // || true or a separate final success command masks a failure.
    while let Some(end) = words.iter().rposition(separator) {
        if !succeeds(&words[end + 1..]) {
            return words;
        }
        if words[end] != "&&" {
            return Vec::new();
        }
        words.truncate(end);
    }
    if succeeds(&words) {
        words.clear();
    }
    words
}

/// Check caller-supplied evidence before spending a worker turn. Shell commands
/// are opaque, so the caller still owns the behavioral assertions.
pub fn require_independent_check<'a>(
    check: Option<&'a str>,
    project_gate: &str,
) -> io::Result<&'a str> {
    let command = check.unwrap_or_default();
    let simple = normalized_check(command);
    if simple.is_empty() || simple == normalized_check(project_gate) {
        return Err(io::Error::other(
            "auto-merge requires an independent --final-check (MCP final_check) that tests behavior beyond the project gate. Supply a check or use --no-auto-merge",
        ));
    }
    Ok(command)
}

/// Compare the coordinator command with each original task check both before
/// dispatch and against the recorded inputs at merge time.
pub fn check_distinct_acceptance(command: &str, task: &str, accept: &str) -> io::Result<()> {
    let simple = normalized_check(command);
    if simple.is_empty() {
        return Err(io::Error::other(format!(
            "--final-check must test behavior independently of the acceptance check for {task}"
        )));
    }
    if simple == normalized_check(accept) {
        return Err(io::Error::other(format!(
            "--final-check repeats the acceptance check for {task}. Supply an independent behavioral check"
        )));
    }
    Ok(())
}

/// Publishing directly into the target would move it before the check.
pub fn check_merge_destination(repo: &Path, branch: &str) -> io::Result<()> {
    let head = git(repo, &["symbolic-ref", "--quiet", "HEAD"])?;
    if head == format!("refs/heads/{branch}") || head == branch {
        return Err(io::Error::other(format!(
            "automatic integration needs a separate run branch, not {branch}. Use integration/work"
        )));
    }
    Ok(())
}

/// Restore the original coordinator command for a partial run. The caller
/// must still validate it before automatically merging the resumed branch.
pub fn saved_final_check(dir: &Path, auto_merge: bool) -> io::Result<Option<String>> {
    let file = if load_manifest_extra(dir, "branch_final_check").as_deref() == Some("deferred") {
        "branch-final-check.sh"
    } else if auto_merge
        && load_manifest_extra(dir, "auto_merge_main").as_deref() == Some("with-check")
    {
        "main-final-check.sh"
    } else {
        return Ok(None);
    };
    crate::worker_git::read_text_no_follow(&dir.join(file))
        .map(Some)
        .map_err(|err| io::Error::other(format!("cannot restore final check {file}: {err}")))
}

/// Automatic callers must supply an independent outcome check even when
/// the project gate and every task acceptance check have passed.
#[allow(clippy::too_many_arguments)]
pub fn auto_merge_branch(
    repo: &Path,
    integration_branch: &str,
    base_sha: &str,
    final_check: Option<&str>,
    post_merge: Option<&str>,
    run_dir: &Path,
    timeout: Option<Duration>,
    ctx: &RunContext,
) -> io::Result<AutoMergeOutcome> {
    let manifest = if run_dir.join("run-manifest.tsv").exists() {
        Some(load_run_manifest(run_dir)?)
    } else {
        None
    };
    let check = require_independent_check(final_check, manifest.as_ref().map_or("", |m| &m.test))?;
    for task in landed_acceptance(run_dir)?.0 {
        check_distinct_acceptance(check, &task.task, &task.check)?;
    }
    manual_merge_branch(
        repo,
        integration_branch,
        base_sha,
        Some(check),
        post_merge,
        run_dir,
        timeout,
        ctx,
    )
}

/// Verify and merge `integration_branch` into the source repository's currently
/// checked-out branch (`main`), recording a rollback ref at
/// `refs/swarm/pre-merge/<slug>`. A manual request can omit the outcome check.
#[allow(clippy::too_many_arguments)]
pub fn manual_merge_branch(
    repo: &Path,
    integration_branch: &str,
    base_sha: &str,
    final_check: Option<&str>,
    post_merge: Option<&str>,
    run_dir: &Path,
    timeout: Option<Duration>,
    ctx: &RunContext,
) -> io::Result<AutoMergeOutcome> {
    merge_branch_checked(
        repo,
        integration_branch,
        base_sha,
        None,
        final_check,
        post_merge,
        run_dir,
        timeout,
        ctx,
    )
}

/// An explicit visualizer merge with no final check, after `test` (the run's own
/// test command) passes once more on the commit about to be merged. That is
/// a test gate, logged to `merge-test.log`: it never writes `final-check.log`,
/// which is evidence of an explicit outcome check.
pub fn auto_merge_branch_retested(
    repo: &Path,
    integration_branch: &str,
    base_sha: &str,
    test: &str,
    run_dir: &Path,
    timeout: Option<Duration>,
    ctx: &RunContext,
) -> io::Result<AutoMergeOutcome> {
    merge_branch_checked(
        repo,
        integration_branch,
        base_sha,
        Some(test),
        None,
        None,
        run_dir,
        timeout,
        ctx,
    )
}

#[allow(clippy::too_many_arguments)]
fn merge_branch_checked(
    repo: &Path,
    integration_branch: &str,
    _base_sha: &str,
    test_rerun: Option<&str>,
    final_check: Option<&str>,
    post_merge: Option<&str>,
    run_dir: &Path,
    timeout: Option<Duration>,
    ctx: &RunContext,
) -> io::Result<AutoMergeOutcome> {
    let _activity = activity::acquire(run_dir, "merge")?;
    let tracking = crate::progress::Final::start(run_dir, refresh_static_html);
    // The checks below run code the workers wrote: keep the run's sandbox.
    restore_check_policy(repo, run_dir, ctx)?;
    // Preserve an incomplete attempt even if we stop before auto-merge.json.
    let _ = save_manifest_extra(run_dir, "auto_merge_result", "started");
    check_clean_worktree(repo)?;
    let target_ref = git(repo, &["symbolic-ref", "--quiet", "--no-recurse", "HEAD"])?;
    let target_branch = target_ref
        .strip_prefix("refs/heads/")
        .ok_or_else(|| {
            io::Error::other(format!("HEAD points outside local branches: {target_ref}"))
        })?
        .to_owned();
    if (ctx.pilot.is_some() || load_manifest_extra(run_dir, "auto_merge_main").is_some())
        && target_branch != "main"
    {
        return Err(io::Error::other(
            "checkout switched away from main; integration branch kept",
        ));
    }
    let _ = save_manifest_extra(run_dir, "auto_merge_target", &target_branch);
    let previous_tip = git(repo, &["rev-parse", "HEAD"])?;

    let branch_ref = if integration_branch.starts_with("refs/heads/") {
        integration_branch.to_owned()
    } else {
        format!("refs/heads/{integration_branch}")
    };
    let short_integration = branch_ref
        .strip_prefix("refs/heads/")
        .unwrap_or(integration_branch);
    let publication = load_run_disposition(run_dir)?.publication;
    if let Some(published) = &publication {
        let recorded_branch = published
            .ref_name
            .strip_prefix("refs/heads/")
            .unwrap_or(&published.ref_name);
        if !matches!(published.status.as_str(), "published" | "noop")
            || recorded_branch != short_integration
        {
            return Err(io::Error::other(format!(
                "run recorded {} at {}; merge requires a published {branch_ref}",
                published.status, published.ref_name
            )));
        }
    } else if run_dir.join("results.tsv").is_file() {
        return Err(io::Error::other("run has no final publication record"));
    }
    let integration_tip = git(repo, &["show-ref", "--verify", "--hash", &branch_ref])?;
    if let Some(published) = &publication {
        if published.tip != integration_tip {
            return Err(io::Error::other(format!(
                "{branch_ref} moved since publication at {}; current tip is {integration_tip}",
                published.tip
            )));
        }
        if published.status == "noop" && integration_tip != previous_tip {
            return Err(io::Error::other("run recorded no new publication to merge"));
        }
    }

    if let Some(pilot) = &ctx.pilot {
        pilot.before_merge(&integration_tip, &previous_tip)?;
    }

    let lock_and_recheck = || {
        let lock = publication_lock(repo)?;
        verify_destination(repo, repo, &target_ref, &previous_tip).map_err(|error| {
            io::Error::other(format!(
                "branch changed during verification: {error}. Branch {short_integration} kept"
            ))
        })?;
        if git(repo, &["show-ref", "--verify", "--hash", &branch_ref])? != integration_tip {
            return Err(io::Error::other(format!(
                "{branch_ref} moved; integration branch kept"
            )));
        }
        Ok(lock)
    };

    if integration_tip == previous_tip {
        let _lock = lock_and_recheck()?;
        if short_integration != target_branch
            && publication.as_ref().is_none_or(|p| p.status == "published")
        {
            let _ = git(repo, &["branch", "-d", "--", short_integration]);
        }
        let _ = save_manifest_extra(run_dir, "auto_merge_result", "already_present");
        return Ok(AutoMergeOutcome {
            target_branch,
            rollback_ref: String::new(),
            previous_tip: previous_tip.clone(),
            merged_tip: previous_tip,
            fast_forwarded: true,
        });
    }

    // When main advanced, build the combined commit off-branch. A failed
    // verification must never require resetting the user's checkout.
    // A supplied base is a hint, never evidence of ancestry.
    let fast_forwarded = git_command(repo)
        .args([
            "merge-base",
            "--is-ancestor",
            &previous_tip,
            &integration_tip,
        ])
        .status()?
        .success();
    let mut candidate = integration_tip.clone();
    // Each task's acceptance check passed on the tip it landed on, which is
    // the final tip only for the last one. Check them all on the commit that
    // is about to be merged. Autopilot applies its own pinned checks.
    let recheck_acceptance =
        fast_forwarded && ctx.pilot.is_none() && acceptance_needs_recheck(run_dir)?;
    if !fast_forwarded
        && publication.is_none()
        && ctx.pilot.is_none()
        && test_rerun.is_none()
        && final_check.is_none_or(|cmd| cmd.trim().is_empty())
    {
        return Err(io::Error::other(format!(
            "{target_branch} and {short_integration} have diverged. A combined commit needs a run or a final check"
        )));
    }
    if !fast_forwarded || final_check.is_some() || test_rerun.is_some() || recheck_acceptance {
        let verify_dir = run_dir.canonicalize()?.join("final-check-worktree");
        let start = if fast_forwarded {
            &integration_tip
        } else {
            &previous_tip
        };
        // Not a linked worktree of the user's repository: the checks below
        // run worker-authored code here, and a worktree's `.git` would lead
        // it to the repository's own `config`. The checkout shares only the
        // repository's object store, so the merge commit made here can still
        // be fast-forwarded to.
        // The merge activity lock is held, so a directory already here was
        // left by a merge that was killed during verification.
        if fs::symlink_metadata(&verify_dir).is_ok() {
            crate::worker_git::remove_checkout(&verify_dir).map_err(|error| {
                io::Error::new(
                    error.kind(),
                    format!(
                        "cannot remove the leftover verification checkout {}: {error}; remove it and merge again",
                        verify_dir.display()
                    ),
                )
            })?;
        }
        fs::create_dir(&verify_dir).map_err(|error| {
            io::Error::new(
                error.kind(),
                format!("cannot create {}: {error}", verify_dir.display()),
            )
        })?;
        let verified = (|| -> io::Result<()> {
            crate::worker_git::create_detached_checkout(repo, &verify_dir, start)?;
            if !fast_forwarded {
                checked(
                    git_command(&verify_dir).args(["merge", "--no-edit", &integration_tip]),
                    "auto-merge against moved target",
                )?;
                candidate = git(&verify_dir, &["rev-parse", "HEAD"])?;
                if ctx.pilot.is_none() {
                    verify_combined_tree(
                        run_dir,
                        &verify_dir,
                        short_integration,
                        timeout,
                        &tracking,
                        ctx,
                    )?;
                }
            }
            if let Some(test) = test_rerun {
                let log = run_dir.join("merge-test.log");
                let _activity = crate::progress::final_span(&tracking, "Combined tests", "");
                if !run_shell_check(&verify_dir, test, &log, timeout, ctx)? {
                    // Not a final check: that result points at
                    // final-check.log, which this rerun never writes.
                    let _ = save_manifest_extra(run_dir, "auto_merge_result", "merge_test_failed");
                    return Err(io::Error::other(format!(
                        "tests failed before merge (see {}); branch {short_integration} kept for inspection",
                        log.display()
                    )));
                }
            }
            if recheck_acceptance {
                if let Some(failed) = rerun_acceptance(
                    run_dir,
                    &verify_dir,
                    "merge-accept",
                    timeout,
                    &tracking,
                    ctx,
                )? {
                    let _ = save_manifest_extra(run_dir, "auto_merge_result", "acceptance_failed");
                    return Err(io::Error::other(format!(
                        "{failed}; not merged, branch {short_integration} kept for inspection"
                    )));
                }
            }
            // On moved main check the actual combined diff. The pilot supplies
            // its pinned project and goal checks independently of run files.
            if let Some(pilot) = &ctx.pilot {
                pilot.check_diff(&verify_dir, &previous_tip, &candidate)?;
            }
            let check_candidate = || -> io::Result<()> {
                if git(&verify_dir, &["rev-parse", "HEAD"])? != candidate
                    || !git(
                        &verify_dir,
                        &["status", "--porcelain", "--untracked-files=no"],
                    )?
                    .is_empty()
                {
                    return Err(io::Error::other(
                        "verification changed the candidate checkout",
                    ));
                }
                Ok(())
            };
            if let Some(check) = final_check {
                // A preceding test can leave ignored or untracked files.
                // Give the independent check a pristine copy of the exact tip.
                if test_rerun.is_some() || !fast_forwarded {
                    check_candidate()?;
                    crate::worker_git::remove_checkout(&verify_dir)?;
                    fs::create_dir(&verify_dir)?;
                    crate::worker_git::create_detached_checkout(repo, &verify_dir, &candidate)?;
                }
                let log = run_dir.join("final-check.log");
                let _activity = crate::progress::final_span(&tracking, "Final check", "");
                if !run_shell_check(&verify_dir, check, &log, timeout, ctx)? {
                    let _ = save_manifest_extra(run_dir, "auto_merge_result", "final_check_failed");
                    return Err(io::Error::other(format!(
                        "final check failed before auto-merge (see {}); branch {short_integration} kept for inspection",
                        log.display()
                    )));
                }
            }
            check_candidate()?;
            Ok(())
        })();
        let cleanup = crate::worker_git::remove_checkout(&verify_dir);
        verified?;
        cleanup?;
    }

    // Check both identities again after potentially long verification.
    let lock = lock_and_recheck()?;
    if check_clean_worktree(repo)? != previous_tip {
        return Err(io::Error::other(
            "branch changed during verification; integration branch kept",
        ));
    }
    if let Some(pilot) = &ctx.pilot {
        pilot.before_merge(&integration_tip, &previous_tip)?;
    }
    if ctx.stopped() {
        return Err(io::Error::other(
            "stopped before merge, integration branch kept",
        ));
    }
    let slug = sanitize_ref_slug(short_integration);
    let rollback_ref = format!("refs/swarm/pre-merge/{slug}");
    checked(
        git_command(repo).args(["update-ref", &rollback_ref, &previous_tip]),
        "save pre-merge rollback ref",
    )?;
    verify_destination(repo, repo, &target_ref, &previous_tip).map_err(|error| {
        io::Error::other(format!(
            "before merge: {error}. Branch {short_integration} kept, rollback ref {rollback_ref}"
        ))
    })?;
    // `--no-overwrite-ignore`: the clean-tree check above cannot see ignored
    // files, and a plain fast-forward would silently replace one of them when
    // the merged commits add the same path.
    let merged = git_command(repo)
        .args(FF_ONLY_MERGE)
        .arg(&candidate)
        .output()?;
    if !merged.status.success() {
        return Err(io::Error::other(format!(
            "could not fast-forward {target_branch} without overwriting local files; nothing was changed and branch {short_integration} is kept: {}",
            String::from_utf8_lossy(&merged.stderr).trim()
        )));
    }

    verify_destination(repo, repo, &target_ref, &candidate).map_err(|error| {
        io::Error::other(format!(
            "after merge: {error}. Branch {short_integration} kept. Inspect the reflog before retrying (rollback ref {rollback_ref} at {previous_tip})"
        ))
    })?;
    let merged_tip = candidate;
    // Lets `swarm rollback` check the branch and spot commits made afterwards.
    let _ = save_rollback_record(repo, &rollback_ref, &target_branch, &merged_tip);
    let _ = git(repo, &["branch", "-d", "--", short_integration]);
    // Saved before the post-merge hook, so a failing hook still leaves the ref
    // discoverable. Best effort: a standalone merge may have no usable run dir.
    let _ = save_manifest_extra(run_dir, "rollback_ref", &rollback_ref);
    drop(lock);

    // 4. Optional `--post-merge` hook (e.g. rebuild binary or push).
    if let Some(post_cmd) = post_merge {
        let log_path = run_dir.join("post-merge.log");
        let hook = run_shell_check(repo, post_cmd, &log_path, timeout, ctx);
        if !matches!(hook, Ok(true)) {
            let reason = hook
                .err()
                .map_or_else(String::new, |error| format!(": {error}"));
            let _ = save_manifest_extra(run_dir, "auto_merge_result", "post_merge_failed");
            return Err(io::Error::other(format!(
                "{short_integration} was merged into {target_branch}, but the post-merge hook failed{reason} (see {}); the merge is kept and its rollback ref saved at {rollback_ref}",
                log_path.display()
            )));
        }
    }

    let _ = write_atomic(
        &run_dir.join("auto-merge.json"),
        format!(
            "{{\"target_branch\":\"{}\",\"rollback_ref\":\"{}\",\"previous_tip\":\"{previous_tip}\",\"merged_tip\":\"{merged_tip}\",\"fast_forwarded\":{fast_forwarded}}}\n",
            crate::json::json_escape(&target_branch),
            crate::json::json_escape(&rollback_ref)
        )
        .as_bytes(),
    );

    let _ = save_manifest_extra(run_dir, "auto_merge_result", "merged");
    Ok(AutoMergeOutcome {
        target_branch,
        rollback_ref,
        previous_tip,
        merged_tip,
        fast_forwarded,
    })
}

/// The ref namespaces `swarm rollback` may reset a branch to.
use crate::rollback::{load_rollback_record, save_rollback_record, ROLLBACK_NAMESPACES};

/// What a rollback did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RollbackOutcome {
    pub branch: String,
    /// The commit the branch points at now.
    pub restored_tip: String,
    /// The commit the branch pointed at before the rollback.
    pub previous_tip: String,
    /// Where `previous_tip` was saved. Empty when the branch was already at
    /// the rollback point and nothing moved.
    pub saved_ref: String,
    /// One line per commit made after the merge that the rollback dropped.
    pub discarded: Vec<String>,
}

/// Turn what the user typed into the one ref it may name: an existing ref
/// under `refs/swarm/pre-merge/` or `refs/swarm/pre-publish/`. Anything that
/// git would read as a revision expression is refused.
fn rollback_ref_name(ref_or_slug: &str) -> io::Result<String> {
    let invalid = |why: &str| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "{ref_or_slug:?} is not a rollback ref ({why}); expected a ref under refs/swarm/pre-merge/ or refs/swarm/pre-publish/, as printed by the merge"
            ),
        )
    };
    if ref_or_slug.is_empty()
        || ref_or_slug.starts_with('-')
        || ref_or_slug
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || "~^:?*[\\".contains(c))
        || ref_or_slug.contains("..")
        || ref_or_slug.contains("@{")
    {
        return Err(invalid("revision syntax is not accepted"));
    }
    if !ref_or_slug.starts_with("refs/") {
        return Ok(format!(
            "refs/swarm/pre-merge/{}",
            sanitize_ref_slug(ref_or_slug)
        ));
    }
    if !ROLLBACK_NAMESPACES
        .iter()
        .any(|prefix| ref_or_slug.len() > prefix.len() && ref_or_slug.starts_with(prefix))
    {
        return Err(invalid("it is outside the rollback namespaces"));
    }
    Ok(ref_or_slug.to_owned())
}

/// Every rollback ref `repo` has, in the order git lists them.
pub fn rollback_refs(repo: &Path) -> io::Result<Vec<String>> {
    let mut args = vec!["for-each-ref", "--format=%(refname)"];
    args.extend(ROLLBACK_NAMESPACES);
    Ok(git(repo, &args)?.lines().map(str::to_owned).collect())
}

/// The error for a rollback ref that does not exist: it says what a rollback
/// covers and lists the refs that could have been meant.
fn rollback_ref_not_found(repo: &Path, full_ref: &str) -> io::Error {
    let covers = "`swarm rollback` only undoes a merge or publish that swarm made (`swarm merge`, --auto-merge, or a run published onto a checked-out branch); a merge made with plain `git merge` has no rollback ref";
    let detail = match rollback_refs(repo) {
        Err(_) => format!(
            "{} is not a Git repository, or its refs cannot be listed",
            repo.display()
        ),
        Ok(refs) if refs.is_empty() => {
            format!("{covers}. This repository has no rollback refs")
        }
        Ok(refs) => format!(
            "{covers}. Rollback refs in this repository:\n  {}",
            refs.join("\n  ")
        ),
    };
    io::Error::new(
        io::ErrorKind::NotFound,
        format!("rollback ref not found: {full_ref}. {detail}"),
    )
}

/// Restore `repo`'s current branch back to a saved `refs/swarm/pre-merge/...`
/// or `refs/swarm/pre-publish/...` checkpoint. Commits made after the merge
/// are never dropped: see [`rollback_merge_with`].
pub fn rollback_merge(repo: &Path, ref_or_slug: &str) -> io::Result<String> {
    rollback_merge_with(repo, ref_or_slug, false).map(|outcome| {
        // This caller only gets the restored tip back, so say here where the
        // tip that was left is kept.
        if !outcome.saved_ref.is_empty() {
            note_stderr(&format!(
                "swarm: saved the tip of {} before rollback ({}) at {}",
                outcome.branch, outcome.previous_tip, outcome.saved_ref
            ));
        }
        outcome.restored_tip
    })
}

/// Undo a merge by resetting the checked-out branch to a rollback ref.
///
/// The reset happens only when all of these hold: the ref exists under a
/// rollback namespace; the working tree is clean; the checked-out branch is
/// the one the ref was saved for (when that was recorded); and the rollback
/// point is an ancestor of the branch tip. If commits were made on the branch
/// after the merge, the rollback is refused unless `discard_later_commits` is
/// set. A ref with no record of the merge result (one saved before such
/// records existed) is treated the same way, because later commits cannot be
/// ruled out. The tip being left is first saved under
/// `refs/swarm/pre-rollback/<slug>`, so a rollback can itself be undone.
pub fn rollback_merge_with(
    repo: &Path,
    ref_or_slug: &str,
    discard_later_commits: bool,
) -> io::Result<RollbackOutcome> {
    let full_ref = rollback_ref_name(ref_or_slug)?;
    // `show-ref --verify` reads exactly this ref: no abbreviation, no syntax.
    let target_sha = git(repo, &["show-ref", "--verify", "--hash", &full_ref])
        .map_err(|_| rollback_ref_not_found(repo, &full_ref))?;
    let head = check_clean_worktree(repo).map_err(|err| {
        io::Error::other(
            err.to_string()
                .replace("auto-merge requires", "rollback requires"),
        )
    })?;
    let branch = git(repo, &["symbolic-ref", "--quiet", "--short", "HEAD"])?;
    let record = load_rollback_record(repo, &full_ref);
    if let Some(saved_for) = record
        .as_ref()
        .map(|record| record.branch.as_str())
        .filter(|saved_for| !saved_for.is_empty() && *saved_for != branch)
    {
        return Err(io::Error::other(format!(
            "{full_ref} was saved for branch {saved_for}, but {branch} is checked out; switch to {saved_for} before rolling back"
        )));
    }
    let contains = |ancestor: &str, tip: &str| {
        git_command(repo)
            .args(["merge-base", "--is-ancestor", ancestor, tip])
            .output()
            .is_ok_and(|out| out.status.success())
    };
    if !contains(&target_sha, &head) {
        return Err(io::Error::other(format!(
            "{full_ref} ({target_sha}) is not an ancestor of {branch} ({head}); resetting would not undo a merge, it would move {branch} onto unrelated history"
        )));
    }
    if target_sha == head {
        return Ok(RollbackOutcome {
            branch,
            restored_tip: target_sha,
            previous_tip: head,
            saved_ref: String::new(),
            discarded: Vec::new(),
        });
    }
    // Commits on the branch that neither the rollback point nor the merge
    // itself accounts for were made afterwards.
    let merged_tip = record
        .map(|record| record.merged_tip)
        // A commit is its own ancestor exactly when it still exists.
        .filter(|tip| !tip.is_empty() && contains(tip, tip));
    // The merge this ref was saved for is no longer on the branch: it was
    // rolled back already, and what is on the branch now is other work.
    if let Some(stale) = merged_tip
        .as_ref()
        .filter(|tip| !discard_later_commits && !contains(tip, &head))
    {
        let at_stake = git(
            repo,
            &["log", "--format=%h %s", &head, &format!("^{target_sha}")],
        )?;
        let lines: Vec<&str> = at_stake.lines().collect();
        let shown = lines
            .iter()
            .take(20)
            .copied()
            .collect::<Vec<_>>()
            .join("\n  ");
        let more = match lines.len().saturating_sub(20) {
            0 => String::new(),
            hidden => format!("\n  ... and {hidden} more"),
        };
        return Err(io::Error::other(format!(
            "{full_ref} does not match what is on {branch} now: it was saved for a merge that produced {stale}, and that commit is no longer on {branch} (the merge was already rolled back, or the branch was rewritten). The {} commit(s) on {branch} since the rollback point belong to other work:\n  {shown}{more}\nUse the rollback ref of the merge you mean (`git for-each-ref refs/swarm/pre-merge refs/swarm/pre-publish` lists them), or run `swarm rollback` with --discard-later-commits to drop these commits.",
            lines.len()
        )));
    }
    let discarded: Vec<String> = match &merged_tip {
        Some(merged_tip) => git(
            repo,
            &[
                "log",
                "--format=%h %s",
                &head,
                &format!("^{target_sha}"),
                &format!("^{merged_tip}"),
            ],
        )?
        .lines()
        .map(str::to_owned)
        .collect(),
        None => {
            // No record of what the merge produced: the ref was saved before
            // merges were recorded, or the recorded commit no longer exists.
            // The merge's own commits cannot be told from commits made after
            // it, so nothing may be assumed safe to drop.
            if !discard_later_commits {
                let at_stake = git(
                    repo,
                    &["log", "--format=%h %s", &head, &format!("^{target_sha}")],
                )?;
                let lines: Vec<&str> = at_stake.lines().collect();
                let shown = lines
                    .iter()
                    .take(20)
                    .copied()
                    .collect::<Vec<_>>()
                    .join("\n  ");
                let more = match lines.len().saturating_sub(20) {
                    0 => String::new(),
                    hidden => format!("\n  ... and {hidden} more"),
                };
                return Err(io::Error::other(format!(
                    "{full_ref} predates merge records: swarm did not record what the merge produced, so it cannot tell the merge's commits from commits made on {branch} afterwards. A rollback would drop these {} commit(s):\n  {shown}{more}\nRevert the merge instead, or check the list and run `swarm rollback` with --discard-later-commits.",
                    lines.len()
                )));
            }
            Vec::new()
        }
    };
    if !discarded.is_empty() && !discard_later_commits {
        return Err(io::Error::other(format!(
            "{} commit(s) were made on {branch} after the merge and a rollback would discard them:\n  {}\nRevert the merge instead, or run `swarm rollback` with --discard-later-commits to drop them.",
            discarded.len(),
            discarded.join("\n  ")
        )));
    }
    let slug = full_ref.rsplit('/').next().unwrap_or("run");
    let saved_ref = crate::publish::pin_without_clobber(
        repo,
        |n| crate::publish::numbered(&format!("refs/swarm/pre-rollback/{slug}"), n),
        &head,
        "swarm: tip before rollback",
        |_| false,
    )?;
    // Reported once, by the caller, from `saved_ref` in the outcome.
    checked(
        git_command(repo).args(["reset", "--hard", &target_sha]),
        "rollback branch to pre-merge ref",
    )?;
    Ok(RollbackOutcome {
        branch,
        restored_tip: target_sha,
        previous_tip: head,
        saved_ref,
        discarded,
    })
}

/// Why removing `run_dir`'s object store and worker checkouts now would lose
/// work or make the run impossible to resume. `None` means pruning is safe.
///
/// Pruning is safe only for a finished run: every task landed, the run
/// recorded where its verified work went, and that work is reachable from a
/// ref in the source repository rather than only from `<run-dir>/objects.git`.
pub fn prune_blocker(run_dir: &Path) -> Option<String> {
    let has_manifest = run_dir.join("run-manifest.tsv").is_file();
    if !has_manifest && !run_dir.join("results.tsv").is_file() {
        // Not a recorded run: nothing here can be resumed or published.
        return None;
    }
    let manifest = match load_run_manifest(run_dir) {
        Ok(manifest) => manifest,
        Err(error) => return Some(format!("the run manifest cannot be read ({error})")),
    };
    let tasks = match load_resume_tasks(run_dir, &manifest) {
        Ok(tasks) => tasks,
        Err(error) => return Some(format!("the task records cannot be read ({error})")),
    };
    if tasks.is_empty() {
        return Some("the run manifest lists no tasks".to_owned());
    }
    let pending = tasks.completed.iter().filter(|done| !**done).count();
    if pending > 0 {
        return Some(format!(
            "{pending} of {} tasks have not landed and `swarm resume` needs the run's object store",
            tasks.completed.len()
        ));
    }
    let run = match load_run_disposition(run_dir) {
        Ok(run) => run,
        Err(error) => return Some(format!("results.tsv cannot be read ({error})")),
    };
    let Some(publication) = &run.publication else {
        return Some("the run has no final publication record".to_owned());
    };
    match publication.status.as_str() {
        "published" | "staged" | "noop" => {}
        "conflict" => {
            return Some(format!(
                "publication ended in a conflict and the verified work has not reached {}",
                manifest.branch
            ))
        }
        other => return Some(format!("publication ended as {other:?}")),
    }
    let verified_tip = if run.verified_tip.is_empty() {
        &publication.tip
    } else {
        &run.verified_tip
    };
    let on_a_ref = |sha: &str| {
        !sha.is_empty()
            && read_git(
                &manifest.repo,
                &["for-each-ref", "--count=1", "--contains", sha],
            )
            .is_ok_and(|refs| !refs.trim().is_empty())
    };
    if !on_a_ref(verified_tip) {
        return Some(format!(
            "the verified tip {verified_tip} is not reachable from any ref in {}; its only copy is in {}",
            manifest.repo.display(),
            run_dir.join("objects.git").display()
        ));
    }
    let objects = run_dir.join("objects.git");
    if let Ok(fast_tip) = read_git(&objects, &["rev-parse", "--verify", "refs/swarm/fast-tip"]) {
        if fast_tip != *verified_tip && !on_a_ref(&fast_tip) {
            return Some(format!(
                "commits past the verified tip ({fast_tip}) exist only in {}",
                objects.display()
            ));
        }
    }
    None
}

/// Prune heavy workspace directories (`agent-*/tree`, `agent-*/tmp`,
/// `checkpoints`, `objects.git`, `integration`, `tournament`) from `run_dir`
/// while preserving logs, `results.tsv`, `summary.json`, `events.jsonl`, and
/// `blocks.html`.
///
/// Refuses, removing nothing, while [`prune_blocker`] reports that the run
/// still depends on those directories.
pub fn prune_workspaces(run_dir: &Path) -> io::Result<usize> {
    if let Some(reason) = prune_blocker(run_dir) {
        return Err(io::Error::other(format!(
            "kept the workspaces in {}: {reason}",
            run_dir.display()
        )));
    }
    let mut removed = 0usize;
    for top in ["checkpoints", "objects.git", "integration", "tournament"] {
        let p = run_dir.join(top);
        if p.exists() {
            let _ = fs::remove_dir_all(&p);
            removed += 1;
        }
    }
    if let Ok(entries) = fs::read_dir(run_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with("agent-") && entry.path().is_dir() {
                for sub in ["tree", "tmp"] {
                    let sp = entry.path().join(sub);
                    if sp.exists() {
                        let _ = fs::remove_dir_all(&sp);
                        removed += 1;
                    }
                }
            }
        }
    }
    Ok(removed)
}

/// Write a human-readable line to stderr safely.
pub fn note_stderr(msg: &str) {
    let _ = writeln!(io::stderr(), "{msg}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn autonomy_checks_reject_empty_and_masked_checks() {
        for command in [
            " # nothing\n  # else",
            "true ; # done",
            ": ignored",
            "/bin/true && /usr/bin/true",
            "exit\t 0; # success",
            "exit 0; verify",
            "verify||true # ignored",
            "verify || # fallback\n :",
            "verify || exit   0;",
            "verify; /usr/bin/true",
        ] {
            assert!(
                require_independent_check(Some(command), "gate").is_err(),
                "{command}"
            );
            assert!(
                check_distinct_acceptance(command, "task", "accept").is_err(),
                "{command}"
            );
        }
    }

    #[test]
    fn autonomy_checks_compare_both_sides_after_normalizing() {
        let original = "# setup\n true; cargo test  && verify 'a # b'; # done";
        for command in [
            "cargo\ttest&&verify 'a # b'  ",
            ": && true; cargo test &&\n verify 'a # b' # comment",
            "cargo test && verify 'a # b' && true;",
        ] {
            assert!(
                require_independent_check(Some(command), original).is_err(),
                "{command}"
            );
            let error = check_distinct_acceptance(command, "task", original).unwrap_err();
            assert!(error
                .to_string()
                .contains("repeats the acceptance check for task"));
        }
    }

    #[test]
    fn autonomy_checks_preserve_distinct_shell_arguments_and_commands() {
        for (command, original) in [
            ("grep 'a # b' file", "grep 'a # c' file"),
            ("grep \"a  b\" file", "grep \"a b\" file"),
            ("verify '|| true'", "verify"),
            ("verify \"; exit 0\"", "verify"),
            (r"verify \#one", r"verify \#two"),
            ("verify a#one", "verify a#two"),
            ("gate # first\nverify", "gate"),
            ("true && verify", "gate"),
            ("true || fallback; verify", "gate"),
            ("verify || exit 1", "verify"),
            ("gate && verify", "gate"),
        ] {
            assert_eq!(
                require_independent_check(Some(command), original).unwrap(),
                command
            );
            check_distinct_acceptance(command, "task", original).unwrap();
        }
    }

    fn temp_dir(tag: &str) -> PathBuf {
        // Concurrent acceptance fixtures can share a clock tick on macOS.
        let name =
            crate::util::unique_run_id(&format!("swarm-lifecycle-{tag}-"), crate::util::now_unix());
        let dir = std::env::temp_dir().join(name);
        fs::create_dir(&dir).unwrap();
        dir
    }

    #[test]
    fn p2_activity_manual_merge_guard_tracks_held_leases_after_summary() {
        let dir = temp_dir("leases");
        let manifest = RunManifest {
            repo: dir.clone(),
            branch: "integration/test".into(),
            base: "abc123".into(),
            test: "cargo test".into(),
            runner: vec!["sh".into()],
            tasks: vec!["task.md".into()],
        };
        save_run_manifest(&dir, &manifest).unwrap();
        fs::write(dir.join("summary.json"), "{}").unwrap();
        let refusal = || {
            manual_merge_run(&dir, &manifest.branch, &dir)
                .unwrap_err()
                .to_string()
        };
        for phase in ["queue", "final", "merge", "resume"] {
            let lease = activity::acquire(&dir, phase).unwrap();
            assert!(activity::acquire(&dir, phase).is_err());
            assert_eq!(activity::live(&dir, 0), phase != "resume");
            assert!(refusal().contains("the run is still active"));
            drop(lease);
            assert!(refusal().contains("no final publication"));
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn p2_activity_pilot_lease_only_covers_its_run() {
        let dir = temp_dir("pilot");
        let run = dir.join("run");
        let pilot = activity::acquire(&dir, "pilot").unwrap();
        assert!(activity::live(&run, 0));
        assert!(!activity::live(&dir.join("other"), 0));
        drop(pilot);
        assert!(!activity::live(&run, 0));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn p2_activity_final_refreshes_replay_before_lease_release() {
        let dir = temp_dir("replay");
        let lease = activity::acquire(&dir, "final").unwrap();
        crate::progress::start(&crate::events::EventLog::open(&dir), 1);
        let html = dir.join("blocks.html");
        fs::write(&html, "stale").unwrap();
        drop(crate::progress::Final::start(&dir, refresh_static_html).unwrap());
        let saved = fs::read_to_string(dir.join("progress.json")).unwrap();
        assert!(saved.contains(r#""live":false"#));
        assert!(fs::read_to_string(html)
            .unwrap()
            .contains(r#""running":false"#));
        drop(lease);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn manifest_roundtrip_and_resume_filter() {
        let dir = temp_dir("manifest");
        let m = RunManifest {
            repo: PathBuf::from("/tmp/repo"),
            branch: "integration/test".into(),
            base: "abc123".into(),
            test: "cargo test".into(),
            runner: vec!["sh".into(), "-c".into()],
            tasks: vec!["t1.md".into(), "t2.md".into(), "t3.md".into()],
        };
        save_run_manifest(&dir, &m).unwrap();
        assert_eq!(load_run_manifest(&dir).unwrap(), m);

        fs::write(
            dir.join("results.tsv"),
            "agent\toutcome\nagent-1\taccepted\nagent-2\ttests_failed\n\
             # spawned\tagent-4\tname=follow\tby=agent-1\tdepends_on=t1\n",
        )
        .unwrap();
        let pending = pending_tasks_for_resume(&dir, &m).unwrap();
        assert_eq!(
            pending,
            vec![
                "t2.md".to_owned(),
                "t3.md".to_owned(),
                dir.join("spawned/task-1.md").to_string_lossy().into_owned(),
            ]
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sanitized_030_manifests_remain_readable_and_resumable() {
        let dir = temp_dir("legacy-030");
        for (text, branch, base, resumed) in [
            (
                include_str!("../../../bench/results/2026-12-21/local-comparison/legacy-run.tsv"),
                "integration/docs",
                "4edb1b674ea8fcdfcfe6e7802fc6755eaf1a4010",
                false,
            ),
            (
                include_str!(
                    "../../../bench/results/2026-12-21/local-comparison/legacy-run-resume.tsv"
                ),
                "integration/docs-resume",
                "e3e14a4dfbb5c2cf53ea7bfe4c57ff31fe4daeb4",
                true,
            ),
        ] {
            fs::write(dir.join("run-manifest.tsv"), text).unwrap();
            let manifest = load_run_manifest(&dir).unwrap();
            assert_eq!(manifest.repo, PathBuf::from("$LAB/repo"));
            assert_eq!(manifest.branch, branch);
            assert_eq!(manifest.base, base);
            assert_eq!(manifest.test, "cargo check --locked --offline -q");
            assert_eq!(manifest.runner, ["sh", "$LAB/worker.sh"]);
            assert_eq!(
                manifest.tasks,
                ["$LAB/intro.md", "$LAB/guide.md", "$LAB/index.md"]
            );

            let flags = load_run_flags(&dir).unwrap();
            assert_eq!(flags.union_mode, "off");
            assert_eq!(flags.gate_lanes, 1);
            assert_eq!(flags.jobs, Some(2));
            assert_eq!(flags.port_stride, Some(100));
            assert_eq!(flags.protect_mode, "lines");
            assert_eq!(flags.sandbox_mode, "auto");
            assert_eq!(flags.preserve_tmpdir, Some(true));
            assert!(!flags.batch && !flags.hedge);
            assert_eq!(flags.hedge_stall_s, Some(30));
            assert_eq!(flags.shard_queue, "off");
            assert!(!flags.assist.unwrap().notes);
            check_resume_compatibility(&dir).unwrap();

            let tasks = load_resume_tasks(&dir, &manifest).unwrap();
            assert_eq!(tasks.paths, manifest.tasks);
            assert_eq!(tasks.snapshots.into_iter().collect::<Vec<_>>(), [0, 1, 2]);
            assert_eq!(tasks.dependencies, Some(vec![(2, 0), (2, 1)]));
            assert_eq!(tasks.completed, [resumed, false, false]);
            assert_eq!(
                load_manifest_extra(&dir, "resumed_from").as_deref(),
                resumed.then_some("$LAB/run")
            );
            assert_eq!(
                load_manifest_extra(&dir, "branch_final_check").as_deref(),
                resumed.then_some("passed")
            );
            assert_eq!(
                load_manifest_extra(&dir, "start_branch").as_deref(),
                Some("codex/simplify-local-work")
            );
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn p1_lifecycle_concurrent_extras_replace_only_incomplete_tail() {
        use std::io::Read;
        let dir = temp_dir("concurrent-extras");
        let path = dir.join("run-manifest.tsv");
        let complete = "extra\told\tone\nextra\told\ttwo\tfields\n";
        let original = format!("{complete}extra\told\tpartial");
        fs::write(&path, &original).unwrap();
        let mut reader = File::open(&path).unwrap();
        let barrier = std::sync::Barrier::new(8);
        std::thread::scope(|scope| {
            for index in 0..8 {
                let (dir, barrier) = (&dir, &barrier);
                scope.spawn(move || {
                    barrier.wait();
                    save_manifest_extra(dir, "writer", &index.to_string()).unwrap();
                });
            }
        });
        let mut before = String::new();
        reader.read_to_string(&mut before).unwrap();
        assert_eq!(before, original);
        let after = fs::read_to_string(path).unwrap();
        assert!(after.ends_with('\n'));
        let mut records: Vec<_> = after.strip_prefix(complete).unwrap().lines().collect();
        records.sort_unstable();
        assert_eq!(
            records,
            (0..8)
                .map(|i| format!("extra\twriter\t{i}"))
                .collect::<Vec<_>>()
        );
        fs::remove_dir_all(dir).unwrap();
    }

    fn acceptance_fixture() -> PathBuf {
        let dir = temp_dir("acceptance");
        fs::write(dir.join("run-manifest.tsv"),
            "repo\t/tmp/repo\nbranch\tintegration/test\ntest\ttrue\ntasks\t1\ntask\tfirst.md\nextra\ttask_snapshots\t0\n").unwrap();
        let snapshot = user_task_snapshot_path(&dir, 0, Path::new("first.md"));
        fs::create_dir_all(snapshot.parent().unwrap()).unwrap();
        fs::write(snapshot, "---\naccept: test -f first\n---\nAdd first\n").unwrap();
        dir
    }

    #[test]
    fn p1_lifecycle_rescue_winner_checked_once_unless_quarantined() {
        let dir = acceptance_fixture();
        let results = dir.join("results.tsv");
        let winner = "agent-1\thedged_out\nagent-1-rescue\taccepted\n";
        fs::write(&results, winner).unwrap();
        let (checks, count) = landed_acceptance(&dir).unwrap();
        assert_eq!((count, checks.len(), checks[0].number), (1, 1, 1));
        assert_eq!(checks[0].check, "test -f first");
        fs::write(
            &results,
            format!("{winner}# task_final\tagent-1\tverified\n"),
        )
        .unwrap();
        assert_eq!(landed_acceptance(&dir).unwrap().0.len(), 1);
        fs::write(
            results,
            format!("{winner}# quarantined\tagent-1\tref\tfailed\n"),
        )
        .unwrap();
        assert!(landed_acceptance(&dir).unwrap().0.is_empty());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn p1_lifecycle_spawn_triggers_trusted_recheck_even_after_resume() {
        let dir = acceptance_fixture();
        fs::create_dir(dir.join("spawned")).unwrap();
        fs::write(
            spawned_task_path(&dir, 0),
            "---\naccept: untrusted\n---\nFollow up\n",
        )
        .unwrap();
        let results = dir.join("results.tsv");
        fs::write(&results, "agent-1\taccepted\n# spawned\tagent-2\tname=follow\tby=agent-1\tdepends_on=first\nagent-2\taccepted\n").unwrap();
        assert!(acceptance_needs_recheck(&dir).unwrap());
        save_manifest_extra(&dir, "spawned_task", "1\tfollow\t0").unwrap();
        assert_eq!(landed_acceptance(&dir).unwrap().1, 2);
        fs::write(results, "").unwrap();
        save_manifest_extra(&dir, "completed_tasks", "agent-1,agent-2").unwrap();
        let (checks, count) = landed_acceptance(&dir).unwrap();
        assert_eq!((count, checks.len()), (2, 1));
        assert_eq!(checks[0].check, "test -f first");
        assert!(acceptance_needs_recheck(&dir).unwrap());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn p1_lifecycle_missing_landed_inputs_block_acceptance() {
        let dir = acceptance_fixture();
        let results = dir.join("results.tsv");
        fs::write(&results, "agent-1\taccepted\nagent-2\taccepted\n").unwrap();
        assert!(landed_acceptance(&dir).is_err());
        fs::write(results, "agent-1\thedged_out\nagent-1-rescue\taccepted\n").unwrap();
        let snapshot = user_task_snapshot_path(&dir, 0, Path::new("first.md"));
        fs::remove_file(&snapshot).unwrap();
        assert!(landed_acceptance(&dir).is_err());
        std::os::unix::fs::symlink(dir.join("results.tsv"), snapshot).unwrap();
        assert!(landed_acceptance(&dir).is_err());
        fs::remove_file(dir.join("run-manifest.tsv")).unwrap();
        assert!(landed_acceptance(&dir).is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn manifest_extra_roundtrip() {
        let dir = temp_dir("extra");
        let m = RunManifest {
            repo: PathBuf::from("/tmp/repo"),
            branch: "integration/test".into(),
            base: "abc123".into(),
            test: "cargo test".into(),
            runner: vec!["sh".into(), "-c".into()],
            tasks: vec!["t1.md".into()],
        };
        save_run_manifest(&dir, &m).unwrap();
        assert_eq!(load_manifest_extra(&dir, "profile"), None);

        save_manifest_extra(&dir, "profile", "fast").unwrap();
        save_manifest_extra(&dir, "note", "a\tb").unwrap();
        save_manifest_extra(&dir, "profile", "safe").unwrap();
        assert_eq!(
            load_manifest_extra(&dir, "profile").as_deref(),
            Some("safe")
        );
        assert_eq!(load_manifest_extra(&dir, "note").as_deref(), Some("a\tb"));
        assert_eq!(load_manifest_extra(&dir, "missing"), None);
        assert!(save_manifest_extra(&dir, "bad", "x\ntask\ty").is_err());
        assert!(save_manifest_extra(&dir, "bad\tkey", "x").is_err());
        assert_eq!(load_run_manifest(&dir).unwrap(), m);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn run_flags_roundtrip_all_fields() {
        let dir = temp_dir("flags");
        let m = RunManifest {
            repo: PathBuf::from("/tmp/repo"),
            branch: "integration/test".into(),
            base: "abc123".into(),
            test: "cargo test".into(),
            runner: vec!["sh".into()],
            tasks: vec!["t1.md".into()],
        };
        save_run_manifest(&dir, &m).unwrap();
        let flags = SavedRunFlags {
            profile: Some("fast".into()),
            union_mode: "append-only".into(),
            repair: true,
            land: true,
            batch: true,
            gate_lanes: 4,
            warm_workers: true,
            eager_workers: true,
            cold_gate: true,
            protect: Some(":(glob)tests/**/*.rs a=b".into()),
            protect_mode: "semantic".into(),
            hedge: true,
            hedge_stall_s: Some(90),
            rescue_runner: Some(vec![
                "claude".into(),
                "-p".into(),
                "fix it, please".into(),
                String::new(),
                "tab\there\nnewline \\t literal".into(),
            ]),
            max_cost_usd: Some(12.345),
            affected_tests: true,
            port_base: Some(20000),
            port_stride: Some(50),
            timeout_s: Some(600),
            test_timeout_s: Some(300),
            jobs: Some(8),
            gate_cache: true,
            reuse_landed_baseline: true,
            gate_cache_dir: Some("/tmp/gate cache".into()),
            sync_trunk: Some("origin/main".into()),
            fast_test: Some("./scripts/verify fast".into()),
            gate_wrapper: Some("sandbox-exec -f 'my profile.sb'".into()),
            publish_policy: Some("ff-clean".into()),
            exclusive_gate: true,
            max_builds: Some(2),
            max_train_size: Some(6),
            disk_floor_gb: Some(10.5),
            use_slots: true,
            use_broker: true,
            use_governor: true,
            train: true,
            preserve_tmpdir: Some(true),
            assist: Some(AssistSettings {
                collaboration: crate::assist::Collaboration::Messages,
                plan_reviewer: None,
                check_cmd: Some("test -d .swarm\ntrue".into()),
                flake_retries: 3,
                flake_rerun_cmd: Some("sh ./rerun".into()),
                notes: true,
                max_spawn: 4,
                memory_dir: Some("/tmp/memory path".into()),
                no_accept_preflight: true,
            }),
            ssi_mode: "strict".into(),
            mutation_mode: "enforce".into(),
            mutation_budget: Some(12),
            mutation_min_kill: Some(85),
            mutation_timeout_s: Some(180),
            interaction_guard: "enforce".into(),
            shard_queue: "module".into(),
            sandbox_mode: "auto".into(),
            sidecars: vec!["appdb:sqlite:seed.sqlite3".into()],
            restore_failed_edits: true,
        };
        save_run_flags(&dir, &flags).unwrap();
        assert_eq!(load_run_flags(&dir), Some(flags));
        assert_eq!(load_run_manifest(&dir).unwrap(), m);

        // Old manifests without v0.3 keys load cleanly with safe defaults.
        save_manifest_extra(&dir, RUN_FLAGS_KEY, "land=true\tunion_mode=append-only").unwrap();
        let legacy = load_run_flags(&dir).unwrap();
        assert!(legacy.land);
        assert_eq!(legacy.union_mode, "append-only");
        assert!(legacy.ssi_mode.is_empty());
        assert!(legacy.mutation_mode.is_empty());
        assert_eq!(legacy.mutation_budget, None);
        assert_eq!(legacy.mutation_min_kill, None);
        assert!(!legacy.restore_failed_edits);

        // A later save replaces everything, including options reset to `None`.
        let cleared = SavedRunFlags {
            union_mode: "off".into(),
            protect_mode: "lines".into(),
            ..SavedRunFlags::default()
        };
        save_run_flags(&dir, &cleared).unwrap();
        assert_eq!(load_run_flags(&dir), Some(cleared));

        let empty_runner = SavedRunFlags {
            rescue_runner: Some(Vec::new()),
            ..SavedRunFlags::default()
        };
        save_run_flags(&dir, &empty_runner).unwrap();
        assert_eq!(load_run_flags(&dir), Some(empty_runner));
        assert_eq!(load_run_manifest(&dir).unwrap(), m);

        let current = crate::RunOptions::default().saved_flags();
        save_run_flags(&dir, &current).unwrap();
        assert_eq!(load_run_flags(&dir), Some(current));
        let raw = load_manifest_extra(&dir, RUN_FLAGS_KEY).unwrap();
        for field in raw.split('\t') {
            let (key, _) = field.split_once('=').unwrap();
            assert!(
                !matches!(
                    key,
                    "batch"
                        | "hedge"
                        | "hedge_stall_s"
                        | "rescue_runner"
                        | "rescue_arg"
                        | "shard_queue"
                        | "assist_notes"
                ),
                "{key}"
            );
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn manifest_without_flags_loads_none() {
        let dir = temp_dir("noflags");
        assert_eq!(load_run_flags(&dir), None);
        fs::write(
            dir.join("run-manifest.tsv"),
            "repo\t/tmp/repo\nbranch\tb\ntest\ttrue\nextra\tprofile\tfast\n",
        )
        .unwrap();
        assert_eq!(load_run_flags(&dir), None);
        assert!(load_run_manifest(&dir).is_ok());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn removed_run_flags_names_each_removed_option_that_was_on() {
        let dir = temp_dir("removed-on");
        save_run_manifest(
            &dir,
            &RunManifest {
                repo: PathBuf::from("/tmp/repo"),
                branch: "integration/test".into(),
                base: "abc123".into(),
                test: "cargo test".into(),
                runner: vec!["sh".into()],
                tasks: vec!["t1.md".into()],
            },
        )
        .unwrap();
        let line = "land=true\tgate_lanes=2\ttournament=true\tbaton=false\t\
                    radar=true\tcommutativity_probe=true";
        save_manifest_extra(&dir, RUN_FLAGS_KEY, line).unwrap();
        assert_eq!(
            removed_run_flags(&dir),
            vec!["--tournament", "--radar", "--commutativity-probe"]
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn removed_run_flags_is_empty_for_flags_swarm_still_has() {
        let dir = temp_dir("removed-current");
        save_run_manifest(
            &dir,
            &RunManifest {
                repo: PathBuf::from("/tmp/repo"),
                branch: "integration/test".into(),
                base: "abc123".into(),
                test: "cargo test".into(),
                runner: vec!["sh".into()],
                tasks: vec!["t1.md".into()],
            },
        )
        .unwrap();
        save_run_flags(
            &dir,
            &SavedRunFlags {
                land: true,
                batch: true,
                ..SavedRunFlags::default()
            },
        )
        .unwrap();
        assert_eq!(removed_run_flags(&dir), Vec::<&str>::new());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn removed_run_flags_is_empty_without_saved_flags() {
        let dir = temp_dir("removed-none");
        save_run_manifest(
            &dir,
            &RunManifest {
                repo: PathBuf::from("/tmp/repo"),
                branch: "integration/test".into(),
                base: "abc123".into(),
                test: "cargo test".into(),
                runner: vec!["sh".into()],
                tasks: vec!["t1.md".into()],
            },
        )
        .unwrap();
        assert_eq!(removed_run_flags(&dir), Vec::<&str>::new());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn auto_merge_fast_forwards_saves_rollback_and_rolls_back() {
        let root = temp_dir("automerge");
        let repo = root.join("repo");
        let run_dir = root.join("run");
        fs::create_dir_all(&repo).unwrap();
        fs::create_dir_all(&run_dir).unwrap();

        let run_git = |args: &[&str]| {
            let out = git_command(&repo).args(args).output().unwrap();
            assert!(out.status.success(), "{args:?}: {:?}", out);
        };
        run_git(&["init", "--quiet", "-b", "main"]);
        run_git(&["config", "user.name", "Test"]);
        run_git(&["config", "user.email", "test@localhost"]);
        run_git(&["config", "commit.gpgsign", "false"]);
        fs::write(repo.join("a.txt"), "base\n").unwrap();
        run_git(&["add", "--all"]);
        run_git(&["commit", "--quiet", "-m", "base"]);
        let base = git(&repo, &["rev-parse", "HEAD"]).unwrap();

        run_git(&["checkout", "--quiet", "-b", "integration/demo"]);
        fs::write(repo.join("b.txt"), "feature\n").unwrap();
        run_git(&["add", "--all"]);
        run_git(&["commit", "--quiet", "-m", "feature"]);
        let feat = git(&repo, &["rev-parse", "HEAD"]).unwrap();
        run_git(&["checkout", "--quiet", "main"]);

        save_run_manifest(
            &run_dir,
            &RunManifest {
                repo: repo.clone(),
                branch: "integration/demo".into(),
                base: base.clone(),
                test: "test -f a.txt".into(),
                runner: vec!["sh".into()],
                tasks: vec!["feature.md".into()],
            },
        )
        .unwrap();
        let ctx = RunContext::isolated(true);
        for check in [None, Some("test -f a.txt")] {
            let err = auto_merge_branch(
                &repo,
                "integration/demo",
                &base,
                check,
                None,
                &run_dir,
                None,
                &ctx,
            )
            .unwrap_err();
            assert!(err.to_string().contains("--final-check"), "{err}");
            assert_eq!(git(&repo, &["rev-parse", "HEAD"]).unwrap(), base);
        }
        let merge = || {
            auto_merge_branch(
                &repo,
                "integration/demo",
                &base,
                Some("test -f b.txt"),
                Some("test -f b.txt"),
                &run_dir,
                Some(Duration::from_secs(10)),
                &ctx,
            )
        };
        let results = run_dir.join("results.tsv");
        for record in [
            String::new(),
            format!("# staged\trefs/swarm/staged/integration/demo\t{feat}"),
            format!("# published\trefs/heads/integration/demo\t{base}"),
        ] {
            fs::write(&results, record).unwrap();
            assert!(merge().is_err());
            assert_eq!(git(&repo, &["rev-parse", "HEAD"]).unwrap(), base);
            assert_eq!(
                git(&repo, &["rev-parse", "integration/demo"]).unwrap(),
                feat
            );
        }
        fs::write(
            &results,
            format!("# published\trefs/heads/integration/demo\t{feat}"),
        )
        .unwrap();
        let outcome = merge().unwrap();
        assert_eq!(outcome.target_branch, "main");
        assert_eq!(outcome.merged_tip, feat);
        assert!(outcome.fast_forwarded);
        assert!(repo.join("b.txt").exists());
        assert_eq!(
            load_manifest_extra(&run_dir, "rollback_ref").as_deref(),
            Some(outcome.rollback_ref.as_str())
        );

        let restored = rollback_merge(&repo, &outcome.rollback_ref).unwrap();
        assert_eq!(restored, base);
        assert!(!repo.join("b.txt").exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn rollback_ref_of_a_merge_already_undone_is_called_stale() {
        let root = temp_dir("stale-rollback");
        let repo = root.join("repo");
        fs::create_dir_all(&repo).unwrap();
        let run_git = |args: &[&str]| {
            let out = git_command(&repo).args(args).output().unwrap();
            assert!(out.status.success(), "{args:?}: {:?}", out);
        };
        run_git(&["init", "--quiet", "-b", "main"]);
        run_git(&["config", "user.name", "Test"]);
        run_git(&["config", "user.email", "test@localhost"]);
        run_git(&["config", "commit.gpgsign", "false"]);
        fs::write(repo.join("a.txt"), "base\n").unwrap();
        run_git(&["add", "--all"]);
        run_git(&["commit", "--quiet", "-m", "base"]);
        let base = git(&repo, &["rev-parse", "HEAD"]).unwrap();
        let ctx = RunContext::isolated(true);
        let merge = |branch: &str, file: &str| {
            run_git(&["checkout", "--quiet", "-b", branch]);
            fs::write(repo.join(file), "work\n").unwrap();
            run_git(&["add", "--all"]);
            run_git(&["commit", "--quiet", "-m", branch]);
            run_git(&["checkout", "--quiet", "main"]);
            let dir = root.join(file);
            fs::create_dir_all(&dir).unwrap();
            manual_merge_branch(&repo, branch, &base, None, None, &dir, None, &ctx).unwrap()
        };
        let first = merge("one", "one.txt");
        rollback_merge(&repo, &first.rollback_ref).unwrap();
        let second = merge("two", "two.txt");

        // The first merge is gone: its ref must not present the second
        // merge's commits as commits made after it.
        let error = rollback_merge_with(&repo, &first.rollback_ref, false)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("does not match what is on main now"),
            "{error}"
        );
        assert!(
            !error.contains("were made on main after the merge"),
            "{error}"
        );
        assert_eq!(
            git(&repo, &["rev-parse", "HEAD"]).unwrap(),
            second.merged_tip
        );
        // The ref of the merge that is there still works.
        let undone = rollback_merge_with(&repo, &second.rollback_ref, false).unwrap();
        assert_eq!(undone.restored_tip, base);
        assert!(undone.discarded.is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_missing_manifest_says_what_the_directory_is() {
        let root = temp_dir("no-manifest");
        let message = |dir: &Path| load_run_manifest(dir).unwrap_err().to_string();
        let absent = root.join("absent");
        assert_eq!(
            message(&absent),
            format!("run directory {} does not exist", absent.display())
        );
        assert!(message(&root).contains("is not a run directory: it has no run-manifest.tsv"));
        fs::write(root.join("base.log"), "").unwrap();
        let stopped = message(&root);
        assert!(
            stopped.contains("stopped before any task started"),
            "{stopped}"
        );
        assert!(
            stopped.contains(&root.join("run-manifest.tsv").display().to_string()),
            "{stopped}"
        );
        assert_eq!(
            load_run_manifest(&root).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        let _ = fs::remove_dir_all(&root);
    }

    /// A repository on `main` with one base commit, plus `integration/demo`
    /// one commit ahead of it.
    fn merge_fixture(tag: &str) -> (PathBuf, PathBuf, PathBuf, String, String) {
        let root = temp_dir(tag);
        let repo = root.join("repo");
        let run_dir = root.join("run");
        fs::create_dir_all(&repo).unwrap();
        fs::create_dir_all(&run_dir).unwrap();
        for args in [
            &["init", "--quiet", "-b", "main"][..],
            &["config", "user.name", "Test"],
            &["config", "user.email", "test@localhost"],
            &["config", "commit.gpgsign", "false"],
        ] {
            git(&repo, args).unwrap();
        }
        fs::write(repo.join(".gitignore"), "local.cfg\n").unwrap();
        fs::write(repo.join("a.txt"), "base\n").unwrap();
        git(&repo, &["add", "--all"]).unwrap();
        git(&repo, &["commit", "--quiet", "-m", "base"]).unwrap();
        let base = git(&repo, &["rev-parse", "HEAD"]).unwrap();
        git(&repo, &["checkout", "--quiet", "-b", "integration/demo"]).unwrap();
        fs::write(repo.join("b.txt"), "feature\n").unwrap();
        git(&repo, &["add", "--all"]).unwrap();
        git(&repo, &["commit", "--quiet", "-m", "feature"]).unwrap();
        let feat = git(&repo, &["rev-parse", "HEAD"]).unwrap();
        git(&repo, &["checkout", "--quiet", "main"]).unwrap();
        (root, repo, run_dir, base, feat)
    }

    fn merge_demo(repo: &Path, run_dir: &Path, base: &str) -> io::Result<AutoMergeOutcome> {
        manual_merge_branch(
            repo,
            "integration/demo",
            base,
            None,
            None,
            run_dir,
            Some(Duration::from_secs(10)),
            &RunContext::isolated(true),
        )
    }

    /// A merge killed during its final check leaves the verification
    /// checkout behind. The next merge used to fail with a bare
    /// `File exists (os error 17)`.
    #[test]
    fn merge_replaces_a_verification_checkout_left_by_a_killed_merge() {
        let (root, repo, run_dir, base, feat) = merge_fixture("stale-verify");
        fs::write(
            run_dir.join("results.tsv"),
            format!("# published\trefs/heads/integration/demo\t{feat}"),
        )
        .unwrap();
        let stale = run_dir.canonicalize().unwrap().join("final-check-worktree");
        fs::create_dir(&stale).unwrap();
        crate::worker_git::create_detached_checkout(&repo, &stale, &base).unwrap();
        fs::write(stale.join("half-done.txt"), "left by a killed merge\n").unwrap();

        let outcome = auto_merge_branch(
            &repo,
            "integration/demo",
            &base,
            Some("test -f b.txt && test ! -e half-done.txt"),
            None,
            &run_dir,
            Some(Duration::from_secs(10)),
            &RunContext::isolated(true),
        )
        .unwrap();
        assert_eq!(outcome.merged_tip, feat);
        assert!(!stale.exists());
        let _ = fs::remove_dir_all(&root);
    }

    /// `swarm calibrate --local` writes `.swarm/local.toml`, which is meant to
    /// stay uncommitted. It used to make every auto-merge refuse the checkout.
    #[test]
    fn clean_worktree_check_ignores_only_the_local_config_file() {
        let (root, repo, _run_dir, base, _feat) = merge_fixture("local-config");
        fs::create_dir_all(repo.join(".swarm")).unwrap();
        fs::write(repo.join(".swarm/local.toml"), "[profile]\n").unwrap();
        assert_eq!(check_clean_worktree(&repo).unwrap(), base);

        // Any other untracked file, also under `.swarm/`, still counts.
        fs::write(repo.join(".swarm/notes.txt"), "mine\n").unwrap();
        let error = check_clean_worktree(&repo).unwrap_err().to_string();
        assert!(error.contains(".swarm/"), "{error}");
        fs::remove_file(repo.join(".swarm/notes.txt")).unwrap();
        fs::write(repo.join("stray.txt"), "mine\n").unwrap();
        let error = check_clean_worktree(&repo).unwrap_err().to_string();
        assert!(
            error.contains("stray.txt") && !error.contains(".swarm"),
            "{error}"
        );
        let _ = fs::remove_dir_all(&root);
    }

    /// A rollback ref saved before merges were recorded says nothing about
    /// what the merge produced, so later commits cannot be told apart from
    /// it. The rollback used to assume there were none and dropped them.
    #[test]
    fn rollback_of_a_ref_without_a_merge_record_never_drops_commits_silently() {
        let (root, repo, _run_dir, base, feat) = merge_fixture("legacy-rollback");
        // What an older version left behind: the merge, the ref, no record.
        git(
            &repo,
            &["merge", "--quiet", "--ff-only", "integration/demo"],
        )
        .unwrap();
        let legacy = "refs/swarm/pre-merge/integration-demo";
        git(&repo, &["update-ref", legacy, &base]).unwrap();
        fs::write(repo.join("later.txt"), "later\n").unwrap();
        git(&repo, &["add", "--all"]).unwrap();
        git(&repo, &["commit", "--quiet", "-m", "work after the merge"]).unwrap();
        let later = git(&repo, &["rev-parse", "HEAD"]).unwrap();
        assert!(load_rollback_record(&repo, legacy).is_none());

        let error = rollback_merge(&repo, legacy).unwrap_err().to_string();
        assert!(error.contains("predates merge records"), "{error}");
        assert!(error.contains("work after the merge"), "{error}");
        assert!(error.contains("--discard-later-commits"), "{error}");
        assert_eq!(git(&repo, &["rev-parse", "HEAD"]).unwrap(), later);
        assert!(repo.join("later.txt").exists());

        // Asked explicitly it proceeds, and the tip it left stays findable.
        let done = rollback_merge_with(&repo, legacy, true).unwrap();
        assert_eq!(done.restored_tip, base);
        assert_eq!(git(&repo, &["rev-parse", "HEAD"]).unwrap(), base);
        assert_eq!(git(&repo, &["rev-parse", &done.saved_ref]).unwrap(), later);
        // Nothing to undo is still not an error for such a ref.
        assert_eq!(rollback_merge(&repo, legacy).unwrap(), base);
        let _ = feat;
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn rollback_only_undoes_the_recorded_merge_and_keeps_later_work() {
        let (root, repo, run_dir, base, feat) = merge_fixture("rollback-guard");
        let outcome = merge_demo(&repo, &run_dir, &base).unwrap();
        let rollback_ref = outcome.rollback_ref.clone();
        assert_eq!(rollback_ref, "refs/swarm/pre-merge/integration-demo");
        let head = || git(&repo, &["rev-parse", "HEAD"]).unwrap();
        let refused = |reference: &str| {
            let error = rollback_merge(&repo, reference).unwrap_err().to_string();
            assert_eq!(head(), feat, "{reference} must not move the branch");
            error
        };

        // Only an existing rollback ref is accepted, never an expression.
        git(&repo, &["branch", "other", &base]).unwrap();
        for reference in [
            "refs/heads/other",
            "refs/swarm/pre-merge/integration-demo~1",
            "refs/swarm/pre-merge/integration-demo^",
            "refs/swarm/pre-merge/integration-demo@{0}",
            "refs/swarm/pre-merge/../../heads/other",
            "refs/swarm/pre-merge/",
            "HEAD~1",
            "-x",
        ] {
            let error = refused(reference);
            assert!(
                error.contains("is not a rollback ref"),
                "{reference}: {error}"
            );
        }
        assert!(refused("refs/swarm/pre-merge/missing").contains("not found"));

        // The merge went into main; another checked-out branch is left alone.
        git(&repo, &["checkout", "--quiet", "-b", "scratch"]).unwrap();
        let error = rollback_merge(&repo, &rollback_ref)
            .unwrap_err()
            .to_string();
        assert!(error.contains("was saved for branch main"), "{error}");
        assert_eq!(git(&repo, &["rev-parse", "scratch"]).unwrap(), feat);
        git(&repo, &["checkout", "--quiet", "main"]).unwrap();

        // A commit made after the merge blocks the rollback and is named.
        fs::write(repo.join("later.txt"), "later\n").unwrap();
        git(&repo, &["add", "--all"]).unwrap();
        git(&repo, &["commit", "--quiet", "-m", "work after the merge"]).unwrap();
        let later = head();
        let error = rollback_merge(&repo, &rollback_ref)
            .unwrap_err()
            .to_string();
        assert!(error.contains("work after the merge"), "{error}");
        assert!(error.contains("--discard-later-commits"), "{error}");
        assert_eq!(head(), later);
        assert!(repo.join("later.txt").exists());

        // Asked explicitly, the rollback proceeds and the old tip stays findable.
        let done = rollback_merge_with(&repo, &rollback_ref, true).unwrap();
        assert_eq!(done.restored_tip, base);
        assert_eq!(done.previous_tip, later);
        assert_eq!(done.branch, "main");
        assert_eq!(done.saved_ref, "refs/swarm/pre-rollback/integration-demo");
        assert_eq!(done.discarded.len(), 1);
        assert_eq!(head(), base);
        assert_eq!(git(&repo, &["rev-parse", &done.saved_ref]).unwrap(), later);

        // A rollback point that is not behind the branch is refused.
        git(&repo, &["update-ref", &rollback_ref, &feat]).unwrap();
        let error = rollback_merge(&repo, &rollback_ref)
            .unwrap_err()
            .to_string();
        assert!(error.contains("is not an ancestor of main"), "{error}");
        assert_eq!(head(), base);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn auto_merge_refuses_to_overwrite_an_ignored_local_file() {
        let (root, repo, run_dir, base, _) = merge_fixture("ignored");
        // The integration branch starts tracking a path the user keeps ignored.
        git(&repo, &["checkout", "--quiet", "integration/demo"]).unwrap();
        fs::write(repo.join("local.cfg"), "from the run\n").unwrap();
        git(&repo, &["add", "--force", "local.cfg"]).unwrap();
        git(&repo, &["commit", "--quiet", "-m", "track local.cfg"]).unwrap();
        let feat = git(&repo, &["rev-parse", "HEAD"]).unwrap();
        git(&repo, &["checkout", "--quiet", "main"]).unwrap();
        fs::write(repo.join("local.cfg"), "my secret settings\n").unwrap();
        // Invisible to the clean-tree check, which is why the merge must look.
        assert_eq!(git(&repo, &["status", "--porcelain"]).unwrap(), "");

        let error = merge_demo(&repo, &run_dir, &base).unwrap_err().to_string();
        assert!(error.contains("local.cfg"), "{error}");
        assert!(error.contains("integration/demo is kept"), "{error}");
        assert_eq!(
            fs::read_to_string(repo.join("local.cfg")).unwrap(),
            "my secret settings\n"
        );
        assert_eq!(git(&repo, &["rev-parse", "HEAD"]).unwrap(), base);
        assert_eq!(
            git(&repo, &["rev-parse", "integration/demo"]).unwrap(),
            feat
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_truncated_manifest_is_an_error_not_a_finished_run() {
        let dir = temp_dir("truncated");
        let m = RunManifest {
            repo: PathBuf::from("/tmp/repo"),
            branch: "integration/test".into(),
            base: "abc123".into(),
            test: "cargo test".into(),
            runner: vec!["sh".into()],
            tasks: vec!["t1.md".into(), "t2.md".into()],
        };
        let path = dir.join("run-manifest.tsv");
        save_run_manifest(&dir, &m).unwrap();
        let whole = fs::read_to_string(&path).unwrap();
        // The replacement is a rename: no partial or temporary file is left.
        save_run_manifest(&dir, &m).unwrap();
        let names: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(names, ["run-manifest.tsv"]);

        // Cut before, inside and between the task lines.
        let before_tasks = whole.find("task\t").unwrap();
        for cut in [
            before_tasks,
            before_tasks + 3,
            whole.len() - "task\tt2.md\n".len(),
        ] {
            fs::write(&path, &whole[..cut]).unwrap();
            let error = load_run_manifest(&dir).unwrap_err().to_string();
            assert!(error.contains("is truncated"), "cut at {cut}: {error}");
        }

        // An unfinished append is neither a manifest nor a saved value.
        fs::write(&path, format!("{whole}extra\tprofile\tsa")).unwrap();
        assert!(load_run_manifest(&dir).is_err());
        assert_eq!(load_manifest_extra(&dir, "profile"), None);

        // A manifest from before the task count was recorded, cut off before
        // its task lines, still parses; resume must not call it finished.
        fs::write(
            &path,
            "repo\t/tmp/repo\nbranch\tb\nbase\tabc\ntest\ttrue\nrunner\tsh\n",
        )
        .unwrap();
        let legacy = load_run_manifest(&dir).unwrap();
        assert!(load_resume_tasks(&dir, &legacy).unwrap().is_empty());
        let error = pending_tasks_for_resume(&dir, &legacy)
            .unwrap_err()
            .to_string();
        assert!(error.contains("lists no tasks"), "{error}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn prune_workspaces_removes_heavy_dirs_keeps_logs() {
        let dir = temp_dir("prune");
        fs::create_dir_all(dir.join("agent-1/tree")).unwrap();
        fs::create_dir_all(dir.join("objects.git")).unwrap();
        fs::write(dir.join("agent-1/agent.log"), "ok").unwrap();
        fs::write(dir.join("summary.json"), "{}").unwrap();
        let removed = prune_workspaces(&dir).unwrap();
        assert!(removed >= 2);
        assert!(!dir.join("agent-1/tree").exists());
        assert!(!dir.join("objects.git").exists());
        assert!(dir.join("agent-1/agent.log").exists());
        assert!(dir.join("summary.json").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_damaged_final_acceptance_record_is_not_read() {
        let dir = std::env::temp_dir().join(format!(
            "swarm-final-acceptance-record-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir(&dir).unwrap();
        let commit = "a".repeat(40);
        let write = |text: String| fs::write(dir.join(FINAL_ACCEPTANCE), text).unwrap();

        write(format!(
            "commit\t{commit}\nagent-1\tpassed\tmerge-accept-1.log\nagent-3\tfailed\tmerge-accept-3.log\n"
        ));
        let record = load_final_acceptance(&dir).unwrap();
        assert_eq!(record.commit, commit);
        assert_eq!(record.results[&1].result, "passed");
        assert_eq!(record.results[&3].log, "merge-accept-3.log");

        for damaged in [
            // Cut off before the final newline.
            format!("commit\t{commit}\nagent-1\tpassed\tmerge-accept-1.log"),
            // Not a commit id.
            "commit\tmain\nagent-1\tpassed\tmerge-accept-1.log\n".to_owned(),
            // An unknown result, and a log outside the run directory.
            format!("commit\t{commit}\nagent-1\tfine\tmerge-accept-1.log\n"),
            format!("commit\t{commit}\nagent-1\tpassed\t../x.log\n"),
        ] {
            write(damaged.clone());
            assert_eq!(load_final_acceptance(&dir), None, "{damaged:?}");
        }
        fs::remove_dir_all(&dir).unwrap();
    }
}
