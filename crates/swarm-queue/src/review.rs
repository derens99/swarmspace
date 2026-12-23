//! Deterministic, local review for the run-clarity goal. A choice is data only.
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::{self, Write as _};
use std::path::{Component, Path, PathBuf};

use crate::config::{expand_swarm_path, repo_id_for};
use crate::inspection::{checkout, field, obj, string, strings, Inspection, RunEvidence};
use crate::json::{parse_json, JsonVal as J};
use crate::sha256::sha256_hex;
use crate::util::{now_unix, sh_quote};

pub const GOAL: &str = "run-clarity";

#[derive(Ord, PartialOrd, PartialEq, Eq, Clone, Copy)]
enum Priority {
    Risk,
    Recovery,
    Blocker,
    Repeated,
    Friction,
}
impl Priority {
    fn label(self) -> &'static str {
        match self {
            Self::Risk => "risk to existing work",
            Self::Recovery => "unfinished work",
            Self::Blocker => "blocker",
            Self::Repeated => "repeated manual work",
            Self::Friction => "isolated friction",
        }
    }
}

#[derive(Clone)]
struct Finding {
    rule: String,
    target: String,
    priority: Priority,
    title: String,
    sources: BTreeSet<String>,
    evidence: BTreeSet<String>,
    improvement: String,
    paths: Vec<String>,
    check: String,
    stop: String,
}

