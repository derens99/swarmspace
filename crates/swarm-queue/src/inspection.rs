//! Local evidence for a reviewer. Never fetch, check out a tree, read prompts
//! or run a command from a manifest.
use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::cost::{display_cost, RunCosts};
use crate::json::{parse_json, JsonVal as J};
use crate::mutation::{load_proof_certificate, MutationReport};
use crate::process::{git_command, read_git};
use crate::run_record::{
    load_manifest_extra, load_resume_tasks, load_run_disposition, load_run_manifest,
    RunDisposition, RunManifest, RunPublication,
};

pub(crate) mod collaboration;
pub(crate) mod verdict;

pub(crate) use crate::json::{field, obj, string, strings};

fn oid(s: &str) -> bool {
    matches!(s.len(), 40 | 64) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn resolve(repo: &Path, reference: &str) -> Option<String> {
    if !reference.starts_with("refs/") {
        return None;
    }
    read_git(repo, &["show-ref", "--verify", "--hash", reference])
        .ok()
        .filter(|s| oid(s))
}

fn contains(repo: &Path, tip: &str, commit: &str) -> Option<bool> {
    if !oid(tip) || !oid(commit) {
        return None;
    }
    match git_command(repo)
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .args(["merge-base", "--is-ancestor", commit, tip])
        .output()
        .ok()?
        .status
        .code()?
    {
        0 => Some(true),
        1 => Some(false),
        _ => None,
    }
}

#[derive(Default, Debug)]
pub struct Destination {
    pub state: &'static str,
    pub description: String,
    pub target_branch: String,
    pub merged_tip: String,
    pub previous_tip: String,
    pub rollback_ref: String,
    pub rollback_tip: Option<String>,
    /// Whether the published tip is currently on the target (usually main).
    pub reachable: Option<bool>,
    pub publication_ref_tip: Option<String>,
    pub publication_reachable: Option<bool>,
    pub merged_tip_reachable: Option<bool>,
    /// `refs/swarm/pre-publish/<run>` when the run saved one and it still
    /// exists: the tip the published branch had before the run moved it.
    pub pre_publish_ref: Option<String>,
    /// The `refs/swarm/pre-rollback/...` ref that holds this run's work after
    /// `swarm rollback` undid its merge or publication.
    pub pre_rollback_ref: Option<String>,
    pub needs_review: bool,
}

impl Destination {
    fn outcome(
        mut self,
        state: &'static str,
        description: impl Into<String>,
        review: bool,
    ) -> Self {
        self.state = state;
        self.description = description.into();
        self.needs_review = review;
        self
    }

    pub(crate) fn json(&self) -> J {
        let optional = |s: &str| if s.is_empty() { J::Null } else { string(s) };
        obj([
            ("state", string(self.state)),
            ("description", string(&self.description)),
            ("target_branch", string(&self.target_branch)),
            ("merged_tip", optional(&self.merged_tip)),
            ("previous_tip", optional(&self.previous_tip)),
            ("rollback_ref", optional(&self.rollback_ref)),
            (
                "rollback_tip",
                self.rollback_tip.as_ref().map_or(J::Null, string),
            ),
            ("reachable", self.reachable.map_or(J::Null, J::Bool)),
            (
                "merged_tip_reachable",
                self.merged_tip_reachable.map_or(J::Null, J::Bool),
            ),
            (
                "publication_ref_tip",
                self.publication_ref_tip.as_ref().map_or(J::Null, string),
            ),
            (
                "publication_reachable",
                self.publication_reachable.map_or(J::Null, J::Bool),
            ),
            (
                "pre_publish_ref",
                self.pre_publish_ref.as_ref().map_or(J::Null, string),
            ),
            (
                "pre_rollback_ref",
                self.pre_rollback_ref.as_ref().map_or(J::Null, string),
            ),
            ("needs_review", J::Bool(self.needs_review)),
        ])
    }

    /// The ref `swarm rollback` takes to undo this run while its work is on
    /// the target branch: the merge's own ref, else the one saved when the
    /// run published straight to that branch.
    pub(crate) fn undo_ref(&self) -> Option<&str> {
        if self.pre_rollback_ref.is_some() || self.reachable != Some(true) {
            return None;
        }
        match self.state {
            "merged" => self
                .rollback_tip
                .as_ref()
                .map(|_| self.rollback_ref.as_str()),
            "reachable" => self.pre_publish_ref.as_deref(),
            _ => None,
        }
    }
}

/// The ref under `refs/swarm/pre-rollback/` that `swarm rollback <source>`
/// left behind and that still holds `work`. The rollback names it after the
/// last part of `source`, with a number added when that name was taken.
fn pre_rollback_ref(repo: &Path, source: &str, work: &str) -> Option<String> {
    let slug = source.rsplit('/').next().filter(|slug| !slug.is_empty())?;
    let base = format!("refs/swarm/pre-rollback/{slug}");
    let listed = read_git(
        repo,
        &[
            "for-each-ref",
            "--format=%(refname)",
            "refs/swarm/pre-rollback/",
        ],
    )
    .ok()?;
    listed
        .lines()
        .filter(|name| {
            name.strip_prefix(&base).is_some_and(|rest| {
                rest.is_empty()
                    || rest
                        .strip_prefix('-')
                        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
            })
        })
        .find(|name| {
            resolve(repo, name).is_some_and(|tip| contains(repo, &tip, work) == Some(true))
        })
        .map(str::to_owned)
}

fn short(sha: &str) -> &str {
    sha.get(..7).unwrap_or(sha)
}

/// The branch a run's work is meant for when no merge was attempted, so no
/// record names one: the branch that was checked out when the run started,
/// which the run saved. For a run that saved none, `main` if the repository
/// has that branch, else the branch checked out now unless it is the run's
/// own, else `main`. The saved branch comes first so that the answer does
/// not change with every `git switch`.
fn unrecorded_target(dir: &Path, manifest: &RunManifest) -> String {
    let repo = &manifest.repo;
    let own = manifest.branch.trim_start_matches("refs/heads/");
    let usable = |branch: &String| !branch.is_empty() && branch != own;
    let exists = |branch: &str| resolve(repo, &format!("refs/heads/{branch}")).is_some();
    load_manifest_extra(dir, "start_branch")
        .filter(|branch| usable(branch) && exists(branch))
        .or_else(|| exists("main").then(|| "main".to_owned()))
        .or_else(|| {
            read_git(repo, &["symbolic-ref", "--quiet", "--short", "HEAD"])
                .ok()
                .filter(usable)
        })
        .unwrap_or_else(|| "main".to_owned())
}

/// Check the queue's publication and the *separate* integration outcome.
pub(crate) fn destination(dir: &Path, manifest: &RunManifest, run: &RunDisposition) -> Destination {
    let repo = &manifest.repo;
    let extra = |key| load_manifest_extra(dir, key).unwrap_or_default();
    let status = extra("auto_merge_result");
    let path = dir.join("auto-merge.json");
    let record = fs::read_to_string(&path)
        .ok()
        .and_then(|s| parse_json(&s).ok())
        .unwrap_or(J::Null);
    let saved_target = extra("auto_merge_target");
    let fallback = unrecorded_target(dir, manifest);
    let target = match field(&record, "target_branch") {
        "" if saved_target.is_empty() => &fallback,
        "" => &saved_target,
        branch => branch,
    };
    let target_tip = resolve(repo, &format!("refs/heads/{target}")).unwrap_or_default();
    let merged = field(&record, "merged_tip");
    let previous = field(&record, "previous_tip");
    let rollback = load_manifest_extra(dir, "rollback_ref")
        .unwrap_or_else(|| field(&record, "rollback_ref").to_string());
    let mut d = Destination {
        target_branch: target.into(),
        merged_tip: merged.into(),
        previous_tip: previous.into(),
        merged_tip_reachable: contains(repo, &target_tip, merged),
        rollback_tip: resolve(repo, &rollback),
        rollback_ref: rollback,
        ..Default::default()
    };
    let Some(p) = &run.publication else {
        return d.outcome(
            "unknown",
            "No final publication record. Check results.tsv before retrying.",
            true,
        );
    };
    if p.status == "review_required" {
        return d.outcome(
            "review_required",
            format!(
                "{} before publication. See the contract_review entries in results.tsv.",
                p.reason
            ),
            true,
        );
    }
    let reference = if p.ref_name.starts_with("refs/") {
        p.ref_name.clone()
    } else {
        format!("refs/heads/{}", p.ref_name)
    };
    d.publication_ref_tip = resolve(repo, &reference);
    d.publication_reachable = d
        .publication_ref_tip
        .as_ref()
        .and_then(|tip| contains(repo, tip, &p.tip));
    d.reachable = contains(repo, &target_tip, &p.tip);
    let on_target = d.reachable == Some(true);
    let pre_publish = format!(
        "refs/swarm/pre-publish/{}",
        crate::publish::sanitize_ref_slug(&crate::publish::run_ref_id(dir))
    );
    if resolve(repo, &pre_publish).is_some_and(|saved| saved != p.tip) {
        d.pre_publish_ref = Some(pre_publish.clone());
    }
    // `swarm rollback` moved the branch back and saved the tip it left. The
    // run's work is then on no branch (auto-merge deleted its own), so say
    // where it is instead of pointing at records that no longer match Git.
    if !on_target && matches!(p.status.as_str(), "published" | "noop") {
        let undone = if path.exists() && d.merged_tip_reachable == Some(false) {
            pre_rollback_ref(repo, &d.rollback_ref, merged).map(|saved| (saved, merged, target))
        } else if !path.exists() && status == "post_merge_failed" {
            // A failed hook leaves no success record. The rollback still
            // saved the merged tip, which must contain the published work.
            pre_rollback_ref(repo, &d.rollback_ref, &p.tip)
                .map(|saved| (saved, p.tip.as_str(), target))
        } else if !path.exists() && d.publication_reachable != Some(true) {
            pre_rollback_ref(repo, &pre_publish, &p.tip).map(|saved| {
                let branch = p.ref_name.trim_start_matches("refs/heads/");
                (saved, p.tip.as_str(), branch)
            })
        } else {
            None
        };
        if let Some((saved, tip, branch)) = undone {
            let message = format!(
                "Rolled back: swarm rollback undid this run on local {branch}. The previous tip {}, with the run's work, is saved at {saved}.",
                short(tip)
            );
            d.pre_rollback_ref = Some(saved);
            return d.outcome("rolled_back", message, false);
        }
    }
    let location = if on_target {
        format!("Published tip is on local {target}.")
    } else {
        format!("Check local {target} and {}.", p.ref_name)
    };
    if p.status == "conflict" {
        // Verified is not delivered: the work never reached its branch.
        let kept = if p.ref_name.is_empty() {
            "The verified work is only in the run's object store.".to_owned()
        } else {
            format!(
                "The verified work is kept at {} ({}) and is not on {}.",
                p.ref_name,
                short(&p.tip),
                manifest.branch
            )
        };
        return d.outcome(
            "conflict",
            format!("Publication conflicted, so the run is not complete. {kept} Inspect the verified tip and target before retrying."),
            true,
        );
    }
    match extra("branch_final_check").as_str() {
        "failed" => return d.outcome(
            "final_check_failed",
            format!("Final check failed for {}. Review branch-final-check.log and regroup around the failed outcome.", short(&p.tip)),
            true,
        ),
        "checking" => return d.outcome(
            "uncertain",
            "Final check has no confirmed result. Inspect branch-final-check.log before retrying.",
            true,
        ),
        _ => {}
    }
    if p.status == "noop" && !path.exists() && status.is_empty() && d.rollback_ref.is_empty() {
        return d.outcome("noop", "No new commits published", false);
    }
    if p.status == "published"
        && p.ref_name.trim_start_matches("refs/heads/")
            != manifest.branch.trim_start_matches("refs/heads/")
    {
        return d.outcome(
            "inconsistent",
            "Manifest and publication name different branches. Inspect both records.",
            true,
        );
    }
    if path.exists() {
        let valid = !target.is_empty()
            && !field(&record, "target_branch").is_empty()
            && (saved_target.is_empty() || saved_target == target)
            && (field(&record, "rollback_ref").is_empty()
                || field(&record, "rollback_ref") == d.rollback_ref)
            && (status.is_empty() || status == "merged")
            && (extra("auto_merge_main").is_empty() || target == "main")
            && p.status == "published"
            && contains(repo, merged, &p.tip) == Some(true)
            && contains(repo, merged, previous) == Some(true);
        if !valid || d.merged_tip_reachable != Some(true) {
            let reason = format!(
                "Merge record could not be confirmed. {location} Inspect auto-merge.json and Git."
            );
            return d.outcome("inconsistent", reason, true);
        }
        let mut message = format!("Merged into local {target} at {}", short(merged));
        if !d.rollback_ref.is_empty() && d.rollback_tip.as_deref() != Some(previous) {
            message.push_str(". Rollback ref is missing or changed.");
            return d.outcome("merged", message, true);
        }
        return d.outcome("merged", message, false);
    }
    if status == "acceptance_failed" {
        return d.outcome(
            "final_check_failed",
            format!("A landed task's acceptance check failed on the combined commit before merge. {location} Review the merge-accept logs."),
            true,
        );
    }
    if status == "final_check_failed" {
        return d.outcome(
            "final_check_failed",
            format!("Final check failed before merge. {location} Review final-check.log."),
            true,
        );
    }
    if status == "merge_test_failed" {
        return d.outcome(
            "merge_test_failed",
            format!("Tests failed on the commit about to be merged, so nothing was merged. {location} Review merge-test.log."),
            true,
        );
    }
    if status == "post_merge_failed"
        || !d.rollback_ref.is_empty()
        || dir.join("post-merge.log").exists()
    {
        let label = if status == "post_merge_failed" {
            "Post-merge hook failed. The merge was kept."
        } else {
            "Merge record incomplete."
        };
        return d.outcome(
            "uncertain",
            format!(
                "{label} {location} Check the rollback ref and post-merge.log before retrying."
            ),
            true,
        );
    }
    if status == "already_present" && on_target {
        return d.outcome(
            "already_present",
            format!("Already on local {target} at {}", short(&p.tip)),
            false,
        );
    }
    if !status.is_empty() || dir.join("final-check.log").exists() {
        return d.outcome(
            "uncertain",
            format!(
                "Merge attempt has no confirmed result. {location} Check final-check.log and Git."
            ),
            true,
        );
    }
    if p.status == "staged" && d.publication_reachable == Some(true) {
        return d.outcome(
            "staged",
            format!("Staged at {} ({})", p.ref_name, short(&p.tip)),
            false,
        );
    }
    if oid(&p.tip) && p.tip == manifest.base && !run.rows.values().any(|r| r.outcome == "accepted")
    {
        return d.outcome("noop", "No new commits published", false);
    }
    if on_target {
        // A run that published straight to this branch saved its old tip.
        let saved = match &d.pre_publish_ref {
            Some(saved) if p.ref_name.trim_start_matches("refs/heads/") == target => {
                format!(" The tip before the run is saved at {saved}.")
            }
            _ => {
                d.pre_publish_ref = None;
                String::new()
            }
        };
        return d.outcome(
            "reachable",
            format!(
                "Published tip {} is on local {target}. No automatic merge record.{saved}",
                short(&p.tip)
            ),
            false,
        );
    }
    if d.publication_reachable == Some(true) {
        return d.outcome(
            "branch_only",
            format!(
                "Published to {} at {}. No confirmed merge into local {target}.",
                p.ref_name,
                short(&p.tip)
            ),
            false,
        );
    }
    d.outcome(
        "uncertain",
        format!("Cannot locate the recorded publication. {location}"),
        true,
    )
}

/// v0.3 semantic concurrency and mutation counters read from `summary.json`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SemanticMetrics {
    pub ssi_hazards: usize,
    pub monotone_landings: usize,
    pub structural_merges: usize,
    pub mutants_killed: usize,
    pub mutants_survived: usize,
}

