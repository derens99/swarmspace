//! Automated PR & review packager: turns a finished run directory into a
//! GitHub-Flavored Markdown report and, optionally, a pull request via `gh`.

use crate::cost::{display_cost, RunCosts};
use std::collections::HashMap;
use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub(crate) use crate::inspection::verdict::verdict_for;
pub use crate::inspection::verdict::{goal_verdict, Evidence};
use crate::inspection::verdict::{
    inline, outcome_check_sentences, read_events, read_summary, shell_quote, verification, Events,
};
use crate::json::{field, parse_json, JsonVal};
use crate::process::{checked, command, git, git_command};
use crate::run_record::{
    load_manifest_extra, load_run_disposition, load_run_manifest, RunPublication,
};

/// How to title and publish the pull request.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PrOptions {
    pub title: Option<String>,
    pub base_branch: Option<String>,
    pub draft: bool,
    pub push: bool,
}

/// One submission of the run, landed or not.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BlockReport {
    pub agent: String,
    pub outcome: String,
    pub commit: String,
    pub subject: String,
    pub intent: String,
    pub changes: String,
    pub resolution: String,
    pub detail: String,
    pub files: Vec<String>,
    pub agent_s: f64,
    pub test_s: f64,
    pub repair_s: f64,
    pub cost_usd: Option<f64>,
}

/// Everything needed to open a pull request for a run.
#[derive(Clone, Debug, PartialEq)]
pub struct PrReport {
    pub title: String,
    pub body: String,
    pub repo: PathBuf,
    pub branch: String,
    /// The commit the run started from.
    pub base: String,
    pub publication: Option<RunPublication>,
    pub verified_tip: String,
    pub goal_verdict: &'static str,
    /// Shared inspect status, when the recorded checkout can be inspected.
    pub status: Option<JsonVal>,
    /// Outcome checks behind a `verified` verdict. Zero otherwise.
    pub outcome_checks_passed: usize,
    pub rollback_ref: Option<String>,
    pub landed: usize,
    pub submitted: usize,
    pub total_cost_usd: Option<f64>,
    pub destination: String,
    /// The destination's state, as `swarm inspect --json` names it.
    pub destination_state: &'static str,
    /// Where `swarm rollback` saved this run's work, once it was rolled back.
    pub pre_rollback_ref: Option<String>,
    pub blocks: Vec<BlockReport>,
    /// Each claim about the final commit and the record that backs it.
    pub evidence: Vec<Evidence>,
    /// What stands between this run and "ready for review". Empty when every
    /// claim in `evidence` is backed for the final commit.
    pub unresolved: Vec<String>,
    /// Optional diff-targeted mutation proof certificate from `mutation-proof.json`.
    pub mutation_proof: Option<crate::mutation::MutationReport>,
    /// v0.3 semantic concurrency and mutation counters from `summary.json`.
    pub semantic_metrics: crate::inspection::SemanticMetrics,
}

/// Files listed per block before the list is cut short, to keep the body well
/// under GitHub's size limit.
const MAX_FILES_PER_BLOCK: usize = 25;

fn number_field(value: &JsonVal, key: &str) -> Option<f64> {
    match value.get(key) {
        Some(JsonVal::Num(n)) if n.is_finite() && *n >= 0.0 => Some(*n),
        _ => None,
    }
}

#[derive(Default)]
struct CommitInfo {
    subject: String,
    task: String,
    intent: String,
    changes: String,
    files: Vec<String>,
}

const LOG_FORMAT: &str = "--format=%x01%H%x00%s%x00%B%x00";

fn parse_git_log(raw: &str) -> HashMap<String, CommitInfo> {
    let mut commits = HashMap::new();
    for record in raw.split('\u{1}') {
        let mut parts = record.splitn(4, '\0');
        let (Some(sha), Some(subject), Some(message), Some(files)) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let trailer = |key: &str| {
            message
                .lines()
                .rev()
                .find_map(|line| line.strip_prefix(key)?.strip_prefix(':'))
                .map(|value| value.trim().to_owned())
                .unwrap_or_default()
        };
        commits.insert(
            sha.to_owned(),
            CommitInfo {
                subject: subject.to_owned(),
                task: trailer("Swarm-Task"),
                intent: trailer("Swarm-Intent"),
                changes: trailer("Swarm-Changes"),
                files: files
                    .lines()
                    .filter(|f| !f.is_empty())
                    .map(str::to_owned)
                    .collect(),
            },
        );
    }
    commits
}

fn git_log(repo: &Path, selector: &[&str]) -> HashMap<String, CommitInfo> {
    let mut args = vec![
        "-c",
        "core.quotePath=false",
        "log",
        LOG_FORMAT,
        "--name-only",
        "--no-renames",
    ];
    args.extend_from_slice(selector);
    args.push("--");
    git(repo, &args)
        .map(|raw| parse_git_log(&raw))
        .unwrap_or_default()
}

fn is_landed(block: &BlockReport) -> bool {
    block.outcome == "accepted"
}

fn is_failed(block: &BlockReport) -> bool {
    !matches!(
        block.outcome.as_str(),
        "accepted" | "already_applied" | "no_changes" | "carried"
    )
}

/// The most a failure reason read from a worker's directory may add to a
/// report line.
const MAX_FAILURE_REASON_BYTES: u64 = 64 * 1024;

/// Why a task's worker failed, from `<run-dir>/<agent>/worker-error.log`.
/// The coordinator writes that file, but in a directory the worker can also
/// write to: only a regular file reached without following a link is read,
/// only its first line is used, and that line is cut to a bounded length.
fn worker_failure_reason(run_dir: &Path, agent: &str) -> Option<String> {
    if agent.is_empty()
        || !agent
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return None;
    }
    let directory = run_dir.join(agent);
    if !swarm_workspace::nofollow::real_dir(&directory) {
        return None;
    }
    let raw = crate::worker_git::read_no_follow(
        &directory.join("worker-error.log"),
        MAX_FAILURE_REASON_BYTES,
    )
    .ok()?;
    let text = String::from_utf8_lossy(&raw);
    let line: String = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())?
        .chars()
        .filter(|c| !c.is_control())
        .take(300)
        .collect();
    (!line.is_empty()).then_some(line)
}