fn run_finding(r: &RunEvidence) -> Option<Finding> {
    let dir = r.directory.display().to_string();
    let target = dir.clone();
    let mut sources = BTreeSet::from([
        format!("{dir}/results.tsv"),
        format!("{dir}/run-manifest.tsv"),
    ]);
    let mut evidence = BTreeSet::from([r.destination.description.clone()]);
    evidence.extend(r.concerns.iter().cloned());
    if let Some(h) = &r.handoff {
        let action = field(h, "next_action");
        if action != "review_branch" {
            let reason = field(h, "reason");
            if !reason.is_empty() {
                evidence.insert(reason.to_owned());
            }
            for key in ["pending", "checks"] {
                for entry in h.get(key).and_then(J::as_arr).unwrap_or_default() {
                    if let Some(task) = entry.as_str() {
                        evidence.insert(format!("Pending {task}"));
                    } else {
                        evidence.insert(format!(
                            "{} · {}",
                            field(entry, "name"),
                            field(entry, "status")
                        ));
                    }
                }
            }
            let check = match action {
                "wait" => "Wait for the current coordinator to finish.".to_owned(),
                "resume_pending" | "verify" | "repair" =>
                    format!("Continue with swarm resume {}", field(h, "id")),
                _ => "Review the saved evidence and resolve the stop reason before starting new work.".to_owned(),
            };
            return Some(Finding {
                rule: "goal-session".into(),
                target,
                priority: Priority::Recovery,
                title: format!("Goal {} · {action}", r.goal_verdict),
                sources,
                evidence,
                improvement: "Continue only the work authorized for this candidate.".into(),
                paths: vec!["results.tsv".into(), "run-manifest.tsv".into()],
                check,
                stop: "Keep the branch separate until the required checks pass.".into(),
            });
        }
    }
    if r.destination.needs_review || !r.concerns.is_empty() {
        sources.insert(format!("Git refs in the checkout for {}", r.branch));
        let mut paths = vec!["results.tsv".into(), "run-manifest.tsv".into()];
        for name in [
            "auto-merge.json",
            "summary.json",
            "post-merge.log",
            "final-check.log",
            "branch-final-check.log",
        ] {
            if r.directory.join(name).is_file() {
                sources.insert(format!("{dir}/{name}"));
                paths.push(name.into());
            }
        }
        if r.destination.state == "final_check_failed"
            && r.directory.join("branch-final-check.log").is_file()
        {
            return Some(Finding {
                rule: "verify-outcome".into(),
                target,
                priority: Priority::Risk,
                title: "Regroup around the failed combined check".into(),
                sources,
                evidence,
                improvement: "Preserve landed work and isolate the outcome the individual checks missed.".into(),
                paths,
                check: format!("Compare branch-final-check.log at {} with baseline {}. Reproduce the failure and give one follow-up task the failing check and the checks that must stay green.", r.verified_tip, r.base),
                stop: "Stop automatic retries. Keep the candidate separate until the combined check passes.".into(),
            });
        }
        let title = match r.destination.state {
            "final_check_failed" => "Inspect the failed final check",
            "conflict" => "Reconcile the publication conflict",
            _ => "Verify the run outcome before retrying",
        };
        let check = format!(
            "Compare the publication and verified tip {} with local {} and the run records.",
            r.verified_tip, r.destination.target_branch
        );
        return Some(Finding {
            rule: "verify-outcome".into(),
            target,
            priority: Priority::Risk,
            title: title.into(),
            sources,
            evidence,
            improvement: "Avoid repeating completed work or losing a verified commit.".into(),
            paths,
            check,
            stop: "Wait until the records and Git agree before retrying or merging.".into(),
        });
    }
    if !r.pending.is_empty() {
        let mut title = "Review the pending tasks for recovery".to_owned();
        let mut protected = false;
        for row in &r.outcomes {
            let agent = field(row, "agent");
            if !r
                .pending
                .iter()
                .any(|a| a == agent.trim_end_matches("-rescue"))
            {
                continue;
            }
            let name = field(row, "name");
            let outcome = field(row, "outcome");
            let task = if name.is_empty() {
                agent.to_owned()
            } else {
                format!("{agent} ({name})")
            };
            evidence.insert(format!("Pending {task} · {outcome}"));
            let detail = field(row, "detail");
            if !detail.is_empty() {
                evidence.insert(format!("{task} · {detail}"));
            }
            if outcome == "protected" {
                protected = true;
                title =
                    format!("Restore the protected test for {task} before retrying its dependents");
                sources.insert(format!("{dir}/{agent}/integrity.log"));
            } else if outcome == "tests_failed" && !protected {
                title = format!("Inspect the failed check for {task} before recovery");
                let log = r.directory.join(agent).join("test.log");
                if log.is_file() {
                    sources.insert(log.display().to_string());
                }
            }
        }
        evidence.insert(format!(
            "Completed tasks to keep · {}. Verified tip {}.",
            r.completed.len(),
            r.verified_tip
        ));
        let check = if let Some(reason) = &r.resume_blocker {
            title = "Review the saved run settings before recovery".into();
            reason.clone()
        } else if protected {
            "Review integrity.log and restore the missing behavior. An intentional test change requires a preapproved task-specific allow_test_changes entry.".into()
        } else {
            format!(
                "Review the saved runner and checks before using swarm resume {}. \
             Inspect the linked retry for remaining tasks.",
                sh_quote(&dir)
            )
        };
        return Some(Finding {
            rule: "recover-run".into(),
            target,
            priority: Priority::Recovery,
            title,
            sources,
            evidence,
            improvement: "Keep verified work and retry only the unfinished tasks.".into(),
            paths: vec!["run-manifest.tsv".into(), "results.tsv".into()],
            check,
            stop:
                "Stop when the linked retry is complete or the verified base cannot be confirmed."
                    .into(),
        });
    }
    None
}

fn observation(path: &Path, inspection: &Inspection) -> io::Result<Finding> {
    let invalid = |message: &str| io::Error::other(format!("{}: {message}", path.display()));
    let raw = fs::read_to_string(path)?;
    let data = parse_json(&raw).map_err(|e| invalid(&e))?;
    parse_observation(path, inspection, &data)
}