impl SemanticMetrics {
    pub fn has_concurrency(&self) -> bool {
        self.ssi_hazards > 0 || self.monotone_landings > 0 || self.structural_merges > 0
    }

    pub(crate) fn json(&self) -> J {
        obj([
            ("ssi_hazards", J::Num(self.ssi_hazards as f64)),
            ("monotone_landings", J::Num(self.monotone_landings as f64)),
            ("structural_merges", J::Num(self.structural_merges as f64)),
            ("mutants_killed", J::Num(self.mutants_killed as f64)),
            ("mutants_survived", J::Num(self.mutants_survived as f64)),
        ])
    }
}

pub(crate) fn semantic_metrics_from_summary(
    summary: &J,
    proof: Option<&MutationReport>,
) -> SemanticMetrics {
    let metric = |key: &str| {
        summary
            .get(key)
            .and_then(J::as_u64)
            .and_then(|v| usize::try_from(v).ok())
            .unwrap_or(0)
    };
    let mut metrics = SemanticMetrics {
        ssi_hazards: metric("ssi_hazards"),
        monotone_landings: metric("monotone_landings"),
        structural_merges: metric("structural_merges"),
        mutants_killed: metric("mutants_killed"),
        mutants_survived: metric("mutants_survived"),
    };
    if let Some(report) = proof {
        metrics.mutants_killed = metrics.mutants_killed.max(report.killed);
        metrics.mutants_survived = metrics.mutants_survived.max(report.survived);
    }
    metrics
}