/// Read a run directory and its repository into a pull request report.
pub fn build_pr_report(run_dir: &Path, opts: &PrOptions) -> io::Result<PrReport> {
    let manifest = load_run_manifest(run_dir)?;
    let status = crate::inspection::public_run_status(&manifest.repo, run_dir);
    fs::metadata(run_dir.join("results.tsv"))?;
    let results = load_run_disposition(run_dir)?;
    // Absent or unreadable while a run is unfinished; the rows stand in.
    let summary = read_summary(run_dir);
    let events = read_events(run_dir);

    let found = crate::inspection::destination(run_dir, &manifest, &results);
    let undo_ref = if found.state == "branch_only" {
        found.pre_publish_ref.clone()
    } else {
        found.undo_ref().map(str::to_owned)
    };
    let (destination_state, pre_rollback_ref) = (found.state, found.pre_rollback_ref);
    let destination = found.description;
    let costs = RunCosts::read(run_dir, &results)?;
    let repo = manifest.repo;
    let branch = manifest
        .branch
        .strip_prefix("refs/heads/")
        .unwrap_or(&manifest.branch)
        .to_owned();
    let base = if manifest.base.is_empty() {
        results.base.clone()
    } else {
        manifest.base
    };
    let tip = results.publication.as_ref().map_or_else(
        || {
            let tip = field(&summary, "tip").to_owned();
            if tip.is_empty() {
                let branch_ref = format!("refs/heads/{branch}");
                git(&repo, &["rev-parse", "--verify", &branch_ref]).unwrap_or_default()
            } else {
                tip
            }
        },
        |publication| publication.tip.clone(),
    );

    let range = format!("{base}..{tip}");
    let mut commits = if base.is_empty() || tip.is_empty() {
        HashMap::new()
    } else {
        git_log(&repo, &[&range])
    };

    let mut blocks: Vec<BlockReport> = results
        .row_order
        .iter()
        .map(|agent| {
            let row = &results.rows[agent];
            BlockReport {
                agent: agent.clone(),
                outcome: row.outcome.clone(),
                commit: if row.commit == "-" {
                    String::new()
                } else {
                    row.commit.clone()
                },
                agent_s: row.agent_s,
                test_s: row.test_s,
                resolution: row.resolution.clone(),
                repair_s: row.repair_s,
                detail: row.detail.clone(),
                ..BlockReport::default()
            }
        })
        .collect();
    for block in &mut blocks {
        block.cost_usd = costs.agent(&block.agent);
        let sha = block.commit.clone();
        // The branch may have been merged and deleted, so ask for the commit.
        if !sha.is_empty() && !commits.contains_key(&sha) {
            commits.extend(git_log(&repo, &["-1", &sha]));
        }
        if let Some(info) = commits.get(&sha) {
            block.subject = info.subject.clone();
            block.intent = [&info.intent, &info.task]
                .into_iter()
                .find(|s| !s.is_empty())
                .cloned()
                .unwrap_or_default();
            block.changes = info.changes.clone();
            block.files = info.files.clone();
        }
        let task_summary = events.summaries.get(&block.agent);
        if block.intent.is_empty() {
            block.intent = task_summary.cloned().unwrap_or_default();
        }
        if block.subject.is_empty() {
            block.subject = task_summary.cloned().unwrap_or_default();
        }
        if block.files.is_empty() {
            if let Some(files) = events.landed_files.get(&block.agent) {
                block.files = files.clone();
            }
        }
        // A failed row often has no detail of its own: the coordinator's
        // rejection event or the worker's error log says why.
        if is_failed(block) && matches!(block.detail.trim(), "" | "-") {
            block.detail = events
                .rejections
                .get(&block.agent)
                .filter(|detail| !detail.trim().is_empty())
                .cloned()
                .or_else(|| worker_failure_reason(run_dir, &block.agent))
                .unwrap_or_default();
        }
    }

    let count = |key: &str| number_field(&summary, key).map(|n| n as usize);
    let landed = blocks.iter().filter(|b| is_landed(b)).count();
    let carried = blocks.iter().filter(|b| b.outcome == "carried").count();
    let submitted = count("submitted").unwrap_or(blocks.len() - carried);

    let rollback_ref = load_manifest_extra(run_dir, "rollback_ref")
        .or_else(|| {
            let raw = fs::read_to_string(run_dir.join("auto-merge.json")).ok()?;
            Some(field(&parse_json(&raw).ok()?, "rollback_ref").to_owned())
        })
        .filter(|r| !r.is_empty())
        // A run published straight to its target saved the old tip instead.
        .or(undo_ref)
        .filter(|_| pre_rollback_ref.is_none());

    let placed = if results
        .publication
        .as_ref()
        .is_some_and(|p| p.status == "staged")
    {
        "staged"
    } else {
        "landed"
    };
    let title = opts.title.clone().unwrap_or_else(|| {
        let task_count = manifest.tasks.len();
        let extra_slots = results.row_order.iter().filter_map(|agent| {
            agent
                .strip_prefix("agent-")?
                .parse::<usize>()
                .ok()
                .filter(|index| *index > task_count)
        });
        let planned = task_count + extra_slots.clone().count();
        let total = if planned == 0 { submitted } else { planned };
        if carried > 0 {
            // A rescue belongs to its original task slot.
            let completed = (1..=task_count)
                .chain(extra_slots)
                .filter(|index| results.task_completed(&format!("agent-{index}")))
                .count();
            format!("Swarm: {branch} ({completed}/{total} tasks complete, {carried} carried)")
        } else {
            format!("Swarm: {branch} ({landed}/{total} tasks {placed})")
        }
    });

    let verification = verification(run_dir, &results, &summary, &events);
    let mutation_proof = crate::mutation::load_proof_certificate(run_dir);
    let semantic_metrics =
        crate::inspection::semantic_metrics_from_summary(&summary, mutation_proof.as_ref());
    let mut evidence = verification.evidence;
    let mut unresolved = verification.unresolved;
    if let Some(ref proof) = mutation_proof {
        let result = if proof.timed_out > 0 {
            format!(
                "{}% ({} killed, {} survived, {} uncompiled, {} timed out)",
                proof.kill_rate_pct,
                proof.killed,
                proof.survived,
                proof.uncompiled,
                proof.timed_out
            )
        } else {
            format!(
                "{}% ({} killed, {} survived, {} uncompiled)",
                proof.kill_rate_pct, proof.killed, proof.survived, proof.uncompiled
            )
        };
        evidence.push(Evidence {
            claim: "Mutation proof".to_owned(),
            result,
            source: crate::mutation::PROOF_CERTIFICATE_FILE.to_owned(),
        });
        if proof.survived > 0 {
            let surviving = proof.surviving();
            if surviving.is_empty() {
                unresolved.push(format!(
                    "Mutation proof: {} mutant(s) survived ({}% kill rate)",
                    proof.survived, proof.kill_rate_pct
                ));
            } else {
                for outcome in surviving {
                    let s = &outcome.spec;
                    unresolved.push(format!(
                        "Surviving mutant at {}:{} [{}]: {} -> {}",
                        s.file,
                        s.line,
                        s.kind.as_str(),
                        s.before,
                        s.after
                    ));
                }
            }
        }
    }
    let mut report = PrReport {
        title,
        body: String::new(),
        repo,
        branch,
        base,
        publication: results.publication,
        verified_tip: results.verified_tip,
        goal_verdict: match status
            .as_ref()
            .and_then(|s| s.get("goal_verdict"))
            .and_then(JsonVal::as_str)
        {
            Some("verified") => "verified",
            Some("failed") => "failed",
            Some("unverified") => "unverified",
            _ => verification.verdict,
        },
        outcome_checks_passed: status
            .as_ref()
            .and_then(|s| s.get("outcome_checks_passed"))
            .and_then(JsonVal::as_u64)
            .map_or(verification.outcome_checks, |n| n as usize),
        status,
        rollback_ref,
        landed,
        submitted,
        total_cost_usd: costs.total,
        destination,
        destination_state,
        pre_rollback_ref,
        blocks,
        evidence,
        unresolved,
        mutation_proof,
        semantic_metrics,
    };
    report.body = render_body(&report, &summary, &events, &tip, &verification.candidate);
    Ok(report)
}