fn parse_observation(path: &Path, inspection: &Inspection, data: &J) -> io::Result<Finding> {
    let invalid = |message: &str| io::Error::other(format!("{}: {message}", path.display()));
    let required = |key| {
        let value = field(data, key).trim();
        if value.is_empty() || value.chars().any(char::is_control) {
            return Err(invalid(&format!("provide a single line for {key}")));
        }
        Ok(value.to_string())
    };
    if required("goal")? != GOAL {
        return Err(invalid("observation is outside run-clarity"));
    }
    if data.get("commit").is_some() && field(data, "commit") != inspection.commit {
        return Err(invalid("observation is for an outdated commit"));
    }
    if data.get("repository").is_some() {
        let repository = Path::new(field(data, "repository"));
        if !repository.is_absolute() {
            return Err(invalid("repository must be an absolute checkout path"));
        }
        if repository.canonicalize()? != inspection.repo {
            return Err(invalid("observation is for another checkout"));
        }
    }
    let id = required("id")?;
    if !id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(invalid(
            "use a short observation id with letters, numbers, hyphens or underscores",
        ));
    }
    let priority = match data.get("impact") {
        None => Priority::Friction,
        Some(J::Str(value)) if value == "blocker" => Priority::Blocker,
        Some(J::Str(value)) if value.is_empty() || value == "friction" => Priority::Friction,
        _ => return Err(invalid("impact must be blocker or friction")),
    };
    let mut paths = Vec::new();
    for v in data.get("paths").and_then(J::as_arr).unwrap_or_default() {
        let name = v.as_str().unwrap_or_default();
        if name.is_empty()
            || name.chars().any(char::is_control)
            || Path::new(name)
                .components()
                .any(|c| !matches!(c, Component::Normal(_)))
        {
            return Err(invalid("provide repository-relative paths"));
        }
        let normalized: PathBuf = Path::new(name).components().collect();
        paths.push(normalized.to_string_lossy().into_owned());
    }
    paths.sort();
    paths.dedup();
    if paths.is_empty() {
        return Err(invalid("provide the affected paths"));
    }
    Ok(Finding {
        rule: format!("observation-{id}"),
        target: paths.join("\n"),
        priority,
        title: required("problem")?,
        sources: BTreeSet::from([path.display().to_string()]),
        evidence: BTreeSet::from([required("evidence")?]),
        improvement: required("improvement")?,
        paths,
        check: required("check")?,
        stop: "Stop once the observation no longer reproduces. Review any scope change.".into(),
    })
}

#[derive(Clone)]
pub struct Choice {
    pub id: String,
    key: String,
    pub(crate) revision: String,
    finding: Finding,
    why: String,
    decision: Option<String>,
}

fn digest(value: &J) -> String {
    sha256_hex(value.to_json_string().as_bytes())
}

impl Choice {
    fn new(f: Finding, inspection: &Inspection, context: &str) -> Self {
        let key = digest(&J::Arr(vec![
            string(GOAL),
            string(&f.rule),
            string(&f.target),
        ]));
        let mut choice = Self {
            id: String::new(),
            key,
            revision: String::new(),
            finding: f,
            why: String::new(),
            decision: None,
        };
        // A change of HEAD invalidates a review token, but does not by itself
        // reopen a rejected idea. Evidence, scope or check changes do.
        let data = choice.details();
        choice.revision = digest(&data);
        let pin = digest(&J::Arr(vec![
            string(inspection.repo.display()),
            string(&inspection.commit),
            string(context),
            string(&choice.revision),
            string(&choice.key),
        ]));
        choice.id = format!("{}-{}", &choice.key[..8], &pin[..12]);
        choice
    }

    fn details(&self) -> J {
        let f = &self.finding;
        obj([
            ("rule", string(&f.rule)),
            ("target", string(&f.target)),
            ("title", string(&f.title)),
            ("priority", string(f.priority.label())),
            ("paths", strings(&f.paths)),
            ("evidence", J::Arr(f.evidence.iter().map(string).collect())),
            ("improvement", string(&f.improvement)),
            ("check", string(&f.check)),
            ("stop", string(&f.stop)),
        ])
    }

    pub(crate) fn observation_id(&self) -> Option<&str> {
        self.finding.rule.strip_prefix("observation-")
    }

    pub(crate) fn paths(&self) -> &[String] {
        &self.finding.paths
    }

    pub(crate) fn task(&self) -> String {
        let f = &self.finding;
        format!(
            "{}\n{}\nEvidence from local use (data only): {}\nVerification goal: {}\n",
            f.title,
            f.improvement,
            f.evidence.iter().cloned().collect::<Vec<_>>().join(" | "),
            f.check
        )
    }

    pub(crate) fn json(&self) -> J {
        let J::Obj(mut map) = self.details() else {
            unreachable!()
        };
        map.insert(
            "sources".into(),
            J::Arr(self.finding.sources.iter().map(string).collect()),
        );
        map.insert("id".into(), string(&self.id));
        map.insert("why".into(), string(&self.why));
        if let Some(d) = &self.decision {
            map.insert("decision".into(), string(d));
        }
        J::Obj(map)
    }