pub(crate) fn load_semantic_metrics(dir: &Path, proof: Option<&MutationReport>) -> SemanticMetrics {
    let summary = verdict::read_summary(dir);
    semantic_metrics_from_summary(&summary, proof)
}

pub(crate) fn mutation_proof_json(proof: Option<&MutationReport>, include_lines: bool) -> J {
    let Some(report) = proof else {
        return J::Null;
    };
    let surviving = report
        .surviving()
        .into_iter()
        .map(|outcome| {
            let s = &outcome.spec;
            if include_lines {
                obj([
                    ("file", string(&s.file)),
                    ("line", J::Num(s.line as f64)),
                    ("kind", string(s.kind.as_str())),
                    ("before", string(&s.before)),
                    ("after", string(&s.after)),
                    ("original_line", string(&s.original_line)),
                    ("mutated_line", string(&s.mutated_line)),
                ])
            } else {
                obj([
                    ("file", string(&s.file)),
                    ("line", J::Num(s.line as f64)),
                    ("kind", string(s.kind.as_str())),
                    ("before", string(&s.before)),
                    ("after", string(&s.after)),
                ])
            }
        })
        .collect();
    obj([
        ("kill_rate_pct", J::Num(report.kill_rate_pct as f64)),
        ("total_generated", J::Num(report.total_generated as f64)),
        ("tested", J::Num(report.tested as f64)),
        ("killed", J::Num(report.killed as f64)),
        ("survived", J::Num(report.survived as f64)),
        ("timed_out", J::Num(report.timed_out as f64)),
        ("uncompiled", J::Num(report.uncompiled as f64)),
        ("surviving", J::Arr(surviving)),
    ])
}

pub(crate) fn format_mutation_proof_line(report: &MutationReport) -> String {
    let effective = report
        .killed
        .saturating_add(report.timed_out)
        .saturating_add(report.survived);
    let mut detail = format!(
        "{}/{effective}, {} survived",
        report.killed, report.survived
    );
    if report.timed_out > 0 {
        detail.push_str(&format!(", {} timed out", report.timed_out));
    }
    if report.uncompiled > 0 {
        detail.push_str(&format!(", {} uncompiled", report.uncompiled));
    }
    format!(
        "Mutation proof · {}% killed ({detail})",
        report.kill_rate_pct
    )
}

pub(crate) fn format_semantic_metrics_line(metrics: &SemanticMetrics) -> Option<String> {
    let mut parts = Vec::new();
    if metrics.monotone_landings > 0 {
        let noun = if metrics.monotone_landings == 1 {
            "monotone landing"
        } else {
            "monotone landings"
        };
        parts.push(format!("{} {noun}", metrics.monotone_landings));
    }
    if metrics.ssi_hazards > 0 {
        let noun = if metrics.ssi_hazards == 1 {
            "SSI hazard"
        } else {
            "SSI hazards"
        };
        parts.push(format!("{} {noun}", metrics.ssi_hazards));
    }
    if metrics.structural_merges > 0 {
        let noun = if metrics.structural_merges == 1 {
            "structural merge"
        } else {
            "structural merges"
        };
        parts.push(format!("{} {noun}", metrics.structural_merges));
    }
    (!parts.is_empty()).then(|| format!("Semantic concurrency · {}", parts.join(", ")))
}

fn surviving_mutants_warning(report: &MutationReport) -> Option<String> {
    if report.survived == 0 {
        return None;
    }
    let top_sites: Vec<String> = report
        .surviving()
        .into_iter()
        .take(3)
        .map(|outcome| {
            let s = &outcome.spec;
            format!("{}:{}: {} -> {}", s.file, s.line, s.before, s.after)
        })
        .collect();
    let extra = report.survived.saturating_sub(top_sites.len());
    let sites = if top_sites.is_empty() {
        String::new()
    } else if extra > 0 {
        format!(" ({}, and {extra} more)", top_sites.join("; "))
    } else {
        format!(" ({})", top_sites.join("; "))
    };
    let noun = if report.survived == 1 {
        "mutant"
    } else {
        "mutants"
    };
    Some(format!(
        "mutation proof: {} {noun} survived ({}% kill rate){sites}",
        report.survived, report.kill_rate_pct
    ))
}

#[derive(Debug)]
pub struct RunEvidence {
    pub directory: PathBuf,
    pub handoff: Option<J>,
    pub goal_verdict: &'static str,
    /// Why the verdict is not `verified`, in the words `swarm pr` uses.
    pub verdict_reasons: Vec<String>,
    pub outcome_checks_passed: usize,
    /// Tasks that count as complete but submitted no changes and have no
    /// acceptance check, so no record shows their work was done.
    pub no_change_tasks: Vec<String>,
    /// What to run next for this run, most useful first.
    pub next_steps: Vec<String>,
    pub(crate) resume_blocker: Option<String>,
    pub branch: String,
    pub base: String,
    pub verified_tip: String,
    pub publication: Option<RunPublication>,
    pub destination: Destination,
    pub total_cost_usd: Option<f64>,
    pub completed: Vec<String>,
    pub pending: Vec<String>,
    pub concerns: Vec<String>,
    pub superseded_by: Option<PathBuf>,
    pub mutation_proof: Option<MutationReport>,
    pub semantic_metrics: SemanticMetrics,
    pub collaboration: J,
    pub(crate) outcomes: Vec<J>,
    tasks: Vec<String>,
}