fn code(text: &str) -> String {
    format!("`{}`", text.replace('`', "'").replace(['\n', '\r'], " "))
}

fn short_sha(sha: &str) -> String {
    sha.chars().take(8).collect()
}

fn or_dash(text: String) -> String {
    if text.is_empty() {
        "-".to_owned()
    } else {
        text
    }
}

fn render_body(
    report: &PrReport,
    summary: &JsonVal,
    events: &Events,
    tip: &str,
    candidate: &str,
) -> String {
    let landed: Vec<&BlockReport> = report.blocks.iter().filter(|b| is_landed(b)).collect();
    let failed: Vec<&BlockReport> = report.blocks.iter().filter(|b| is_failed(b)).collect();
    let metric = |key: &str| number_field(summary, key);

    let wall = metric("wall_s").map_or_else(|| "-".to_owned(), |s| format!("{s:.1}s"));
    let gates = metric("gates").map_or_else(|| "-".to_owned(), |n| format!("{n:.0}"));
    let repairs = metric("repaired").unwrap_or_else(|| {
        let repaired = landed.iter().filter(|b| b.resolution.ends_with("repair"));
        repaired.count() as f64
    });
    let salvaged = landed.iter().filter(|b| b.resolution == "salvaged").count();
    let staged = report
        .publication
        .as_ref()
        .is_some_and(|p| p.status == "staged");
    let placed = if staged { "Staged" } else { "Landed" };

    let mut body = String::new();
    // Writing to a `String` cannot fail.
    macro_rules! line {
        ($($arg:tt)*) => {{
            let _ = writeln!(body, $($arg)*);
        }};
    }

    line!("## Summary\n");
    line!("**{}**\n", inline(&report.destination));
    line!("| Metric | Value |");
    line!("| --- | --- |");
    line!(
        "| {placed} / Submitted | {} / {} |",
        report.landed,
        report.submitted
    );
    line!("| Wall Time | {wall} |");
    line!("| Gate Runs | {gates} |");
    line!("| Repairs | {repairs:.0} |");
    if salvaged > 0 {
        line!("| Salvaged | {salvaged} |");
    }
    line!(
        "| Total Cost (USD) | {} |",
        display_cost(report.total_cost_usd)
    );
    line!("| Branch | {} |", code(&report.branch));
    if let Some(publication) = &report.publication {
        line!(
            "| Publication | {} {} |",
            inline(&publication.status),
            code(&publication.ref_name)
        );
        if !publication.reason.is_empty() {
            line!("| Publication details | {} |", inline(&publication.reason));
        }
    }

    line!("\n## Verification\n");
    line!("**Goal verdict** · {}\n", report.goal_verdict);
    // Local next steps can include absolute paths. Only publish the verdict
    // and the portable evidence below, never the local status object.
    for sentence in outcome_check_sentences(report.goal_verdict, report.outcome_checks_passed) {
        line!("{sentence}\n");
    }
    if report.semantic_metrics.has_concurrency() {
        let sm = &report.semantic_metrics;
        line!(
            "**Semantic concurrency** · {} monotone landing(s), {} SSI hazard(s) caught, {} structural merge(s) resolved\n",
            sm.monotone_landings,
            sm.ssi_hazards,
            sm.structural_merges
        );
    }
    if candidate.is_empty() {
        line!("No final commit is recorded for this run.\n");
        if let Some(proof) = &report.mutation_proof {
            line!(
                "**Mutation proof** · {}% ({} killed, {} survived, {} uncompiled)\n",
                proof.kill_rate_pct,
                proof.killed,
                proof.survived,
                proof.uncompiled
            );
        }
    } else {
        line!("What the run records prove about {}:\n", code(candidate));
        line!("| Claim | Result | Record |");
        line!("| --- | --- | --- |");
        for item in &report.evidence {
            let source = if item.source.is_empty() {
                "-".to_owned()
            } else {
                code(&item.source)
            };
            line!("| {} | {} | {source} |", item.claim, item.result);
        }
        line!("");
    }
    if report.unresolved.is_empty() {
        line!("**Ready for review.**");
    } else {
        if report.goal_verdict == "verified" {
            if report
                .mutation_proof
                .as_ref()
                .is_some_and(|p| p.survived > 0)
            {
                line!("**Attention required:**\n");
            } else {
                line!("**Per-task coverage gaps**\n");
            }
        } else {
            line!("**Unresolved:**\n");
        }
        for reason in &report.unresolved {
            line!("- {}", inline(reason));
        }
    }

    line!("\n## {placed} Blocks\n");
    if landed.is_empty() {
        line!("No blocks {}.", placed.to_lowercase());
    } else {
        line!("| Agent | Commit | Intent | Resolution | Cost (USD) |");
        line!("| --- | --- | --- | --- | --- |");
        for block in &landed {
            line!(
                "| {} | {} | {} | {} | {} |",
                inline(&block.agent),
                or_dash(short_sha(&block.commit)),
                or_dash(inline(&block.intent)),
                inline(&block.resolution),
                display_cost(block.cost_usd)
            );
        }
        for block in &landed {
            line!(
                "\n### {} ({})\n",
                inline(&block.agent),
                or_dash(short_sha(&block.commit))
            );
            if !block.subject.is_empty() {
                line!("- **Subject:** {}", inline(&block.subject));
            }
            line!("- **Intent:** {}", or_dash(inline(&block.intent)));
            if !block.changes.is_empty() {
                line!("- **Changes:** {}", inline(&block.changes));
            }
            line!("- **Resolution:** {}", inline(&block.resolution));
            if block.resolution == "salvaged" && !block.detail.is_empty() {
                line!("- **Salvage:** {}", inline(&block.detail));
            }
            line!(
                "- **Time:** agent {:.1}s, test {:.1}s, repair {:.1}s",
                block.agent_s,
                block.test_s,
                block.repair_s
            );
            line!("- **Files touched:** {}", block.files.len());
            for file in block.files.iter().take(MAX_FILES_PER_BLOCK) {
                line!("  - {}", code(file));
            }
            if block.files.len() > MAX_FILES_PER_BLOCK {
                line!("  - and {} more", block.files.len() - MAX_FILES_PER_BLOCK);
            }
        }
    }

    if !events.guards.is_empty() {
        let passed = events.guards.iter().filter(|g| g.passed).count();
        line!("\n## Guard & Verification Verdicts\n");
        line!(
            "{passed} passed, {} failed.\n",
            events.guards.len() - passed
        );
        line!("| Agent | Guard | Verdict | Detail |");
        line!("| --- | --- | --- | --- |");
        for guard in &events.guards {
            line!(
                "| {} | {} | {} | {} |",
                inline(&guard.agent),
                inline(&guard.guard),
                if guard.passed { "pass" } else { "**fail**" },
                or_dash(inline(&guard.detail))
            );
        }
    }

    if !failed.is_empty() {
        line!("\n## Quarantined / Failed Tasks\n");
        line!("Tasks excluded from the run's published or staged commits.\n");
        line!("| Agent | Outcome | Task | Detail |");
        line!("| --- | --- | --- | --- |");
        for block in &failed {
            let detail = if block.detail.is_empty() {
                events
                    .rejections
                    .get(&block.agent)
                    .unwrap_or(&block.resolution)
            } else {
                &block.detail
            };
            line!(
                "| {} | {} | {} | {} |",
                inline(&block.agent),
                inline(&block.outcome),
                or_dash(inline(&block.intent)),
                or_dash(inline(detail))
            );
        }
    }

    line!("\n## Rollback\n");
    if let Some(saved) = &report.pre_rollback_ref {
        line!(
            "Already rolled back with `swarm rollback`. The tip it left, with this run's work, is saved at {}.",
            code(saved)
        );
        return body;
    }
    if report.destination_state == "branch_only" {
        if let Some(saved) = &report.rollback_ref {
            line!(
                "With {} checked out, restore its tip from before publication:",
                code(&report.branch)
            );
            line!(
                "\n```sh\nswarm rollback {} {}\n```",
                shell_quote(&report.repo.display().to_string()),
                shell_quote(saved)
            );
        } else {
            line!(
                "Nothing was merged. Review the work on {} before deciding whether to keep it.",
                code(&report.branch)
            );
        }
        return body;
    }
    if let Some(rollback_ref) = &report.rollback_ref {
        if rollback_ref.starts_with("refs/swarm/pre-publish/") {
            line!("Restore the branch to where it was before the run published to it:\n");
        } else {
            line!("Restore the pre-merge state:\n");
        }
        line!(
            "```sh\nswarm rollback {} {}\n```\n",
            shell_quote(&report.repo.display().to_string()),
            shell_quote(rollback_ref)
        );
    }
    if staged
        || report.base.is_empty()
        || tip.is_empty()
        || report.base == tip
        || (!report.verified_tip.is_empty() && report.verified_tip != tip)
    {
        line!("No commit range to revert.");
    } else {
        line!("Revert the run's commits:\n");
        line!("```sh\ngit revert {}..{tip}\n```", report.base);
    }
    body
}