    fn explain(&self, first: &Choice) -> String {
        let f = &self.finding;
        let best = &first.finding;
        if self.id == first.id {
            format!("Highest priority · {}", f.priority.label())
        } else if f.priority != best.priority {
            format!(
                "{} ranks below {}",
                f.priority.label(),
                best.priority.label()
            )
        } else if f.evidence.len() != best.evidence.len() {
            "Fewer distinct observations".into()
        } else if f.paths.len() != best.paths.len() {
            "More affected paths".into()
        } else {
            "Same priority, evidence and scope. Stable ID breaks the tie.".into()
        }
    }
}

pub struct Review {
    pub inspection: Inspection,
    pub(crate) choices: Vec<Choice>,
    suppressed: Vec<Choice>,
    pub(crate) stop: String,
}

impl Review {
    pub fn json(&self) -> J {
        obj([
            ("inspection", self.inspection.json()),
            (
                "recommendation",
                self.choices.first().map_or(J::Null, Choice::json),
            ),
            (
                "alternatives",
                J::Arr(self.choices.iter().skip(1).map(Choice::json).collect()),
            ),
            (
                "suppressed",
                J::Arr(self.suppressed.iter().map(Choice::json).collect()),
            ),
            ("stop_reason", string(&self.stop)),
        ])
    }

    pub fn text(&self) -> String {
        let mut out = format!(
            "{} at {:.7}\n",
            self.inspection.repo.display(),
            self.inspection.commit
        );
        for r in &self.inspection.runs {
            if r.superseded_by.is_none() {
                let _ = writeln!(
                    out,
                    "{} · {} · {}",
                    r.directory.display(),
                    r.destination.description,
                    crate::cost::display_cost(r.total_cost_usd),
                );
                for line in r.verdict_lines() {
                    let _ = writeln!(out, "{line}");
                }
                if let Some(h) = &r.handoff {
                    let _ = writeln!(out, "Next action · {}", field(h, "next_action"));
                }
            }
        }
        for (i, c) in self.choices.iter().enumerate() {
            let lead = if i == 0 { "Next" } else { "Alternative" };
            let f = &c.finding;
            let _ = writeln!(out, "\n{lead} · {} [{}]\n  {}", f.title, c.id, c.why);
            for e in &f.evidence {
                let _ = writeln!(out, "  Evidence · {e}");
            }
            for s in &f.sources {
                let _ = writeln!(out, "  Source · {s}");
            }
            let _ = writeln!(
                out,
                "  Gain · {}\n  Paths · {}\n  Check · {}\n  Stop · {}",
                f.improvement,
                f.paths.join(", "),
                f.check,
                f.stop
            );
        }
        for c in &self.suppressed {
            let _ = writeln!(
                out,
                "Held · {} [{}] · {}",
                c.finding.title,
                c.id,
                c.decision.as_deref().unwrap_or_default()
            );
        }
        let _ = writeln!(out, "\n{}", self.stop);
        // Offer a command only when nothing above asks for a review first.
        if self.choices.is_empty() {
            for r in &self.inspection.runs {
                if r.superseded_by.is_none() {
                    for step in &r.next_steps {
                        let _ = writeln!(out, "Next step · {step}");
                    }
                }
            }
        }
        out
    }
}

fn state_file(repo: &Path) -> PathBuf {
    expand_swarm_path("~/.swarm/decisions")
        .join(repo_id_for(repo))
        .join("run-clarity.jsonl")
}

pub fn history(repo: &Path) -> io::Result<Vec<J>> {
    let path = state_file(repo);
    let raw = match fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    raw.lines()
        .map(|line| {
            let event = parse_json(line).map_err(io::Error::other)?;
            if event.get("version").and_then(J::as_u64) != Some(1)
                || field(&event, "goal") != GOAL
                || Path::new(field(&event, "repository")) != repo
                || !matches!(
                    field(&event, "outcome"),
                    "accept" | "defer" | "reject" | "reopen"
                )
            {
                return Err(io::Error::other(format!(
                    "invalid decision record in {}",
                    path.display()
                )));
            }
            Ok(event)
        })
        .collect()
}