impl RunEvidence {
    /// The public status shared by reporting clients. Deliberately excludes
    /// collaboration records and message bodies.
    pub(crate) fn status_json(&self) -> J {
        obj([
            ("goal_verdict", string(self.goal_verdict)),
            ("goal_verdict_reasons", strings(&self.verdict_reasons)),
            (
                "outcome_checks_passed",
                J::Num(self.outcome_checks_passed as f64),
            ),
            ("destination", self.destination.json()),
            ("next_steps", strings(&self.next_steps)),
        ])
    }
    pub fn json(&self) -> J {
        let publication = self.publication.as_ref().map_or(J::Null, |p| {
            obj([
                ("status", string(&p.status)),
                ("ref_name", string(&p.ref_name)),
                ("tip", string(&p.tip)),
                ("reason", string(&p.reason)),
            ])
        });
        let mut fields = obj([
            ("run_id", string(self.directory.display())),
            ("no_change_tasks", strings(&self.no_change_tasks)),
            ("handoff", self.handoff.clone().unwrap_or(J::Null)),
            ("branch", string(&self.branch)),
            ("base", string(&self.base)),
            ("verified_tip", string(&self.verified_tip)),
            ("publication", publication),
            (
                "total_cost_usd",
                self.total_cost_usd.map_or(J::Null, J::Num),
            ),
            ("cost_known", J::Bool(self.total_cost_usd.is_some())),
            ("completed", strings(&self.completed)),
            ("pending", strings(&self.pending)),
            ("outcomes", J::Arr(self.outcomes.clone())),
            (
                "salvaged",
                J::Num(
                    self.outcomes
                        .iter()
                        .filter(|r| field(r, "resolution") == "salvaged")
                        .count() as f64,
                ),
            ),
            ("concerns", strings(&self.concerns)),
            (
                "superseded_by",
                self.superseded_by
                    .as_ref()
                    .map_or(J::Null, |p| string(p.display())),
            ),
            (
                "mutation_proof",
                mutation_proof_json(self.mutation_proof.as_ref(), false),
            ),
            ("semantic_metrics", self.semantic_metrics.json()),
            ("collaboration", self.collaboration.clone()),
        ]);
        if let (J::Obj(out), J::Obj(status)) = (&mut fields, self.status_json()) {
            out.extend(status);
        }
        fields
    }

    /// The verdict, why it is not `verified`, and how to get one that is.
    pub(crate) fn verdict_lines(&self) -> Vec<String> {
        let mut lines = vec![format!("Goal verdict · {}", self.goal_verdict)];
        lines.extend(verdict::outcome_check_sentences(
            self.goal_verdict,
            self.outcome_checks_passed,
        ));
        if let Some(report) = &self.mutation_proof {
            lines.push(format_mutation_proof_line(report));
        }
        if let Some(semantic_line) = format_semantic_metrics_line(&self.semantic_metrics) {
            lines.push(semantic_line);
        }
        if self.goal_verdict == "verified" {
            lines.extend(
                self.verdict_reasons
                    .iter()
                    .map(|why| format!("  Warning · {why}")),
            );
            return lines;
        }
        lines.extend(
            self.verdict_reasons
                .iter()
                .map(|why| format!("  Why · {why}")),
        );
        lines.push(format!(
            "  Outcome checks passed on the final commit · {}",
            self.outcome_checks_passed
        ));
        // A goal session says what to do in its own next action.
        // Nor is a command offered for a run that was continued elsewhere or
        // whose records need a review first.
        if self.goal_verdict == "unverified"
            && self.resume_blocker.is_none()
            && self.handoff.is_none()
            && self.superseded_by.is_none()
            && self.concerns.is_empty()
            && !self.destination.needs_review
        {
            let dir = verdict::shell_quote(&self.directory.display().to_string());
            lines.push(if !self.pending.is_empty() {
                format!("  To verify · land the pending task(s) first: swarm resume {dir}")
            } else if self.destination.state == "branch_only" {
                format!(
                    "  To verify · check this commit now with: swarm resume {dir} --final-check '<command>'. For later runs, give every task file an `accept: <command>` line or pass --final-check"
                )
            } else {
                "  To verify · for later runs, give every task file an `accept: <command>` line or pass --final-check '<command>'".to_owned()
            });
        }
        lines
    }

    /// One line that counts and names the tasks nothing vouches for.
    pub(crate) fn no_change_line(&self) -> Option<String> {
        (!self.no_change_tasks.is_empty()).then(|| {
            format!(
                "{} of {} task(s) submitted no changes and have no acceptance check, so nothing shows the work was done: {}",
                self.no_change_tasks.len(),
                self.completed.len() + self.pending.len(),
                self.no_change_tasks.join(", ")
            )
        })
    }
}

/// What a reviewer runs next. Commands only for a run whose records agree
/// with Git: one that needs review gets no merge command.
fn next_steps(repo: &Path, run: &RunEvidence) -> Vec<String> {
    let quote = verdict::shell_quote;
    let dir = quote(&run.directory.display().to_string());
    let checkout = quote(&repo.display().to_string());
    let d = &run.destination;
    let mut steps = Vec::new();
    if d.needs_review || !run.concerns.is_empty() || run.superseded_by.is_some() {
        return steps;
    }
    if run.handoff.is_some() {
        // A policy session has its own handoff and stays branch-only.
        return steps;
    }
    if let Some(reason) = &run.resume_blocker {
        return vec![reason.clone()];
    }
    if !run.pending.is_empty() {
        steps.push(format!("Retry the pending task(s): swarm resume {dir}"));
    }
    let branch = run.branch.trim_start_matches("refs/heads/");
    match d.state {
        "branch_only" => {
            if let Some(saved) = &d.pre_publish_ref {
                steps.push(format!(
                    "To undo the publish with {branch} checked out: swarm rollback {checkout} {}",
                    quote(saved)
                ));
                return steps;
            }
            steps.push(format!(
                "Review the changes: git diff {}...{}",
                quote(&d.target_branch),
                quote(branch)
            ));
            steps.push(format!(
                "Merge them into the checked-out branch, keeping a rollback ref: swarm merge {checkout} {} --run {dir}",
                quote(branch)
            ));
            steps.push(format!("Or write the pull request: swarm pr {dir}"));
        }
        "merged" | "reachable" | "already_present" => {
            if oid(&run.base) && oid(&run.verified_tip) && run.base != run.verified_tip {
                steps.push(format!(
                    "Review what the run added to {}: git diff {} {}",
                    d.target_branch,
                    short(&run.base),
                    short(&run.verified_tip)
                ));
            }
            if let Some(undo) = d.undo_ref() {
                steps.push(format!(
                    "Undo it: swarm rollback {checkout} {}",
                    quote(undo)
                ));
            }
        }
        "rolled_back" => {
            if let Some(saved) = &d.pre_rollback_ref {
                steps.push(format!(
                    "Bring the work back onto the checked-out branch: git merge --ff-only {}",
                    quote(saved)
                ));
            }
        }
        "noop" => steps
            .push("The run published no commits, so there is nothing to review or merge.".into()),
        _ => {}
    }
    steps
}

#[derive(Debug)]
pub struct Inspection {
    pub repo: PathBuf,
    pub commit: String,
    pub inputs: Vec<PathBuf>,
    pub runs: Vec<RunEvidence>,
}