/// Arguments for `gh pr create`. `opts.title` overrides the report's title.
pub fn gh_pr_create_args(report: &PrReport, body_file: &Path, opts: &PrOptions) -> Vec<String> {
    let mut args = vec![
        "pr".to_owned(),
        "create".to_owned(),
        "--title".to_owned(),
        opts.title.as_ref().unwrap_or(&report.title).clone(),
        "--body-file".to_owned(),
        body_file.display().to_string(),
        "--head".to_owned(),
        report.branch.clone(),
    ];
    if let Some(base) = &opts.base_branch {
        args.extend(["--base".to_owned(), base.clone()]);
    }
    if opts.draft {
        args.push("--draft".to_owned());
    }
    args
}

/// Open a pull request with the GitHub CLI and return its URL.
pub fn open_github_pr(report: &PrReport, opts: &PrOptions) -> io::Result<String> {
    if let Some(publication) = &report.publication {
        let has_verified_head = publication.status == "published"
            || (publication.status == "noop"
                && report.verified_tip == publication.tip
                && report.base != publication.tip);
        if !has_verified_head {
            return Err(io::Error::other(format!(
                "run publication is {}; a pull request requires a published branch",
                publication.status
            )));
        }
        let head = format!("refs/heads/{}", report.branch);
        let actual = git(&report.repo, &["rev-parse", "--verify", &head])?;
        if actual != publication.tip {
            return Err(io::Error::other(format!(
                "{head} moved from the run's published commit {} to {actual}",
                publication.tip
            )));
        }
    }
    checked(command("gh", &report.repo).arg("--version"), "gh --version").map_err(|e| {
        io::Error::new(
            e.kind(),
            format!("the GitHub CLI `gh` is required to open a pull request: {e}"),
        )
    })?;

    if opts.push {
        if report.branch.starts_with('-') {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "branch name must not start with '-'",
            ));
        }
        // Plain `git`, so the user's credentials and pre-push hooks apply.
        checked(
            git_command(&report.repo).args(["push", "-u", "origin", &report.branch]),
            "git push",
        )?;
    }

    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let body_file =
        std::env::temp_dir().join(format!("swarm-pr-{}-{nanos}.md", std::process::id()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&body_file)?;
    let output = file.write_all(report.body.as_bytes()).and_then(|()| {
        checked(
            command("gh", &report.repo).args(gh_pr_create_args(report, &body_file, opts)),
            "gh pr create",
        )
    });
    let _ = fs::remove_file(&body_file);
    Ok(String::from_utf8_lossy(&output?.stdout).trim().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::run_record::{save_manifest_extra, save_run_manifest, RunManifest};

    struct Fixture {
        root: PathBuf,
        repo: PathBuf,
        run_dir: PathBuf,
        base: String,
        tip: String,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    /// A repo with one landed commit on `swarm/test`, and a run directory in
    /// which `agent-1` landed it and `agent-2` failed its tests.
    fn fixture(name: &str) -> Fixture {
        let root = std::env::temp_dir().join(format!("swarm-pr-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let repo = root.join("repo");
        let run_dir = root.join("run");
        fs::create_dir_all(&repo).unwrap();
        fs::create_dir_all(run_dir.join("agent-1")).unwrap();
        fs::create_dir_all(run_dir.join("agent-2")).unwrap();

        git(&repo, &["init", "--quiet"]).unwrap();
        fs::write(repo.join("a.txt"), "a\n").unwrap();
        git(&repo, &["add", "--all"]).unwrap();
        git(&repo, &["commit", "--quiet", "-m", "base"]).unwrap();
        let base = git(&repo, &["rev-parse", "HEAD"]).unwrap();
        git(&repo, &["checkout", "--quiet", "-b", "swarm/test"]).unwrap();
        fs::write(repo.join("b.txt"), "b\n").unwrap();
        git(&repo, &["add", "--all"]).unwrap();
        let message = "Swarm task agent-1\n\nSwarm-Task: add b\n\
                       Swarm-Intent: Add the b file | ping @someone\n\
                       Swarm-Changes: added=b.txt";
        git(&repo, &["commit", "--quiet", "-m", message]).unwrap();
        let tip = git(&repo, &["rev-parse", "HEAD"]).unwrap();

        save_run_manifest(
            &run_dir,
            &RunManifest {
                repo: repo.clone(),
                branch: "swarm/test".to_owned(),
                base: base.clone(),
                test: "true".to_owned(),
                runner: vec!["sh".to_owned()],
                tasks: vec!["one.md".to_owned(), "two.md".to_owned()],
            },
        )
        .unwrap();
        fs::write(
            run_dir.join("results.tsv"),
            format!(
                "agent\toutcome\tcheckout_s\tagent_s\tqueue_s\tmerge_s\ttest_s\tcommit\tresolution\trepair_s\n\
                 agent-1\taccepted\t0.1\t12.5\t0.0\t0.1\t3.0\t{tip}\tunion+repair\t2.0\n\
                 agent-2\ttests_failed\t0.1\t8.0\t0.0\t0.1\t1.0\t\t-\t0.0\n\
                 # published\tswarm/test\t{tip}\tlanded=1\tsubmitted=2\n"
            ),
        )
        .unwrap();
        fs::write(
            run_dir.join("summary.json"),
            format!(
                "{{\"branch\": \"swarm/test\", \"tip\": \"{tip}\", \"landed\": 1, \
                 \"submitted\": 2, \"repaired\": 1, \"wall_s\": 42.5, \"gates\": 3}}\n"
            ),
        )
        .unwrap();
        fs::write(
            run_dir.join("events.jsonl"),
            concat!(
                "{\"event\":\"run_start\",\"tasks\":[{\"agent\":\"agent-2\",\"summary\":\"Break things\"}]}\n",
                "{\"event\":\"guard_verdict\",\"agent\":\"agent-2\",\"guard\":\"protect\",\"passed\":false,\"detail\":\"rewrote a test\"}\n",
                "{\"event\":\"block_rejected\",\"agent\":\"agent-2\",\"outcome\":\"tests_failed\",\"detail\":\"gate exited 1\"}\n",
                "{\"event\":\"trunca",
            ),
        )
        .unwrap();
        fs::write(
            run_dir.join("agent-1/agent.log"),
            "{\"type\":\"result\",\"total_cost_usd\":0.25}\n",
        )
        .unwrap();
        fs::write(run_dir.join("agent-1/repair.log"), "{\"cost_usd\": 0.5}\n").unwrap();
        fs::write(
            run_dir.join("agent-2/agent.log"),
            "{\"total_cost_usd\":1.0}\n",
        )
        .unwrap();

        Fixture {
            root,
            repo,
            run_dir,
            base,
            tip,
        }
    }

    fn publish(f: &Fixture, rows: &str, tip: &str, verified: &str) {
        fs::write(
            f.run_dir.join("results.tsv"),
            format!("{rows}# published\tswarm/test\t{tip}\tverified_tip={verified}\n"),
        )
        .unwrap();
        fs::write(
            f.run_dir.join("summary.json"),
            format!(r#"{{"tip":"{tip}"}}"#),
        )
        .unwrap();
    }

    #[test]
    fn completion_alone_does_not_verify_the_goal_even_for_an_empty_submission() {
        let f = fixture("goal-empty");
        publish(
            &f,
            "agent-1\tno_changes\nagent-2\tno_changes\n",
            &f.base,
            &f.base,
        );
        assert_eq!(goal_verdict(&f.run_dir), "unverified");
        let rows = format!(
            "# task_final\tagent-1\taccepted\t{}\nagent-2\tno_changes\n",
            f.tip
        );
        publish(&f, &rows, &f.tip, &f.tip);
        assert_eq!(goal_verdict(&f.run_dir), "unverified");

        // A branch pass alone can just mean some acceptance checks ran.
        save_manifest_extra(&f.run_dir, "branch_final_check", "passed").unwrap();
        assert_eq!(goal_verdict(&f.run_dir), "unverified");
        fs::write(f.run_dir.join("branch-final-check.log"), "").unwrap();
        assert_eq!(goal_verdict(&f.run_dir), "verified");
        let report = build_pr_report(&f.run_dir, &PrOptions::default()).unwrap();
        assert_eq!(report.goal_verdict, "verified");
        assert!(report.body.contains("**Goal verdict** · verified"));
        let inspection =
            crate::inspection::inspect(&f.repo, std::slice::from_ref(&f.run_dir)).unwrap();
        assert!(inspection.text().contains("Goal verdict · verified"));
        assert_eq!(
            field(&inspection.runs[0].json(), "goal_verdict"),
            "verified"
        );

        publish(&f, &rows, &f.tip, &f.base);
        assert_eq!(goal_verdict(&f.run_dir), "unverified");
        publish(&f, &rows, &f.tip, "");
        assert_eq!(goal_verdict(&f.run_dir), "unverified");
        publish(&f, "agent-1\tno_changes\n", &f.tip, &f.tip);
        assert_eq!(goal_verdict(&f.run_dir), "unverified");
        publish(&f, &rows, &f.tip, &f.tip);
        save_manifest_extra(&f.run_dir, "branch_final_check", "failed").unwrap();
        assert_eq!(goal_verdict(&f.run_dir), "failed");
        save_manifest_extra(&f.run_dir, "branch_check_error", "true").unwrap();
        assert_eq!(goal_verdict(&f.run_dir), "unverified");
        save_manifest_extra(&f.run_dir, "branch_check_error", "false").unwrap();
        save_manifest_extra(&f.run_dir, "branch_final_check", "passed").unwrap();
        save_manifest_extra(&f.run_dir, "branch_final_candidate", &f.base).unwrap();
        assert_eq!(goal_verdict(&f.run_dir), "unverified");
    }

    #[test]
    fn a_moved_merge_target_requires_fresh_gate_and_goal_evidence() {
        let f = fixture("goal-merge");
        let rows = format!(
            "# task_final\tagent-1\taccepted\t{}\nagent-2\tno_changes\n",
            f.tip
        );
        publish(&f, &rows, &f.tip, &f.tip);
        save_manifest_extra(&f.run_dir, "branch_final_check", "passed").unwrap();
        fs::write(f.run_dir.join("branch-final-check.log"), "").unwrap();
        save_manifest_extra(&f.run_dir, "auto_merge_result", "merged").unwrap();
        fs::write(
            f.run_dir.join("auto-merge.json"),
            format!(
                r#"{{"merged_tip":"{}","fast_forwarded":false}}"#,
                "a".repeat(40)
            ),
        )
        .unwrap();
        fs::write(f.run_dir.join("merge-test.log"), "").unwrap();
        assert_eq!(goal_verdict(&f.run_dir), "unverified");
        fs::write(f.run_dir.join("final-check.log"), "").unwrap();
        assert_eq!(goal_verdict(&f.run_dir), "verified");
        fs::remove_file(f.run_dir.join("merge-test.log")).unwrap();
        assert_eq!(goal_verdict(&f.run_dir), "unverified");

        // A failed test rerun before the merge is a failure, reported with
        // its own log and not as a final check.
        fs::remove_file(f.run_dir.join("auto-merge.json")).unwrap();
        fs::remove_file(f.run_dir.join("final-check.log")).unwrap();
        fs::write(f.run_dir.join("merge-test.log"), "").unwrap();
        save_manifest_extra(&f.run_dir, "auto_merge_result", "merge_test_failed").unwrap();
        assert_eq!(goal_verdict(&f.run_dir), "failed");
    }

    #[test]
    fn every_task_needs_acceptance_on_the_candidate_without_a_final_check() {
        let f = fixture("goal-accept");
        let rows = format!(
            "agent-1\tno_changes\n# task_final\tagent-2\taccepted\t{}\n",
            f.tip
        );
        publish(&f, &rows, &f.tip, &f.tip);
        for (index, name) in ["one.md", "two.md"].iter().enumerate() {
            let dir = f.run_dir.join(format!("task-inputs/agent-{}", index + 1));
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join(name), "---\naccept: test -f a.txt\n---\nCheck a.").unwrap();
        }
        let record = |commit: &str, result: &str| {
            fs::write(
                f.run_dir.join("final-acceptance.tsv"),
                format!("commit\t{commit}\nagent-1\t{result}\tbranch-accept-1.log\n"),
            )
            .unwrap();
        };
        record(&f.base, "passed");
        assert_eq!(goal_verdict(&f.run_dir), "unverified");
        // Agent 2 passed its own gate on the published commit.
        record(&f.tip, "passed");
        assert_eq!(goal_verdict(&f.run_dir), "verified");
        record(&f.tip, "failed");
        assert_eq!(goal_verdict(&f.run_dir), "failed");
    }

    #[test]
    fn a_failed_suite_is_distinct_from_a_recorded_acceptance_failure() {
        let f = fixture("goal-rejected");
        assert_eq!(goal_verdict(&f.run_dir), "unverified");
        fs::write(f.run_dir.join("events.jsonl"),
            r#"{"event":"block_rejected","agent":"agent-2","outcome":"tests_failed","detail":"Acceptance check failed (see agent-2/test.log)"}"#).unwrap();
        assert_eq!(goal_verdict(&f.run_dir), "failed");
    }

    /// Give the first `count` manifest tasks an acceptance command. The snapshot
    /// must carry the manifest's file name, or the task counts as unchecked.
    fn accept_tasks(f: &Fixture, count: usize) {
        for (index, name) in ["one.md", "two.md"].iter().take(count).enumerate() {
            let dir = f.run_dir.join(format!("task-inputs/agent-{}", index + 1));
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join(name), "---\naccept: test -f a.txt\n---\nCheck a.").unwrap();
        }
    }

    fn record_acceptance(f: &Fixture, results: &[(&str, &str)]) {
        let mut body = format!("commit\t{}\n", f.tip);
        for (agent, result) in results {
            body.push_str(&format!("{agent}\t{result}\tbranch-accept.log\n"));
        }
        fs::write(f.run_dir.join("final-acceptance.tsv"), body).unwrap();
    }

    /// A run whose only landed task passed its acceptance check on the final commit.
    fn verified_by_one_acceptance_check(name: &str) -> Fixture {
        let f = fixture(name);
        // A one-task run, so the single acceptance check is the only outcome check.
        save_run_manifest(
            &f.run_dir,
            &RunManifest {
                repo: f.repo.clone(),
                branch: "swarm/test".to_owned(),
                base: f.base.clone(),
                test: "true".to_owned(),
                runner: vec!["sh".to_owned()],
                tasks: vec!["one.md".to_owned()],
            },
        )
        .unwrap();
        let rows = format!("# task_final\tagent-1\taccepted\t{}\n", f.tip);
        publish(&f, &rows, &f.tip, &f.tip);
        accept_tasks(&f, 1);
        record_acceptance(&f, &[("agent-1", "passed")]);
        assert_eq!(goal_verdict(&f.run_dir), "verified");
        f
    }

    #[test]
    fn p2_verdicts_missing_summary_is_optional_for_inspection_but_cannot_verify() {
        let f = verified_by_one_acceptance_check("verdict-summary");
        let manifest = load_run_manifest(&f.run_dir).unwrap();
        let run = load_run_disposition(&f.run_dir).unwrap();
        let matches = || crate::run_record::saved_summary_matches(&f.run_dir, &manifest, &run);
        let path = f.run_dir.join("summary.json");
        assert!(matches());
        fs::remove_file(&path).unwrap();
        assert!(matches());
        assert_eq!(goal_verdict(&f.run_dir), "unverified");
        for raw in ["{", r#"{"branch":"other"}"#] {
            fs::write(&path, raw).unwrap();
            assert!(!matches());
            assert_eq!(goal_verdict(&f.run_dir), "unverified");
        }
    }

    #[test]
    fn p2_verdicts_partial_event_tail_preserves_rejection_in_report_and_status() {
        let f = fixture("verdict-rejection");
        fs::write(f.run_dir.join("events.jsonl"), concat!(
            r#"{"event":"block_rejected","agent":"agent-2","detail":"Acceptance check failed (see agent-2/test.log)"}"#,
            "\n{"
        )).unwrap();
        let report = build_pr_report(&f.run_dir, &PrOptions::default()).unwrap();
        assert_eq!(report.goal_verdict, "failed");
        assert_eq!(verdict_for(&f.run_dir, None), report.goal_verdict);
    }

    #[test]
    fn outcome_checks_one_task_verdict_warns_in_report() {
        let f = verified_by_one_acceptance_check("outcome-checks-one");
        let report = build_pr_report(&f.run_dir, &PrOptions::default()).unwrap();
        assert_eq!(report.goal_verdict, "verified");
        assert_eq!(report.outcome_checks_passed, 1);
        assert!(report
            .body
            .contains("Verified by 1 outcome check(s) on the final commit."));
        assert!(report.body.contains("Fewer than two outcome checks"));
    }

    #[test]
    fn outcome_checks_two_tasks_verdict_does_not_warn() {
        let f = fixture("outcome-checks-two");
        let rows = format!(
            "# task_final\tagent-1\taccepted\t{tip}\n# task_final\tagent-2\taccepted\t{tip}\n",
            tip = f.tip
        );
        publish(&f, &rows, &f.tip, &f.tip);
        accept_tasks(&f, 2);
        record_acceptance(&f, &[("agent-1", "passed"), ("agent-2", "passed")]);
        assert_eq!(goal_verdict(&f.run_dir), "verified");
        let report = build_pr_report(&f.run_dir, &PrOptions::default()).unwrap();
        assert_eq!(report.goal_verdict, "verified");
        assert_eq!(report.outcome_checks_passed, 2);
        assert!(report
            .body
            .contains("Verified by 2 outcome check(s) on the final commit."));
        assert!(!report.body.contains("Fewer than two outcome checks"));
    }

    #[test]
    fn outcome_checks_unverified_body_has_neither_line() {
        let f = fixture("outcome-checks-unverified");
        publish(
            &f,
            "agent-1\tno_changes\nagent-2\tno_changes\n",
            &f.tip,
            &f.tip,
        );
        let report = build_pr_report(&f.run_dir, &PrOptions::default()).unwrap();
        assert_eq!(report.goal_verdict, "unverified");
        assert_eq!(report.outcome_checks_passed, 0);
        assert!(!report.body.contains("outcome check(s) on the final commit"));
        assert!(!report.body.contains("Fewer than two outcome checks"));
    }

    #[test]
    fn outcome_checks_inspection_json_counts_verified_run() {
        let f = verified_by_one_acceptance_check("outcome-checks-json");
        let inspection =
            crate::inspection::inspect(&f.repo, std::slice::from_ref(&f.run_dir)).unwrap();
        let json = inspection.runs[0].json();
        assert_eq!(
            json.get("outcome_checks_passed").and_then(|v| v.as_f64()),
            Some(1.0)
        );
        assert!(inspection.text().contains("Fewer than two outcome checks"));
    }

    #[test]
    fn extracts_trailers_files_and_costs() {
        let f = fixture("trailers");
        let report = build_pr_report(&f.run_dir, &PrOptions::default()).unwrap();

        assert_eq!(report.title, "Swarm: swarm/test (1/2 tasks landed)");
        assert_eq!((report.landed, report.submitted), (1, 2));
        assert_eq!(report.base, f.base);
        let block = &report.blocks[0];
        assert_eq!(block.commit, f.tip);
        assert_eq!(block.subject, "Swarm task agent-1");
        assert_eq!(block.intent, "Add the b file | ping @someone");
        assert_eq!(block.changes, "added=b.txt");
        assert_eq!(block.files, ["b.txt"]);
        assert_eq!(block.resolution, "union+repair");
        assert_eq!(
            (block.agent_s, block.test_s, block.repair_s),
            (12.5, 3.0, 2.0)
        );
        assert_eq!(block.cost_usd, Some(0.75));
        assert_eq!(report.blocks[1].cost_usd, Some(1.0));
        assert_eq!(report.total_cost_usd, Some(1.75));
    }

    #[test]
    fn body_has_all_sections() {
        let f = fixture("body");
        let body = build_pr_report(&f.run_dir, &PrOptions::default())
            .unwrap()
            .body;

        for expected in [
            "## Summary",
            "| Landed / Submitted | 1 / 2 |",
            "| Wall Time | 42.5s |",
            "| Gate Runs | 3 |",
            "| Repairs | 1 |",
            "| Total Cost (USD) | $1.7500 |",
            "| Branch | `swarm/test` |",
            "## Verification",
            "| Test gate | not recorded for this commit | `results.tsv` |",
            "| agent-2 (two.md) acceptance check | task did not land | `results.tsv` |",
            "**Unresolved:**",
            "- agent-1 (one.md) has no acceptance check",
            "- agent-2 (two.md) did not land",
            "## Landed Blocks",
            "  - `b.txt`",
            "## Guard & Verification Verdicts",
            "| agent-2 | protect | **fail** | rewrote a test |",
            "## Quarantined / Failed Tasks",
            "| agent-2 | tests_failed | Break things | gate exited 1 |",
            "## Rollback",
        ] {
            assert!(body.contains(expected), "missing {expected:?} in:\n{body}");
        }
        assert!(body.contains(&format!("### agent-1 ({})", &f.tip[..8])));
        // Nothing was merged, so the report offers no revert of a merge.
        assert!(body.contains("Nothing was merged"), "{body}");
        assert!(!body.contains("git branch -D"), "{body}");
        assert!(!body.contains("git revert"), "{body}");
        assert!(!body.contains("swarm rollback"));
        assert!(body.contains("Add the b file \\| ping @\u{200b}someone"));
    }

    #[test]
    fn includes_rollback_command_when_ref_is_known() {
        let f = fixture("rollback");
        let rollback = "refs/swarm/pre-merge/swarm-test";
        fs::write(
            f.run_dir.join("auto-merge.json"),
            format!("{{\"rollback_ref\":\"{rollback}\"}}\n"),
        )
        .unwrap();
        let command = format!("swarm rollback {} ", shell_quote(f.repo.to_str().unwrap()));
        let report = build_pr_report(&f.run_dir, &PrOptions::default()).unwrap();
        assert_eq!(report.rollback_ref.as_deref(), Some(rollback));
        assert!(report.body.contains(&format!("{command}{rollback}\n")));

        // The manifest takes precedence over `auto-merge.json`.
        save_manifest_extra(&f.run_dir, "rollback_ref", "refs/swarm/pre-merge/new").unwrap();
        let report = build_pr_report(&f.run_dir, &PrOptions::default()).unwrap();
        assert!(report
            .body
            .contains(&format!("{command}refs/swarm/pre-merge/new\n")));
    }

    #[test]
    fn reads_commits_after_branch_is_deleted() {
        let f = fixture("deleted");
        git(&f.repo, &["checkout", "--quiet", "--detach", &f.base]).unwrap();
        git(&f.repo, &["branch", "-D", "swarm/test"]).unwrap();
        let report = build_pr_report(&f.run_dir, &PrOptions::default()).unwrap();
        assert_eq!(report.blocks[0].changes, "added=b.txt");
        assert_eq!(report.blocks[0].files, ["b.txt"]);
    }

    #[test]
    fn cost_file_overrides_total_and_summary_is_optional() {
        let f = fixture("partial");
        fs::write(f.run_dir.join("cost.json"), "{\"total_usd\": 9.5}").unwrap();
        fs::remove_file(f.run_dir.join("summary.json")).unwrap();
        fs::remove_file(f.run_dir.join("events.jsonl")).unwrap();
        let opts = PrOptions {
            title: Some("Custom".to_owned()),
            ..PrOptions::default()
        };
        let report = build_pr_report(&f.run_dir, &opts).unwrap();
        assert_eq!(report.title, "Custom");
        assert_eq!(report.total_cost_usd, Some(9.5));
        assert_eq!((report.landed, report.submitted), (1, 2));
        assert!(report.body.contains("| Wall Time | - |"));
        assert!(!report.body.contains("## Guard & Verification Verdicts"));
        assert!(!report.body.contains("git branch -D"));
    }

    #[test]
    fn missing_results_is_an_error() {
        let f = fixture("missing");
        fs::remove_file(f.run_dir.join("results.tsv")).unwrap();
        assert!(build_pr_report(&f.run_dir, &PrOptions::default()).is_err());
    }

    #[test]
    fn builds_gh_arguments() {
        let f = fixture("args");
        let report = build_pr_report(&f.run_dir, &PrOptions::default()).unwrap();
        let body = Path::new("/tmp/body.md");
        let plain = gh_pr_create_args(&report, body, &PrOptions::default());
        assert_eq!(
            plain,
            [
                "pr",
                "create",
                "--title",
                "Swarm: swarm/test (1/2 tasks landed)",
                "--body-file",
                "/tmp/body.md",
                "--head",
                "swarm/test",
            ]
        );

        let opts = PrOptions {
            title: Some("Custom".to_owned()),
            base_branch: Some("main".to_owned()),
            draft: true,
            push: false,
        };
        let full = gh_pr_create_args(&report, body, &opts);
        assert_eq!(full[3], "Custom");
        assert_eq!(full[8..], ["--base", "main", "--draft"]);
    }

    fn mutant_outcome(
        id: &str,
        file: &str,
        line: usize,
        kind: crate::mutation::MutantKind,
        before: &str,
        after: &str,
        status: crate::mutation::MutantStatus,
    ) -> crate::mutation::MutantOutcome {
        crate::mutation::MutantOutcome {
            spec: crate::mutation::MutantSpec {
                id: id.to_owned(),
                file: file.to_owned(),
                line,
                col: 1,
                kind,
                before: before.to_owned(),
                after: after.to_owned(),
                original_line: format!("check({before})"),
                mutated_line: format!("check({after})"),
                priority: kind.priority(),
            },
            status,
            elapsed_ms: 10,
            killing_tests: Vec::new(),
            detail: String::new(),
        }
    }

    #[test]
    fn mutation_proof_and_semantic_metrics_render_in_pr_verification() {
        use crate::mutation::{save_proof_certificate, MutantKind, MutantStatus, MutationReport};

        let f = verified_by_one_acceptance_check("pr-mutation-clean");
        let before = build_pr_report(&f.run_dir, &PrOptions::default()).unwrap();
        assert!(before.mutation_proof.is_none());
        assert!(!before.body.contains("Mutation proof"));
        assert!(!before.body.contains("Semantic concurrency"));
        assert!(before.body.contains("**Ready for review.**"));

        fs::write(
            f.run_dir.join("summary.json"),
            format!(
                "{{\"tip\":\"{}\",\"ssi_hazards\":1,\"monotone_landings\":2,\"structural_merges\":3,\"mutants_killed\":2,\"mutants_survived\":0}}\n",
                f.tip
            ),
        )
        .unwrap();
        let proof = MutationReport::from_outcomes(
            f.base.clone(),
            f.tip.clone(),
            3,
            vec![
                mutant_outcome(
                    "m1",
                    "src/lib.rs",
                    12,
                    MutantKind::EqualityFlip,
                    "==",
                    "!=",
                    MutantStatus::Killed,
                ),
                mutant_outcome(
                    "m2",
                    "src/lib.rs",
                    24,
                    MutantKind::BoundaryFlip,
                    "<",
                    "<=",
                    MutantStatus::Killed,
                ),
                mutant_outcome(
                    "m3",
                    "src/lib.rs",
                    36,
                    MutantKind::ArithmeticFlip,
                    "+",
                    "-",
                    MutantStatus::Uncompiled,
                ),
            ],
        );
        save_proof_certificate(&f.run_dir, &proof).unwrap();

        let report = build_pr_report(&f.run_dir, &PrOptions::default()).unwrap();
        assert_eq!(report.mutation_proof.as_ref().map(|p| p.killed), Some(2));
        assert_eq!(report.semantic_metrics.ssi_hazards, 1);
        assert_eq!(report.semantic_metrics.monotone_landings, 2);
        assert_eq!(report.semantic_metrics.structural_merges, 3);
        assert!(
            report
                .body
                .contains("| Mutation proof | 100% (2 killed, 0 survived, 1 uncompiled) | `mutation-proof.json` |"),
            "{}",
            report.body
        );
        assert!(
            report.body.contains(
                "**Semantic concurrency** · 2 monotone landing(s), 1 SSI hazard(s) caught, 3 structural merge(s) resolved"
            ),
            "{}",
            report.body
        );
        assert!(report.unresolved.is_empty(), "{:?}", report.unresolved);
        assert!(report.body.contains("**Ready for review.**"));
    }

    #[test]
    fn mutation_proof_with_surviving_mutants_lists_each_site_under_attention() {
        use crate::mutation::{save_proof_certificate, MutantKind, MutantStatus, MutationReport};

        let f = verified_by_one_acceptance_check("pr-mutation-surviving");
        let proof = MutationReport::from_outcomes(
            f.base.clone(),
            f.tip.clone(),
            4,
            vec![
                mutant_outcome(
                    "m1",
                    "src/parse.rs",
                    10,
                    MutantKind::LogicalFlip,
                    "&&",
                    "||",
                    MutantStatus::Killed,
                ),
                mutant_outcome(
                    "m2",
                    "src/parse.rs",
                    15,
                    MutantKind::ArithmeticFlip,
                    "+",
                    "-",
                    MutantStatus::Killed,
                ),
                mutant_outcome(
                    "m3",
                    "src/parse.rs",
                    19,
                    MutantKind::EqualityFlip,
                    "==",
                    "!=",
                    MutantStatus::Survived,
                ),
                mutant_outcome(
                    "m4",
                    "src/guard.rs",
                    88,
                    MutantKind::BoundaryFlip,
                    "<",
                    "<=",
                    MutantStatus::Survived,
                ),
            ],
        );
        save_proof_certificate(&f.run_dir, &proof).unwrap();

        let report = build_pr_report(&f.run_dir, &PrOptions::default()).unwrap();
        assert!(
            report
                .body
                .contains("| Mutation proof | 50% (2 killed, 2 survived, 0 uncompiled) | `mutation-proof.json` |"),
            "{}",
            report.body
        );
        assert!(!report.body.contains("**Ready for review.**"));
        assert!(report.body.contains("**Attention required:**"));
        assert!(
            report
                .unresolved
                .iter()
                .any(|u| u.contains("src/parse.rs:19") && u.contains("== -> !=")),
            "{:?}",
            report.unresolved
        );
        assert!(
            report
                .unresolved
                .iter()
                .any(|u| u.contains("src/guard.rs:88") && u.contains("< -> <=")),
            "{:?}",
            report.unresolved
        );
        assert!(report
            .body
            .contains("src/parse.rs:19 [equality_flip]: == -> !="));
        assert!(report
            .body
            .contains("src/guard.rs:88 [boundary_flip]: &lt; -> &lt;="));
    }

    #[test]
    fn salvage_and_repair_visibility_in_pr_report() {
        let f = verified_by_one_acceptance_check("salvage-pr");
        let results = format!(
            "agent\toutcome\tcheckout_s\tagent_s\tqueue_s\tmerge_s\ttest_s\tcommit\tresolution\trepair_s\n\
             # base\t{}\ttest_s=0.100\tstatus=true\n\
             agent-1\taccepted\t0.100\t1.000\t0.000\t0.050\t0.200\t{}\tsalvaged\t0.000\n\
             # task_final\tagent-1\taccepted\t{}\tsalvaged 2/3 components; dropped: b.py\n\
             # published\trefs/heads/integration/salvage-pr\t{}\tlanded=1\tsubmitted=1\tverified_tip={}\n",
            f.base, f.tip, f.tip, f.tip, f.tip
        );
        fs::write(f.run_dir.join("results.tsv"), results).unwrap();

        let report = build_pr_report(&f.run_dir, &PrOptions::default()).unwrap();
        assert!(report.body.contains("| Salvaged | 1 |"), "{}", report.body);
        assert!(
            report
                .body
                .contains("- **Salvage:** salvaged 2/3 components; dropped: b.py"),
            "{}",
            report.body
        );
    }
}