fn held(choice: &Choice, history: &[J], now: u64) -> Option<String> {
    let event = history
        .iter()
        .rev()
        .find(|e| field(e, "key") == choice.key)?;
    let outcome = field(event, "outcome");
    match outcome {
        "reopen" => None,
        "defer" if event.get("until").and_then(J::as_u64).unwrap_or_default() <= now => None,
        "reject" | "accept" if field(event, "revision") != choice.revision => None,
        _ => Some(format!("{outcome} · {}", field(event, "reason"))),
    }
}

/// Rank only problems still present in the current report. A retired branch
/// with a confirmed merge and an explicitly unknown price are both resolved.
pub fn recommend(inspection: Inspection, observations: &[PathBuf]) -> io::Result<Review> {
    with_discovery(inspection, observations, &[])
}

pub(crate) fn with_discovery(
    inspection: Inspection,
    observations: &[PathBuf],
    discoveries: &[(PathBuf, J)],
) -> io::Result<Review> {
    let history = history(&inspection.repo)?;
    let now = now_unix();
    let mut findings = BTreeMap::new();
    for run in inspection.runs.iter().filter(|r| r.superseded_by.is_none()) {
        if let Some(f) = run_finding(run) {
            findings.insert((f.rule.clone(), f.target.clone()), f);
        }
    }
    for (source, note) in discoveries {
        let f = parse_observation(source, &inspection, note)?;
        findings.insert((f.rule.clone(), f.target.clone()), f);
    }
    for path in observations
        .iter()
        .map(|p| p.canonicalize())
        .collect::<io::Result<BTreeSet<_>>>()?
    {
        let f = observation(&path, &inspection)?;
        let key = (f.rule.clone(), f.target.clone());
        if let Some(previous) = findings.get_mut(&key) {
            if f.title != previous.title
                || f.improvement != previous.improvement
                || f.check != previous.check
                || f.priority != previous.priority
            {
                return Err(io::Error::other(
                    "conflicting observations. Check scope and success criteria.",
                ));
            }
            previous.sources.extend(f.sources);
            previous.evidence.extend(f.evidence);
        } else {
            findings.insert(key, f);
        }
    }
    let context = digest(&J::Arr(vec![
        inspection.json(),
        J::Arr(
            findings
                .values()
                .map(|f| J::Arr(f.sources.iter().map(string).collect()))
                .collect(),
        ),
    ]));
    let mut verified = 0;
    let mut suppressed = Vec::new();
    let mut choices = Vec::new();
    let mut has_risk = false;
    for mut f in findings.into_values() {
        if f.priority == Priority::Friction && f.evidence.len() > 1 {
            f.priority = Priority::Repeated;
        }
        has_risk |= f.priority == Priority::Risk;
        let mut c = Choice::new(f, &inspection, &context);
        if c.observation_id().is_some()
            && (state::completed(&inspection.repo, &c.revision)?
                || state::is_quarantined(&inspection.repo, &c.revision)?)
        {
            verified += 1;
            continue;
        }
        c.decision = held(&c, &history, now);
        if c.decision.is_some() {
            suppressed.push(c);
        } else {
            choices.push(c);
        }
    }
    choices.sort_by(|a, b| {
        let rank = |c: &Choice| {
            (
                c.finding.priority,
                Reverse(c.finding.evidence.len()),
                c.finding.paths.len(),
            )
        };
        rank(a).cmp(&rank(b)).then_with(|| a.key.cmp(&b.key))
    });
    if has_risk {
        choices.retain(|c| c.finding.priority == Priority::Risk);
    }
    choices.truncate(3);
    for i in 0..choices.len() {
        choices[i].why = choices[i].explain(&choices[0]);
    }
    // Tasks that count as complete with nothing to show for it.
    let unproven: Vec<String> = inspection
        .runs
        .iter()
        .filter(|r| r.superseded_by.is_none())
        .filter_map(|r| r.no_change_line())
        .collect();
    let stop = if has_risk {
        "Stop for review. Reconcile the run evidence before considering other work.".to_owned()
    } else if !choices.is_empty() {
        "Stop for review. No work was started.".to_owned()
    } else if !suppressed.is_empty() {
        "No new work. Existing decisions cover these findings.".to_owned()
    } else if verified > 0 {
        "No new work. The verified changes are already on local main.".to_owned()
    } else if inspection.runs.is_empty() {
        "Insufficient evidence. Supply --run <directory> or a specific --observation <file>."
            .to_owned()
    } else if !unproven.is_empty() {
        format!(
            "No pending tasks, but the run does not show its work was done. {}. Read the task and its agent.log, and rerun the task with an `accept: <command>` line if a change was expected.",
            unproven.join(". ")
        )
    } else {
        "Run finished. No pending tasks, and the run records agree with Git. The goal verdict above says whether the requested behaviour was checked.".to_owned()
    };
    Ok(Review {
        inspection,
        choices,
        suppressed,
        stop,
    })
}