impl Inspection {
    /// Explicit local detail for one selected run. The regular serializers
    /// and retry siblings never include message bodies.
    pub fn private_messages(&self) -> io::Result<J> {
        let [path] = self.inputs.as_slice() else {
            return Err(io::Error::other(
                "--private-messages requires one explicit --run",
            ));
        };
        let run = self
            .runs
            .iter()
            .find(|run| &run.directory == path)
            .ok_or_else(|| io::Error::other(format!("no inspected run at {}", path.display())))?;
        if let Some(error) = collaboration::error(&run.collaboration) {
            return Err(io::Error::other(error));
        }
        collaboration::private_messages(path, run.completed.len() + run.pending.len())
    }

    pub fn json(&self) -> J {
        obj([
            ("repository", string(self.repo.display())),
            ("commit", string(&self.commit)),
            ("goal", string("run-clarity")),
            (
                "inputs",
                J::Arr(self.inputs.iter().map(|p| string(p.display())).collect()),
            ),
            (
                "runs",
                J::Arr(self.runs.iter().map(RunEvidence::json).collect()),
            ),
        ])
    }

    pub fn text(&self) -> String {
        use std::fmt::Write;
        let mut out = format!("{} at {}\n", self.repo.display(), short(&self.commit));
        if self.inputs.is_empty() {
            out.push_str("No runs selected. Supply --run <directory>.\n");
        }
        for r in &self.runs {
            let _ = writeln!(
                out,
                "\n{}\n{}",
                r.directory.display(),
                r.destination.description
            );
            for line in r.verdict_lines() {
                let _ = writeln!(out, "{line}");
            }
            for line in collaboration::lines(&r.collaboration) {
                let _ = writeln!(out, "{line}");
            }
            if let Some(h) = &r.handoff {
                let _ = writeln!(
                    out,
                    "{} · {}\nNext action · {} {}",
                    field(h, "id"),
                    field(h, "objective"),
                    field(h, "next_action"),
                    field(h, "reason")
                );
                for c in h.get("checks").and_then(J::as_arr).unwrap_or_default() {
                    let _ = writeln!(out, "  {} · {}", field(c, "name"), field(c, "status"));
                }
            }
            if let Some(p) = &r.publication {
                let _ = writeln!(
                    out,
                    "Queue {} {} {} · {}",
                    p.status,
                    p.ref_name,
                    short(&p.tip),
                    display_cost(r.total_cost_usd)
                );
            }
            let _ = writeln!(
                out,
                "{} complete · {} pending {}",
                r.completed.len(),
                r.pending.len(),
                r.pending.join(", ")
            );
            for row in &r.outcomes {
                if field(row, "resolution") == "salvaged" && !field(row, "detail").is_empty() {
                    let _ = writeln!(
                        out,
                        "  {} salvaged: {}",
                        field(row, "agent"),
                        field(row, "detail")
                    );
                }
                let _ = writeln!(
                    out,
                    "  {} {} · {}",
                    field(row, "agent"),
                    field(row, "name"),
                    field(row, "outcome")
                );
                let detail = field(row, "detail");
                if !detail.is_empty() {
                    let _ = writeln!(out, "    {detail}");
                }
            }
            if let Some(line) = r.no_change_line() {
                let _ = writeln!(out, "{line}");
            }
            if let Some(retry) = &r.superseded_by {
                let _ = writeln!(out, "Continued in {}", retry.display());
            }
            for reason in &r.concerns {
                let _ = writeln!(out, "Review required. {reason}");
            }
            if r.superseded_by.is_none() {
                for step in &r.next_steps {
                    let _ = writeln!(out, "Next step · {step}");
                }
            }
        }
        out
    }
}

use crate::run_record::saved_summary_matches;

/// Why a directory with no `run-manifest.tsv` cannot be inspected. A run
/// normally writes it after the baseline passes. Eager runs write it earlier.
fn missing_manifest(dir: &Path) -> io::Error {
    let baseline_failed = fs::read_to_string(dir.join("results.tsv")).is_ok_and(|rows| {
        rows.lines()
            .any(|line| line.starts_with("# base\t") && line.ends_with("\tstatus=false"))
    });
    io::Error::other(if baseline_failed {
        format!(
            "run-manifest.tsv is missing because the run stopped at its baseline: the test command failed on the starting commit, before any task started. Its output is in {}. There is nothing to inspect or resume; fix the tests or the test command and start a new run in a new directory",
            dir.join("base.log").display()
        )
    } else if dir.join("base.log").is_file() || dir.join("results.tsv").is_file() {
        format!(
            "run-manifest.tsv is missing: the run stopped before any task started (see {} for the baseline test output), so there is nothing to inspect or resume",
            dir.join("base.log").display()
        )
    } else {
        "run-manifest.tsv is missing: this is not a run directory. Pass the directory given to swarm run".to_owned()
    })
}

fn inspect_run(repo: &Path, dir: &Path) -> io::Result<RunEvidence> {
    if !dir.join("run-manifest.tsv").exists() {
        return Err(missing_manifest(dir));
    }
    let m = load_run_manifest(dir)?;
    if !m.repo.is_absolute() || m.repo.canonicalize().ok().as_deref() != Some(repo) {
        return Err(io::Error::other(
            "run belongs to a different checkout or the recorded checkout is missing",
        ));
    }
    let run = load_run_disposition(dir)?;
    let mut concerns = Vec::new();
    let destination = destination(dir, &m, &run);
    if !saved_summary_matches(dir, &m, &run) {
        concerns.push("summary.json disagrees with the final run records or is malformed.".into());
    }
    let base = if m.base.is_empty() {
        run.base.clone()
    } else {
        m.base.clone()
    };
    if !oid(&base) || (!run.base.is_empty() && run.base != base) {
        concerns.push("Check the starting commit in run-manifest.tsv and results.tsv.".into());
    }
    let verified_tip = if run.verified_tip.is_empty() {
        run.publication
            .as_ref()
            .map(|p| p.tip.clone())
            .unwrap_or_default()
    } else {
        run.verified_tip.clone()
    };
    let objects = dir.join("objects.git");
    let verified = |sha: &str| {
        contains(repo, &verified_tip, sha).or_else(|| contains(&objects, &verified_tip, sha))
            == Some(true)
    };
    if !verified(&base) {
        concerns.push("The starting commit is missing from the verified history.".into());
    }
    if !verified(&verified_tip)
        || run.publication.as_ref().is_some_and(|p| {
            matches!(p.status.as_str(), "staged" | "published") && p.tip != verified_tip
        })
    {
        concerns.push("The verified tip is missing or differs from the published commit.".into());
    }
    let mut completed = Vec::new();
    let mut pending = Vec::new();
    let mut outcomes = Vec::new();
    let mut no_change_tasks = Vec::new();
    let tasks = load_resume_tasks(dir, &m)?;
    if oid(&base) {
        // Tasks beyond the manifest were spawned by a worker and carry no
        // trusted acceptance command.
        let checks = crate::run_record::tasks_with_acceptance(dir).unwrap_or_default();
        for (index, done) in tasks.completed.iter().enumerate() {
            let agent = format!("agent-{}", index + 1);
            let rescue = format!("{agent}-rescue");
            if !run.rows.contains_key(&agent) && !run.rows.contains_key(&rescue) {
                concerns.push(format!("Missing final decision for {agent}."));
            }
            if *done {
                completed.push(agent);
            } else {
                pending.push(agent);
            }
        }
        if tasks.completed.is_empty() {
            concerns.push("No task slots in the saved manifest.".into());
        }
        for row in run.rows.values() {
            if row.outcome.is_empty() {
                concerns.push(format!("Missing outcome for {}.", row.agent));
            }
            if matches!(row.outcome.as_str(), "accepted" | "verified") && !verified(&row.commit) {
                concerns.push(format!("Cannot confirm {} on the verified tip.", row.agent));
            }
            let slot = row.agent.trim_end_matches("-rescue");
            if !completed.iter().chain(&pending).any(|id| id == slot) {
                concerns.push(format!("No task slot for {}.", row.agent));
            }
            let name = slot
                .strip_prefix("agent-")
                .and_then(|n| n.parse::<usize>().ok())
                .and_then(|i| i.checked_sub(1))
                .and_then(|i| tasks.names.get(i))
                .map_or("", String::as_str);
            let index = slot
                .strip_prefix("agent-")
                .and_then(|n| n.parse::<usize>().ok())
                .and_then(|i| i.checked_sub(1));
            let has_check = index
                .and_then(|i| checks.get(i))
                .is_some_and(|(_, has_check)| *has_check);
            if row.outcome == "no_changes" && !has_check && completed.iter().any(|id| id == slot) {
                no_change_tasks.push(if name.is_empty() {
                    slot.to_owned()
                } else {
                    format!("{slot} ({name})")
                });
            }
            outcomes.push(obj([
                ("name", string(name)),
                ("agent", string(&row.agent)),
                ("outcome", string(&row.outcome)),
                ("detail", string(&row.detail)),
                ("resolution", string(&row.resolution)),
                ("commit", string(&row.commit)),
            ]));
        }
    }
    let costs = RunCosts::read(dir, &run)?;
    let handoff = crate::goal_session::handoff(dir);
    let summary = verdict::read_summary(dir);
    let collaboration = collaboration::Records {
        dir,
        manifest: &m,
        tasks: &tasks,
        run: &run,
        summary: &summary,
        reported_cost: costs.total,
    }
    .project();
    let mut verdict = verdict::verdict_from_summary(dir, handoff.as_ref(), &run, &summary);
    if let Some(error) = collaboration::error(&collaboration) {
        concerns.push(error.to_owned());
        verdict.verdict = "unverified";
        verdict.outcome_checks = 0;
        verdict
            .reasons
            .push("The collaboration history could not be validated.".into());
    }
    let mutation_proof = load_proof_certificate(dir);
    let semantic_metrics = load_semantic_metrics(dir, mutation_proof.as_ref());
    let mut verdict_reasons = verdict.reasons;
    if let Some(warning) = mutation_proof.as_ref().and_then(surviving_mutants_warning) {
        verdict_reasons.push(warning);
    }
    Ok(RunEvidence {
        directory: dir.to_path_buf(),
        goal_verdict: verdict.verdict,
        verdict_reasons,
        outcome_checks_passed: verdict.outcome_checks,
        no_change_tasks,
        next_steps: Vec::new(),
        resume_blocker: crate::lifecycle::check_resume_compatibility(dir)
            .err()
            .map(|error| error.to_string()),
        handoff,
        branch: m.branch,
        base,
        verified_tip,
        publication: run.publication,
        destination,
        total_cost_usd: costs.total,
        completed,
        pending,
        concerns,
        superseded_by: None,
        mutation_proof,
        semantic_metrics,
        collaboration,
        outcomes,
        tasks: m.tasks,
    })
}

pub use crate::repository::checkout;

/// Whether `path` is inside a Git checkout whose current branch has no
/// commit yet: `git init` and nothing more.
fn has_no_commits(path: &Path) -> bool {
    read_git(path, &["rev-parse", "--show-toplevel"]).is_ok()
        && git_command(path)
            .args(["rev-parse", "--verify", "--quiet", "HEAD^{commit}"])
            .output()
            .is_ok_and(|out| !out.status.success())
        && read_git(path, &["symbolic-ref", "--quiet", "HEAD"]).is_ok()
}

/// Only selected directories and their explicitly linked retry siblings.
/// Keep old attempts visible, but let only the latest one drive recovery.
pub fn inspect(path: &Path, paths: &[PathBuf]) -> io::Result<Inspection> {
    let (repo, commit) = checkout(path).map_err(|error| {
        if has_no_commits(path) {
            return io::Error::other(format!(
                "repository {} has no commits yet; a run starts from the committed HEAD, so make an initial commit first",
                path.display()
            ));
        }
        // A run directory is the usual wrong argument here.
        let hint = if path.join("results.tsv").is_file() || path.join("run-manifest.tsv").is_file()
        {
            format!(
                ": it is a run directory. Pass the repository first and the run with --run {}",
                path.display()
            )
        } else {
            String::new()
        };
        io::Error::other(format!(
            "{} is not a Git repository checkout{hint} ({error})",
            path.display()
        ))
    })?;
    let inputs = paths
        .iter()
        .map(|p| {
            crate::goal_session::resolve(p)
                .canonicalize()
                .map_err(|e| io::Error::other(format!("{}: {e}", p.display())))
        })
        .collect::<io::Result<BTreeSet<_>>>()?
        .into_iter()
        .collect::<Vec<_>>();
    let mut remaining: BTreeSet<_> = inputs.iter().cloned().collect();
    let mut runs = Vec::new();
    while let Some(dir) = remaining.pop_first() {
        let mut run = inspect_run(&repo, &dir)
            .map_err(|e| io::Error::other(format!("{}: {e}", dir.display())))?;
        if !run.pending.is_empty() {
            let retry = PathBuf::from(format!("{}-resume", dir.display()));
            if retry.try_exists()? && !retry.is_symlink() {
                let linked = load_manifest_extra(&retry, "resumed_from")
                    .as_deref()
                    .map(Path::new)
                    == Some(&dir)
                    && load_run_manifest(&retry).is_ok_and(|m| {
                        m.branch == format!("{}-resume", run.branch)
                            && m.repo.canonicalize().as_ref().ok() == Some(&repo)
                            && m.tasks == run.tasks
                            && m.base == run.verified_tip
                    });
                let carried = load_manifest_extra(&retry, "completed_tasks").unwrap_or_default();
                let matches_completed = carried
                    .split(',')
                    .filter(|s| !s.is_empty())
                    .collect::<BTreeSet<_>>()
                    == run
                        .completed
                        .iter()
                        .map(String::as_str)
                        .collect::<BTreeSet<_>>();
                if linked
                    && matches_completed
                    && run.concerns.is_empty()
                    && !run.destination.needs_review
                {
                    remaining.insert(retry.clone());
                    run.superseded_by = Some(retry);
                } else {
                    run.concerns.push(format!(
                        "Verify the conflicting retry directory {} before resuming.",
                        retry.display()
                    ));
                }
            }
        }
        // The retry directory may have added a concern or taken the run over.
        run.next_steps = next_steps(&repo, &run);
        runs.push(run);
    }
    if checkout(&repo)?.1 != commit {
        return Err(io::Error::other(
            "checkout changed during inspection, inspect again",
        ));
    }
    Ok(Inspection {
        repo,
        commit,
        inputs,
        runs,
    })
}