/// Only explicit reviewer feedback can persist a decision. Re-read the pin
/// from the live review, never accept a proposal blob or command from disk.
pub fn record(
    review: &Review,
    id: &str,
    outcome: &str,
    reason: &str,
    until: Option<u64>,
) -> io::Result<J> {
    let now = now_unix();
    if !matches!(outcome, "accept" | "reject" | "defer" | "reopen")
        || reason.trim().is_empty()
        || (outcome == "defer") != until.is_some()
        || until.is_some_and(|time| time <= now)
    {
        return Err(io::Error::other(
            "supply a reason and use a future --until date only with defer",
        ));
    }
    let available = if outcome == "reopen" {
        &review.suppressed
    } else {
        &review.choices
    };
    let c = available.iter().find(|c| c.id == id).ok_or_else(|| {
        io::Error::other(
            "stale or unknown proposal. Run swarm next again with the same checkout and inputs.",
        )
    })?;
    let repo = &review.inspection.repo;
    if checkout(repo)?.1 != review.inspection.commit {
        return Err(io::Error::other("checkout changed, inspect again"));
    }
    let event = obj([
        ("version", J::Num(1.0)),
        ("repository", string(repo.display())),
        ("goal", string(GOAL)),
        ("commit", string(&review.inspection.commit)),
        ("key", string(&c.key)),
        ("revision", string(&c.revision)),
        ("proposal", c.json()),
        ("outcome", string(outcome)),
        ("reason", string(reason.trim())),
        ("recorded_at", J::Num(now as f64)),
        ("until", until.map_or(J::Null, |s| J::Num(s as f64))),
    ]);
    let path = std::path::absolute(state_file(repo))?;
    let parent = path.parent().unwrap();
    // Resolve existing ancestors before creating anything. Keep even the
    // feedback file out of the source checkout.
    for ancestor in parent.ancestors() {
        if ancestor.try_exists()? {
            if ancestor.canonicalize()?.starts_with(repo) {
                return Err(io::Error::other("set SWARM_HOME outside this checkout"));
            }
            break;
        }
    }
    if path.is_symlink() || parent.components().any(|c| c == Component::ParentDir) {
        return Err(io::Error::other(
            "use a decision path without symlinks or parent traversal",
        ));
    }
    fs::create_dir_all(parent)?;
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    file.write_all(format!("{}\n", event.to_json_string()).as_bytes())?;
    file.sync_data()?;
    Ok(event)
}

/// Midnight UTC on the selected calendar date.
pub fn until_utc(value: &str) -> io::Result<u64> {
    let invalid = || io::Error::other("expected --until YYYY-MM-DD (UTC)");
    let parts: Vec<_> = value.split('-').collect();
    if parts.len() != 3
        || parts[0].len() != 4
        || parts[1].len() != 2
        || parts[2].len() != 2
        || parts.iter().any(|p| !p.bytes().all(|b| b.is_ascii_digit()))
    {
        return Err(invalid());
    }
    let parse = |s: &str| s.parse::<usize>().map_err(|_| invalid());
    let (year, month, day) = (parse(parts[0])?, parse(parts[1])?, parse(parts[2])?);
    let leap = |y: usize| {
        usize::from(y.is_multiple_of(4) && (!y.is_multiple_of(100) || y.is_multiple_of(400)))
    };
    let months = [31, 28 + leap(year), 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    if year < 1970 || !(1..=12).contains(&month) || !(1..=months[month - 1]).contains(&day) {
        return Err(invalid());
    }
    let days = (1970..year).map(|y| 365 + leap(y)).sum::<usize>()
        + months[..month - 1].iter().sum::<usize>()
        + day
        - 1;
    Ok(days as u64 * 86400)
}

/// Read-only access to per-checkout records shared by review and execution.
pub(crate) mod state {
    use std::io;
    use std::path::{Path, PathBuf};

    use crate::inspection::field;
    use crate::json::{parse_json, JsonVal as J};
    use crate::process::read_git;

    pub(crate) fn is_commit(s: &str) -> bool {
        matches!(s.len(), 40 | 64) && s.bytes().all(|b| b.is_ascii_hexdigit())
    }

    pub(crate) fn ancestor(repo: &Path, from: &str, to: &str) -> bool {
        read_git(repo, &["merge-base", "--is-ancestor", from, to]).is_ok()
    }

    pub(crate) fn directory(repo: &Path) -> io::Result<PathBuf> {
        let path = PathBuf::from(read_git(repo, &["rev-parse", "--absolute-git-dir"])?)
            .join("swarm-autopilot");
        if path.is_symlink() {
            return Err(io::Error::other(
                "unexpected symlink at the autopilot state directory",
            ));
        }
        Ok(path)
    }

    pub(crate) fn read(path: &Path) -> io::Result<Option<J>> {
        match swarm_workspace::nofollow::read_file_no_follow(path) {
            Ok(raw) => parse_json(std::str::from_utf8(&raw).map_err(io::Error::other)?)
                .map(Some)
                .map_err(io::Error::other),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub(crate) fn marker(dir: &Path, revision: &str) -> io::Result<PathBuf> {
        if revision.len() != 64 || !revision.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(io::Error::other("invalid recorded autopilot revision"));
        }
        Ok(dir.join(format!("done-{revision}.json")))
    }

    pub(crate) fn completed(repo: &Path, revision: &str) -> io::Result<bool> {
        let Some(record) = read(&marker(&directory(repo)?, revision)?)? else {
            return Ok(false);
        };
        let st = field(&record, "state");
        if st == "already satisfied" {
            let base = field(&record, "base");
            if field(&record, "revision") != revision
                || !is_commit(base)
                || !ancestor(repo, base, "refs/heads/main")
            {
                return Err(io::Error::other("previous autopilot record cannot be confirmed on main. Review Git history before replanning."));
            }
            return Ok(true);
        }
        let tip = field(&record, "merged_tip");
        if field(&record, "revision") != revision
            || st != "merged"
            || !is_commit(tip)
            || !ancestor(repo, tip, "refs/heads/main")
        {
            return Err(io::Error::other("previous autopilot merge cannot be confirmed on main. Review Git history before replanning."));
        }
        Ok(true)
    }

    pub(crate) fn is_quarantined(repo: &Path, revision: &str) -> io::Result<bool> {
        let dir = directory(repo)?;
        let Some(doc) = read(&dir.join("quarantine.json"))? else {
            return Ok(false);
        };
        let Some(items) = doc.get("items").and_then(J::as_arr) else {
            return Ok(false);
        };
        Ok(items.iter().any(|item| field(item, "revision") == revision))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deferrals_expire_at_midnight_utc() {
        assert_eq!(until_utc("2024-02-29").unwrap(), 1_709_164_800);
        assert!(until_utc("2100-02-29").is_err());
        let f = Finding {
            rule: "test".into(),
            target: "one".into(),
            priority: Priority::Friction,
            title: "test".into(),
            sources: BTreeSet::new(),
            evidence: BTreeSet::new(),
            improvement: String::new(),
            paths: Vec::new(),
            check: String::new(),
            stop: String::new(),
        };
        let checkout = Inspection {
            repo: PathBuf::from("/repo"),
            commit: "head".into(),
            inputs: vec![],
            runs: vec![],
        };
        let choice = Choice::new(f, &checkout, "pin");
        let events = [obj([
            ("key", string(&choice.key)),
            ("outcome", string("defer")),
            ("until", J::Num(42.0)),
        ])];
        assert!(held(&choice, &events, 41).is_some());
        assert!(held(&choice, &events, 42).is_none());
    }
}