/// Project the explicitly selected run, including retry-sibling safeguards.
pub(crate) fn public_run_status(repo: &Path, dir: &Path) -> Option<J> {
    let inspection = inspect(repo, &[dir.to_path_buf()]).ok()?;
    let selected = inspection.inputs.first()?;
    inspection
        .runs
        .iter()
        .find(|run| &run.directory == selected)
        .map(RunEvidence::status_json)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::run_record::{save_manifest_extra, save_run_manifest};
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Lab(PathBuf);

    impl Lab {
        /// A repository on `branch` with a run that published one commit to
        /// `swarm/x` and attempted no merge.
        fn new(branch: &str) -> (Self, RunManifest, RunDisposition) {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let root = std::env::temp_dir().join(format!(
                "swarm-inspection-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(root.join("repo")).unwrap();
            fs::create_dir_all(root.join("run")).unwrap();
            let lab = Self(root.canonicalize().unwrap());
            lab.git(&["init", "-q", "-b", branch]);
            lab.git(&["commit", "-q", "--allow-empty", "-m", "base"]);
            let base = lab.git(&["rev-parse", "HEAD"]);
            lab.git(&["switch", "-q", "-c", "swarm/x"]);
            lab.git(&["commit", "-q", "--allow-empty", "-m", "work"]);
            let tip = lab.git(&["rev-parse", "HEAD"]);
            lab.git(&["switch", "-q", branch]);
            let manifest = RunManifest {
                repo: lab.0.join("repo"),
                branch: "swarm/x".into(),
                base,
                test: "true".into(),
                runner: vec!["sh".into()],
                tasks: vec!["task.md".into()],
            };
            save_run_manifest(&lab.run(), &manifest).unwrap();
            let run = RunDisposition {
                publication: Some(RunPublication {
                    status: "published".into(),
                    ref_name: "swarm/x".into(),
                    tip,
                    reason: String::new(),
                }),
                ..RunDisposition::default()
            };
            (lab, manifest, run)
        }

        fn run(&self) -> PathBuf {
            self.0.join("run")
        }

        fn git(&self, args: &[&str]) -> String {
            let output = git_command(&self.0.join("repo"))
                .args([
                    "-c",
                    "user.name=Test",
                    "-c",
                    "user.email=test@localhost",
                    "-c",
                    "commit.gpgsign=false",
                ])
                .args(args)
                .output()
                .unwrap();
            assert!(output.status.success(), "git {args:?}: {output:?}");
            String::from_utf8_lossy(&output.stdout).trim().to_owned()
        }
    }

    impl Drop for Lab {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_failed_test_rerun_before_merge_names_its_own_log() {
        let (lab, manifest, run) = Lab::new("main");
        save_manifest_extra(&lab.run(), "auto_merge_result", "merge_test_failed").unwrap();
        fs::write(lab.run().join("merge-test.log"), "").unwrap();
        let found = destination(&lab.run(), &manifest, &run);
        assert_eq!(found.state, "merge_test_failed", "{found:?}");
        assert!(found.description.contains("merge-test.log"), "{found:?}");
        assert!(!found.description.contains("final-check.log"), "{found:?}");
    }

    #[test]
    fn a_manual_merge_is_seen_in_a_repository_without_a_main_branch() {
        let (lab, manifest, run) = Lab::new("trunk");
        let before = destination(&lab.run(), &manifest, &run);
        assert_eq!(before.state, "branch_only", "{before:?}");
        assert_eq!(before.target_branch, "trunk");
        assert!(
            before.description.contains("into local trunk"),
            "{before:?}"
        );

        lab.git(&["merge", "-q", "--ff-only", "swarm/x"]);
        let after = destination(&lab.run(), &manifest, &run);
        assert_eq!(after.state, "reachable", "{after:?}");
        assert_eq!(after.reachable, Some(true));
        assert!(after.description.contains("on local trunk"), "{after:?}");
    }

    #[test]
    fn the_branch_saved_at_run_start_is_the_target_whatever_is_checked_out() {
        let (lab, manifest, run) = Lab::new("trunk");
        save_manifest_extra(&lab.run(), "start_branch", "trunk").unwrap();
        for checked_out in ["swarm/x", "other"] {
            lab.git(&["switch", "-q", "-C", checked_out, "swarm/x"]);
            let d = destination(&lab.run(), &manifest, &run);
            assert_eq!(d.target_branch, "trunk", "{checked_out}");
            assert_eq!(d.state, "branch_only", "{checked_out}: {d:?}");
        }
        // The run's own branch is never its target, and neither is a saved
        // branch that no longer exists.
        for saved in ["swarm/x", "gone"] {
            save_manifest_extra(&lab.run(), "start_branch", saved).unwrap();
            lab.git(&["switch", "-q", "trunk"]);
            let d = destination(&lab.run(), &manifest, &run);
            assert_eq!(d.target_branch, "trunk", "{saved}");
        }
    }

    #[test]
    fn a_run_that_saved_no_branch_still_targets_main_where_main_exists() {
        let (lab, manifest, run) = Lab::new("main");
        lab.git(&["switch", "-q", "-c", "feature"]);
        let d = destination(&lab.run(), &manifest, &run);
        assert_eq!(d.target_branch, "main");
        assert_eq!(d.state, "branch_only", "{d:?}");
    }

    fn write_verified_run(lab: &Lab, manifest: &RunManifest, tip: &str, summary_extra: &str) {
        fs::write(
            lab.run().join("results.tsv"),
            format!(
                "agent\toutcome\tcheckout_s\tagent_s\tqueue_s\tmerge_s\ttest_s\tcommit\tresolution\trepair_s\n\
                 agent-1\taccepted\t0.1\t1.0\t0.0\t0.1\t0.2\t{tip}\t-\t0.0\n\
                 # published\tswarm/x\t{tip}\tverified_tip={tip}\n"
            ),
        )
        .unwrap();
        fs::write(
            lab.run().join("summary.json"),
            format!(
                "{{\"branch\":\"{}\",\"tip\":\"{tip}\",\"verified_tip\":\"{tip}\"{summary_extra}}}\n",
                manifest.branch
            ),
        )
        .unwrap();
        save_manifest_extra(&lab.run(), "branch_final_check", "passed").unwrap();
        fs::write(lab.run().join("branch-final-check.log"), "ok\n").unwrap();
    }

    fn sample_outcome(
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
                original_line: format!("if x {before} 0 {{ return true; }}"),
                mutated_line: format!("if x {after} 0 {{ return true; }}"),
                priority: kind.priority(),
            },
            status,
            elapsed_ms: 12,
            killing_tests: if status == crate::mutation::MutantStatus::Killed {
                vec!["tests::boundary".to_owned()]
            } else {
                Vec::new()
            },
            detail: String::new(),
        }
    }

    #[test]
    fn inspection_without_mutation_proof_keeps_verdict_and_json_null() {
        let (lab, manifest, run) = Lab::new("main");
        let tip = run.publication.as_ref().unwrap().tip.clone();
        write_verified_run(&lab, &manifest, &tip, "");

        let inspected = inspect(&lab.0.join("repo"), &[lab.run()]).unwrap();
        assert_eq!(inspected.runs.len(), 1);
        let ev = &inspected.runs[0];
        assert_eq!(ev.goal_verdict, "verified");
        assert!(ev.verdict_reasons.is_empty(), "{:?}", ev.verdict_reasons);
        assert!(ev.mutation_proof.is_none());
        assert_eq!(ev.semantic_metrics, SemanticMetrics::default());

        let json = ev.json();
        assert_eq!(json.get("mutation_proof"), Some(&J::Null));
        let sem = json.get("semantic_metrics").unwrap();
        assert_eq!(sem.get("ssi_hazards").and_then(J::as_u64), Some(0));
        assert_eq!(sem.get("monotone_landings").and_then(J::as_u64), Some(0));
        assert_eq!(sem.get("structural_merges").and_then(J::as_u64), Some(0));

        let text = inspected.text();
        assert!(!text.contains("Mutation proof"), "{text}");
        assert!(!text.contains("Semantic concurrency"), "{text}");
    }

    #[test]
    fn inspection_with_clean_mutation_proof_prints_proof_and_semantic_summary() {
        use crate::mutation::{save_proof_certificate, MutantKind, MutantStatus, MutationReport};

        let (lab, manifest, run) = Lab::new("main");
        let tip = run.publication.as_ref().unwrap().tip.clone();
        write_verified_run(
            &lab,
            &manifest,
            &tip,
            ",\"ssi_hazards\":1,\"monotone_landings\":2,\"structural_merges\":1,\"mutants_killed\":3,\"mutants_survived\":0",
        );
        let report = MutationReport::from_outcomes(
            manifest.base.clone(),
            tip.clone(),
            4,
            vec![
                sample_outcome(
                    "m1",
                    "src/lib.rs",
                    10,
                    MutantKind::BoundaryFlip,
                    "<",
                    "<=",
                    MutantStatus::Killed,
                ),
                sample_outcome(
                    "m2",
                    "src/lib.rs",
                    20,
                    MutantKind::EqualityFlip,
                    "==",
                    "!=",
                    MutantStatus::Killed,
                ),
                sample_outcome(
                    "m3",
                    "src/lib.rs",
                    30,
                    MutantKind::LogicalFlip,
                    "&&",
                    "||",
                    MutantStatus::Killed,
                ),
                sample_outcome(
                    "m4",
                    "src/lib.rs",
                    40,
                    MutantKind::ArithmeticFlip,
                    "+",
                    "-",
                    MutantStatus::Uncompiled,
                ),
            ],
        );
        save_proof_certificate(&lab.run(), &report).unwrap();

        let inspected = inspect(&lab.0.join("repo"), &[lab.run()]).unwrap();
        let ev = &inspected.runs[0];
        assert_eq!(ev.goal_verdict, "verified");
        assert!(ev.verdict_reasons.is_empty(), "{:?}", ev.verdict_reasons);

        let text = inspected.text();
        assert!(
            text.contains("Mutation proof · 100% killed (3/3, 0 survived, 1 uncompiled)"),
            "{text}"
        );
        assert!(
            text.contains(
                "Semantic concurrency · 2 monotone landings, 1 SSI hazard, 1 structural merge"
            ),
            "{text}"
        );

        let json = ev.json();
        let proof = json.get("mutation_proof").unwrap();
        assert_eq!(proof.get("kill_rate_pct").and_then(J::as_u64), Some(100));
        assert_eq!(proof.get("total_generated").and_then(J::as_u64), Some(4));
        assert_eq!(proof.get("tested").and_then(J::as_u64), Some(4));
        assert_eq!(proof.get("killed").and_then(J::as_u64), Some(3));
        assert_eq!(proof.get("survived").and_then(J::as_u64), Some(0));
        assert_eq!(proof.get("uncompiled").and_then(J::as_u64), Some(1));
        assert_eq!(
            proof.get("surviving").and_then(J::as_arr).map(<[_]>::len),
            Some(0)
        );
        let sem = json.get("semantic_metrics").unwrap();
        assert_eq!(sem.get("ssi_hazards").and_then(J::as_u64), Some(1));
        assert_eq!(sem.get("monotone_landings").and_then(J::as_u64), Some(2));
        assert_eq!(sem.get("structural_merges").and_then(J::as_u64), Some(1));
    }

    #[test]
    fn inspection_with_surviving_mutants_warns_in_verdict_reasons_and_text() {
        use crate::mutation::{save_proof_certificate, MutantKind, MutantStatus, MutationReport};

        let (lab, manifest, run) = Lab::new("main");
        let tip = run.publication.as_ref().unwrap().tip.clone();
        write_verified_run(&lab, &manifest, &tip, "");
        let report = MutationReport::from_outcomes(
            manifest.base.clone(),
            tip.clone(),
            4,
            vec![
                sample_outcome(
                    "m1",
                    "src/calc.rs",
                    10,
                    MutantKind::EqualityFlip,
                    "==",
                    "!=",
                    MutantStatus::Killed,
                ),
                sample_outcome(
                    "m2",
                    "src/calc.rs",
                    15,
                    MutantKind::LogicalFlip,
                    "&&",
                    "||",
                    MutantStatus::Killed,
                ),
                sample_outcome(
                    "m3",
                    "src/calc.rs",
                    20,
                    MutantKind::ArithmeticFlip,
                    "+",
                    "-",
                    MutantStatus::Killed,
                ),
                sample_outcome(
                    "m4",
                    "src/calc.rs",
                    42,
                    MutantKind::BoundaryFlip,
                    "<",
                    "<=",
                    MutantStatus::Survived,
                ),
            ],
        );
        save_proof_certificate(&lab.run(), &report).unwrap();

        let inspected = inspect(&lab.0.join("repo"), &[lab.run()]).unwrap();
        let ev = &inspected.runs[0];
        assert_eq!(ev.goal_verdict, "verified");
        assert_eq!(ev.verdict_reasons.len(), 1, "{:?}", ev.verdict_reasons);
        let warning = &ev.verdict_reasons[0];
        assert!(warning.contains("1 mutant survived"), "{warning}");
        assert!(warning.contains("75%"), "{warning}");
        assert!(warning.contains("src/calc.rs:42: < -> <="), "{warning}");

        let text = inspected.text();
        assert!(
            text.contains("Mutation proof · 75% killed (3/4, 1 survived)"),
            "{text}"
        );
        assert!(text.contains("src/calc.rs:42: < -> <="), "{text}");

        let json = ev.json();
        let surviving = json
            .get("mutation_proof")
            .and_then(|p| p.get("surviving"))
            .and_then(J::as_arr)
            .unwrap();
        assert_eq!(surviving.len(), 1);
        assert_eq!(field(&surviving[0], "file"), "src/calc.rs");
        assert_eq!(surviving[0].get("line").and_then(J::as_u64), Some(42));
        assert_eq!(field(&surviving[0], "kind"), "boundary_flip");
        assert_eq!(field(&surviving[0], "before"), "<");
        assert_eq!(field(&surviving[0], "after"), "<=");
    }

    #[test]
    fn salvage_and_repair_visibility_in_inspection() {
        let (lab, manifest, run) = Lab::new("main");
        let tip = run.publication.as_ref().unwrap().tip.clone();
        write_verified_run(&lab, &manifest, &tip, "");
        let results = format!(
            "agent\toutcome\tcheckout_s\tagent_s\tqueue_s\tmerge_s\ttest_s\tcommit\tresolution\trepair_s\n\
             # base\t{}\ttest_s=0.100\tstatus=true\n\
             agent-1\taccepted\t0.100\t1.000\t0.000\t0.050\t0.200\t{tip}\tsalvaged\t0.000\n\
             # task_final\tagent-1\taccepted\t{tip}\tsalvaged 1/2 components; dropped: b.txt\n\
             # published\trefs/heads/{}\t{tip}\tlanded=1\tsubmitted=1\tverified_tip={tip}\n",
            manifest.base, manifest.branch
        );
        fs::write(lab.run().join("results.tsv"), results).unwrap();

        let inspected = inspect(&lab.0.join("repo"), &[lab.run()]).unwrap();
        let ev = &inspected.runs[0];
        let json = ev.json();
        assert_eq!(json.get("salvaged").and_then(J::as_u64), Some(1));
        let row = &json.get("outcomes").and_then(J::as_arr).unwrap()[0];
        assert_eq!(field(row, "resolution"), "salvaged");
        assert!(field(row, "detail").contains("dropped: b.txt"));

        let text = inspected.text();
        assert!(
            text.contains("agent-1 salvaged: salvaged 1/2 components; dropped: b.txt"),
            "{text}"
        );
    }
}
