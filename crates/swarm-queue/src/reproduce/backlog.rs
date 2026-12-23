//! Local issue backlog ingestion, duplicate/dependency detection, and review reports.
//!
//! Reads a JSON array file or a directory of Markdown/text/JSON issue files,
//! validates unique IDs and acyclic dependencies, pins one base commit across
//! audit and repair, investigates each unique issue through [`super::audit_at`],
//! separates actionable defects from ambiguous/blocked/rejected items,
//! optionally dispatches repairs via [`super::repair::execute_items`], and
//! formats a concise human-readable review report.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Error};
use std::path::Path;

use crate::goal::suggestions::issue_paths;
use crate::json::{field, obj, parse_json, string, strings, JsonVal as J};
use crate::ledger;
use crate::process::read_git;
use swarm_workspace::nofollow;

use super::audit_at;
use super::repair::{execute_items, item_from_report, RepairOptions};

const MAX_ISSUE_FILE_BYTES: usize = 512 * 1024;
const DUPLICATE_JACCARD_THRESHOLD: f64 = 0.60;

/// One issue loaded from a local backlog file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BacklogIssue {
    pub id: String,
    pub title: String,
    pub body: String,
    pub depends_on: Vec<String>,
    pub explicit_paths: Vec<String>,
}

impl BacklogIssue {
    pub fn full_text(&self) -> String {
        if self.title.is_empty() {
            self.body.clone()
        } else if self.body.is_empty() {
            self.title.clone()
        } else {
            format!("{}\n{}", self.title, self.body)
        }
    }
}

/// Options for running `swarm fix --issues`.
#[derive(Clone, Debug)]
pub struct BacklogOptions<'a> {
    pub execute: bool,
    pub budget_usd: Option<f64>,
    pub test: &'a str,
    pub jobs: usize,
    pub max_rounds: usize,
    pub runner: &'a [&'a str],
    /// Optional separate runner for repair workers (e.g. direct self-sandboxing
    /// `codex` when `runner` is a read-only JSON audit wrapper).
    pub repair_runner: Option<&'a [&'a str]>,
}

/// Returns true only when a backlog run completed cleanly (or verified all repairs).
pub fn is_success_status(status: &str) -> bool {
    matches!(status, "ok" | "verified")
}

/// Load issues from either a single JSON array file or a directory of `.md`/`.txt`/`.json` files.
pub fn load_issues(path: &Path) -> io::Result<Vec<BacklogIssue>> {
    let meta =
        fs::symlink_metadata(path).map_err(|e| Error::other(format!("{}: {e}", path.display())))?;
    if meta.file_type().is_symlink() {
        return Err(Error::other(format!(
            "refusing symlink issue path: {}",
            path.display()
        )));
    }
    let mut issues = Vec::new();
    if meta.is_file() {
        let bytes = nofollow::read_file_no_follow(path)?;
        if bytes.len() > MAX_ISSUE_FILE_BYTES {
            return Err(Error::other(format!(
                "issue file exceeds 512 KiB: {}",
                path.display()
            )));
        }
        let text = std::str::from_utf8(&bytes).map_err(Error::other)?;
        if path.extension().and_then(|e| e.to_str()) == Some("json") {
            let val =
                parse_json(text).map_err(|e| Error::other(format!("{}: {e}", path.display())))?;
            if let Some(arr) = val.as_arr() {
                for (i, item) in arr.iter().enumerate() {
                    issues.push(parse_issue_json(item, &format!("issue-{}", i + 1))?);
                }
            } else {
                issues.push(parse_issue_json(&val, &stem_id(path))?);
            }
        } else {
            issues.push(parse_issue_markdown(text, &stem_id(path)));
        }
    } else if meta.is_dir() {
        let mut entries: Vec<_> = fs::read_dir(path)?
            .collect::<io::Result<Vec<_>>>()?
            .into_iter()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
            .collect();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let p = entry.path();
            let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("");
            if !matches!(ext, "md" | "txt" | "json") {
                continue;
            }
            let bytes = nofollow::read_file_no_follow(&p)?;
            if bytes.len() > MAX_ISSUE_FILE_BYTES {
                return Err(Error::other(format!(
                    "issue file exceeds 512 KiB: {}",
                    p.display()
                )));
            }
            let text = std::str::from_utf8(&bytes).map_err(Error::other)?;
            if ext == "json" {
                let val =
                    parse_json(text).map_err(|e| Error::other(format!("{}: {e}", p.display())))?;
                issues.push(parse_issue_json(&val, &stem_id(&p))?);
            } else {
                issues.push(parse_issue_markdown(text, &stem_id(&p)));
            }
        }
    } else {
        return Err(Error::other(format!(
            "unsupported issue source: {}",
            path.display()
        )));
    }
    if issues.is_empty() {
        return Err(Error::other(format!(
            "no issue files found at {}",
            path.display()
        )));
    }
    validate_issue_graph(&issues)?;
    Ok(issues)
}

/// Reject duplicate issue IDs and cycles among declared `depends_on` edges.
pub fn validate_issue_graph(issues: &[BacklogIssue]) -> io::Result<()> {
    let mut seen = BTreeSet::new();
    for issue in issues {
        if !seen.insert(issue.id.as_str()) {
            return Err(Error::other(format!("duplicate issue id {:?}", issue.id)));
        }
    }
    let deps_map: BTreeMap<&str, &[String]> = issues
        .iter()
        .map(|i| (i.id.as_str(), i.depends_on.as_slice()))
        .collect();
    // 0 = unvisited, 1 = visiting, 2 = done
    let mut state: BTreeMap<&str, u8> = BTreeMap::new();
    fn visit<'a>(
        node: &'a str,
        deps_map: &BTreeMap<&'a str, &'a [String]>,
        state: &mut BTreeMap<&'a str, u8>,
        stack: &mut Vec<&'a str>,
    ) -> io::Result<()> {
        match state.get(node).copied().unwrap_or(0) {
            2 => return Ok(()),
            1 => {
                let start = stack.iter().position(|&n| n == node).unwrap_or(0);
                let mut cycle: Vec<&str> = stack[start..].to_vec();
                cycle.push(node);
                return Err(Error::other(format!(
                    "dependency cycle detected: {}",
                    cycle.join(" -> ")
                )));
            }
            _ => {}
        }
        state.insert(node, 1);
        stack.push(node);
        if let Some(deps) = deps_map.get(node) {
            for dep in *deps {
                if deps_map.contains_key(dep.as_str()) {
                    visit(dep.as_str(), deps_map, state, stack)?;
                }
            }
        }
        stack.pop();
        state.insert(node, 2);
        Ok(())
    }
    let mut stack = Vec::new();
    for issue in issues {
        visit(issue.id.as_str(), &deps_map, &mut state, &mut stack)?;
    }
    Ok(())
}

fn stem_id(path: &Path) -> String {
    path.file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("issue")
        .to_owned()
}

fn parse_issue_json(val: &J, default_id: &str) -> io::Result<BacklogIssue> {
    let obj_map = val
        .as_obj()
        .ok_or_else(|| Error::other(format!("issue {default_id} must be a JSON object")))?;
    let id = match obj_map.get("id") {
        None => default_id.to_owned(),
        Some(J::Str(s)) if !s.trim().is_empty() && !s.chars().any(char::is_control) => {
            s.trim().to_owned()
        }
        Some(J::Num(n)) if n.is_finite() && n.fract() == 0.0 => format!("{}", *n as i64),
        Some(_) => {
            return Err(Error::other(format!(
                "issue {default_id}: id must be a non-empty string or integer"
            )))
        }
    };
    let title = match obj_map.get("title") {
        None => String::new(),
        Some(J::Str(s)) => s.trim().to_owned(),
        Some(_) => return Err(Error::other(format!("issue {id}: title must be a string"))),
    };
    let body = match obj_map.get("body") {
        None => String::new(),
        Some(J::Str(s)) => s.trim().to_owned(),
        Some(_) => return Err(Error::other(format!("issue {id}: body must be a string"))),
    };
    let depends_on = match obj_map.get("depends_on") {
        None => Vec::new(),
        Some(J::Arr(arr)) => {
            let mut out = Vec::with_capacity(arr.len());
            for v in arr {
                match v {
                    J::Str(s) if !s.trim().is_empty() && !s.chars().any(char::is_control) => {
                        out.push(s.trim().to_owned());
                    }
                    J::Num(n) if n.is_finite() && n.fract() == 0.0 => {
                        out.push(format!("{}", *n as i64));
                    }
                    _ => {
                        return Err(Error::other(format!(
                            "issue {id}: depends_on entries must be non-empty strings or integers"
                        )))
                    }
                }
            }
            out
        }
        Some(_) => {
            return Err(Error::other(format!(
                "issue {id}: depends_on must be an array"
            )))
        }
    };
    let explicit_paths = match obj_map.get("paths") {
        None => Vec::new(),
        Some(J::Arr(arr)) => {
            let mut out = Vec::with_capacity(arr.len());
            for v in arr {
                match v {
                    J::Str(s) if !s.trim().is_empty() && !s.chars().any(char::is_control) => {
                        out.push(s.trim().to_owned());
                    }
                    _ => {
                        return Err(Error::other(format!(
                            "issue {id}: paths entries must be non-empty strings"
                        )))
                    }
                }
            }
            out
        }
        Some(_) => {
            return Err(Error::other(format!(
                "issue {id}: paths must be an array of strings"
            )))
        }
    };
    if title.is_empty() && body.is_empty() {
        return Err(Error::other(format!(
            "issue {id} must include title or body"
        )));
    }
    Ok(BacklogIssue {
        id,
        title,
        body,
        depends_on,
        explicit_paths,
    })
}

fn parse_issue_markdown(raw: &str, default_id: &str) -> BacklogIssue {
    let mut id = default_id.to_owned();
    let mut title = String::new();
    let mut depends_on = Vec::new();
    let mut explicit_paths = Vec::new();
    let mut body = raw;

    if let Some(rest) = raw
        .strip_prefix("---\n")
        .or_else(|| raw.strip_prefix("---\r\n"))
    {
        if let Some(end) = rest.find("\n---") {
            let header = &rest[..end];
            body = rest[end + 4..]
                .strip_prefix('\r')
                .unwrap_or(&rest[end + 4..]);
            body = body.strip_prefix('\n').unwrap_or(body);
            for line in header.lines() {
                if let Some((k, v)) = line.split_once(':') {
                    let key = k.trim();
                    let val = v.trim();
                    match key {
                        "id" if !val.is_empty() => id = val.to_owned(),
                        "title" => title = val.to_owned(),
                        "depends_on" => depends_on = parse_inline_list(val),
                        "paths" => explicit_paths = parse_inline_list(val),
                        _ => {}
                    }
                }
            }
        }
    }

    let body_trimmed = body.trim();
    if title.is_empty() {
        if let Some(first_line) = body_trimmed.lines().next() {
            if let Some(h) = first_line.strip_prefix("# ") {
                title = h.trim().to_owned();
            }
        }
    }
    BacklogIssue {
        id,
        title,
        body: body_trimmed.to_owned(),
        depends_on,
        explicit_paths,
    }
}

fn parse_inline_list(val: &str) -> Vec<String> {
    val.trim_start_matches('[')
        .trim_end_matches(']')
        .split(',')
        .map(|s| s.trim().trim_matches('"').trim_matches('\'').to_owned())
        .filter(|s| !s.is_empty())
        .collect()
}

fn normalized_terms(text: &str) -> BTreeSet<String> {
    const STOP: &[&str] = &[
        "the", "and", "for", "with", "that", "this", "from", "when", "into", "should", "returns",
        "return", "instead", "issue", "bug", "error", "fails", "fail", "does", "not",
    ];
    text.split(|c: char| !c.is_alphanumeric() && c != '_')
        .map(|w| w.to_ascii_lowercase())
        .filter(|w| w.len() >= 3 && !STOP.contains(&w.as_str()))
        .collect()
}

fn jaccard(a: &BTreeSet<String>, b: &BTreeSet<String>) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let inter = a.intersection(b).count() as f64;
    let union = a.union(b).count() as f64;
    inter / union
}

/// Detect likely duplicates and shared-file dependencies among issues.
pub fn analyze_backlog(
    issues: &[BacklogIssue],
    ranked_paths: &[Vec<String>],
) -> (BTreeMap<String, String>, BTreeMap<String, Vec<String>>) {
    let terms: Vec<BTreeSet<String>> = issues
        .iter()
        .map(|i| normalized_terms(&i.full_text()))
        .collect();
    let titles: Vec<String> = issues
        .iter()
        .map(|i| {
            i.title
                .to_ascii_lowercase()
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect();
    let mut duplicates = BTreeMap::new();
    let mut dependencies: BTreeMap<String, Vec<String>> = BTreeMap::new();

    for i in 0..issues.len() {
        let mut deps: BTreeSet<String> = issues[i].depends_on.iter().cloned().collect();
        for j in 0..i {
            if duplicates.contains_key(&issues[j].id) {
                continue;
            }
            let sim = jaccard(&terms[i], &terms[j]);
            let shared_path = ranked_paths[i].iter().any(|p| ranked_paths[j].contains(p));
            let same_title = !titles[i].is_empty() && titles[i] == titles[j];
            if (same_title || sim >= DUPLICATE_JACCARD_THRESHOLD)
                && (shared_path || ranked_paths[i].is_empty() || ranked_paths[j].is_empty())
            {
                duplicates.insert(issues[i].id.clone(), issues[j].id.clone());
                break;
            }
            if shared_path {
                deps.insert(issues[j].id.clone());
            }
        }
        if !deps.is_empty() {
            dependencies.insert(issues[i].id.clone(), deps.into_iter().collect());
        }
    }
    (duplicates, dependencies)
}

/// Process a local issue backlog: analyze, audit/reproduce at one pinned commit,
/// enforce explicit file scopes and declared prerequisites, optionally repair,
/// and return an accurate status and report.
pub fn run_backlog(repo: &Path, source: &Path, opts: &BacklogOptions<'_>) -> io::Result<J> {
    if opts.runner.first().is_none_or(|s| s.trim().is_empty()) {
        return Err(Error::other(
            "--issues requires an explicit runner after '--'",
        ));
    }
    let repo = repo
        .canonicalize()
        .map_err(|e| Error::other(format!("{}: {e}", repo.display())))?;
    let head = read_git(&repo, &["rev-parse", "--verify", "HEAD^{commit}"])?;
    let issues = load_issues(source)?;
    let known_ids: BTreeSet<String> = issues.iter().map(|i| i.id.clone()).collect();

    // Resolve candidate paths for ranking/duplicate detection only.
    // Edit authorization uses `issue.explicit_paths` strictly when present.
    let mut ranked_paths = Vec::with_capacity(issues.len());
    for issue in &issues {
        let paths = if !issue.explicit_paths.is_empty() {
            issue.explicit_paths.clone()
        } else {
            issue_paths(&repo, &issue.full_text()).unwrap_or_default()
        };
        ranked_paths.push(paths);
    }

    let (duplicates, dependencies) = analyze_backlog(&issues, &ranked_paths);

    // Order non-duplicate issues by ledger priority score (never excluding any).
    let mut all_unique_paths = BTreeSet::new();
    for paths in &ranked_paths {
        for p in paths {
            all_unique_paths.insert(p.clone());
        }
    }
    let priority_map: BTreeMap<String, f64> =
        ledger::prioritize(&repo, &all_unique_paths.into_iter().collect::<Vec<_>>())
            .unwrap_or_default()
            .into_iter()
            .map(|r| (r.path, r.score))
            .collect();

    let mut order: Vec<usize> = (0..issues.len()).collect();
    order.sort_by(|&a, &b| {
        let sa = ranked_paths[a]
            .iter()
            .filter_map(|p| priority_map.get(p).copied())
            .fold(0.0_f64, f64::max);
        let sb = ranked_paths[b]
            .iter()
            .filter_map(|p| priority_map.get(p).copied())
            .fold(0.0_f64, f64::max);
        sb.total_cmp(&sa).then_with(|| a.cmp(&b))
    });

    // Build a TaskDag over known declared dependencies so prerequisite order
    // and transitive `blocked` propagation are completely independent of input order.
    let metas: Vec<crate::dag::TaskMeta> = issues
        .iter()
        .map(|issue| {
            let mut deps: Vec<String> = Vec::new();
            for raw in &issue.depends_on {
                let mut target = raw.as_str();
                while let Some(orig) = duplicates.get(target) {
                    target = orig.as_str();
                }
                if known_ids.contains(target) && !deps.iter().any(|d| d == target) {
                    deps.push(target.to_owned());
                }
            }
            crate::dag::TaskMeta {
                name: Some(issue.id.clone()),
                depends_on: deps,
                ..Default::default()
            }
        })
        .collect();
    let pseudo_paths: Vec<String> = issues.iter().map(|i| i.id.clone()).collect();
    let dag = crate::dag::TaskDag::from_metas(&metas, &pseudo_paths).map_err(Error::other)?;
    let priority_rank: BTreeMap<usize, usize> = order
        .iter()
        .enumerate()
        .map(|(rank, &idx)| (idx, rank))
        .collect();
    let mut topo_order = Vec::with_capacity(issues.len());
    for mut wave in dag.waves() {
        wave.sort_by_key(|idx| priority_rank.get(idx).copied().unwrap_or(*idx));
        topo_order.extend(wave);
    }

    let mut results = Vec::with_capacity(issues.len());
    let mut class_by_id: BTreeMap<String, String> = BTreeMap::new();
    let mut actionable_items: BTreeMap<String, super::repair::RepairItem> = BTreeMap::new();
    let mut buckets: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for key in [
        "actionable",
        "blocked",
        "needs_decision",
        "not_reproduced",
        "unsupported",
        "rejected",
        "duplicate",
        "error",
    ] {
        buckets.insert(key, Vec::new());
    }

    for idx in &topo_order {
        let idx = *idx;
        let issue = &issues[idx];
        let deps = dependencies.get(&issue.id).cloned().unwrap_or_default();
        if let Some(orig) = duplicates.get(&issue.id) {
            class_by_id.insert(issue.id.clone(), "duplicate".to_owned());
            buckets
                .entry("duplicate")
                .or_default()
                .push(issue.id.clone());
            results.push(obj([
                ("id", string(&issue.id)),
                ("title", string(&issue.title)),
                ("classification", string("duplicate")),
                ("duplicate_of", string(orig)),
                ("depends_on", strings(&deps)),
                ("report", J::Null),
            ]));
            continue;
        }

        // Check missing declared prerequisites AND any prerequisite in an
        // earlier topological wave that is already blocked/non-actionable.
        let missing_deps: Vec<String> = issue
            .depends_on
            .iter()
            .filter(|d| !known_ids.contains(*d))
            .cloned()
            .collect();
        if !missing_deps.is_empty() {
            class_by_id.insert(issue.id.clone(), "blocked".to_owned());
            buckets.entry("blocked").or_default().push(issue.id.clone());
            results.push(obj([
                ("id", string(&issue.id)),
                ("title", string(&issue.title)),
                ("classification", string("blocked")),
                (
                    "error",
                    string(format!(
                        "missing prerequisite(s): {}",
                        missing_deps.join(", ")
                    )),
                ),
                ("depends_on", strings(&deps)),
                ("report", J::Null),
            ]));
            continue;
        }

        let mut unmet_before_audit = Vec::new();
        for &dep_idx in dag.dependencies_of(idx) {
            let dep_id = &issues[dep_idx].id;
            match class_by_id.get(dep_id).map(String::as_str) {
                Some("actionable") => {}
                Some(other) => unmet_before_audit.push(format!("{dep_id} ({other})")),
                None => unmet_before_audit.push(format!("{dep_id} (unresolved)")),
            }
        }
        if !unmet_before_audit.is_empty() {
            class_by_id.insert(issue.id.clone(), "blocked".to_owned());
            buckets.entry("blocked").or_default().push(issue.id.clone());
            results.push(obj([
                ("id", string(&issue.id)),
                ("title", string(&issue.title)),
                ("classification", string("blocked")),
                (
                    "error",
                    string(format!(
                        "unmet prerequisite(s): {}",
                        unmet_before_audit.join(", ")
                    )),
                ),
                ("depends_on", strings(&deps)),
                ("report", J::Null),
            ]));
            continue;
        }

        let audit_result = audit_at(&repo, &head, &issue.full_text(), opts.runner);
        match audit_result {
            Ok(report) => {
                let status = field(&report, "status");
                let mut classification = match status {
                    "reproduced" => "actionable",
                    "needs_decision" => "needs_decision",
                    "unsupported" => "unsupported",
                    "rejected" | "control_failed" | "unstable" => "rejected",
                    _ => "not_reproduced",
                };
                let mut scope_error = None;
                if classification == "actionable" {
                    let explicit = if issue.explicit_paths.is_empty() {
                        None
                    } else {
                        Some(issue.explicit_paths.as_slice())
                    };
                    match item_from_report(&repo, &head, &issue.id, &report, explicit) {
                        Ok(item) => {
                            actionable_items.insert(issue.id.clone(), item);
                        }
                        Err(err) => {
                            classification = "error";
                            scope_error = Some(err.to_string());
                        }
                    }
                }
                class_by_id.insert(issue.id.clone(), classification.to_owned());
                buckets
                    .entry(classification)
                    .or_default()
                    .push(issue.id.clone());
                let mut row = BTreeMap::new();
                row.insert("id".to_owned(), string(&issue.id));
                row.insert("title".to_owned(), string(&issue.title));
                row.insert("classification".to_owned(), string(classification));
                row.insert("status".to_owned(), string(status));
                row.insert(
                    "uncertainty".to_owned(),
                    report
                        .get("uncertainty")
                        .cloned()
                        .unwrap_or_else(|| string("unknown")),
                );
                row.insert("depends_on".to_owned(), strings(&deps));
                row.insert("report".to_owned(), report);
                if let Some(err) = scope_error {
                    row.insert("error".to_owned(), string(err));
                }
                results.push(J::Obj(row));
            }
            Err(err) => {
                class_by_id.insert(issue.id.clone(), "error".to_owned());
                buckets.entry("error").or_default().push(issue.id.clone());
                results.push(obj([
                    ("id", string(&issue.id)),
                    ("title", string(&issue.title)),
                    ("classification", string("error")),
                    ("error", string(err.to_string())),
                    ("depends_on", strings(&deps)),
                    ("report", J::Null),
                ]));
            }
        }
    }

    // Second pass in exact topological order: propagate `blocked` transitively
    // for disjoint-file explicit prerequisites (cannot land on one unmerged base).
    let mut repair_items = Vec::new();
    let mut blocked_during_plan = Vec::new();
    for &idx in &topo_order {
        let issue = &issues[idx];
        if !actionable_items.contains_key(&issue.id) {
            continue;
        }
        let mut unmet = Vec::new();
        for &dep_idx in dag.dependencies_of(idx) {
            let dep_id = &issues[dep_idx].id;
            match class_by_id.get(dep_id).map(String::as_str) {
                Some("actionable") => {
                    let my_paths = &actionable_items[&issue.id].paths;
                    let dep_paths = actionable_items.get(dep_id).map(|d| &d.paths);
                    let overlaps =
                        dep_paths.is_some_and(|dp| dp.iter().any(|p| my_paths.contains(p)));
                    if !overlaps {
                        unmet.push(format!("{dep_id} (disjoint prerequisite not landed)"));
                    }
                }
                Some(other) => unmet.push(format!("{dep_id} ({other})")),
                None => unmet.push(format!("{dep_id} (missing)")),
            }
        }
        if !unmet.is_empty() {
            class_by_id.insert(issue.id.clone(), "blocked".to_owned());
            blocked_during_plan.push((issue.id.clone(), unmet.join(", ")));
            actionable_items.remove(&issue.id);
        }
    }

    for (blocked_id, reason) in blocked_during_plan {
        if let Some(list) = buckets.get_mut("actionable") {
            list.retain(|id| id != &blocked_id);
        }
        buckets
            .entry("blocked")
            .or_default()
            .push(blocked_id.clone());
        for entry in &mut results {
            if field(entry, "id") == blocked_id {
                if let J::Obj(ref mut map) = entry {
                    map.insert("classification".to_owned(), string("blocked"));
                    map.insert(
                        "error".to_owned(),
                        string(format!("unmet prerequisite(s): {reason}")),
                    );
                }
            }
        }
    }

    // Preserve topological order in `repair_items`.
    for &idx in &topo_order {
        if let Some(item) = actionable_items.remove(&issues[idx].id) {
            repair_items.push(item);
        }
    }

    let mut repair_ok = true;
    let repair_json = if opts.execute && !repair_items.is_empty() {
        let objective = format!(
            "Resolve the {} reproduced backlog issues without weakening existing tests or contracts.",
            repair_items.len()
        );
        let repair_opts = RepairOptions {
            test: opts.test,
            jobs: opts.jobs,
            max_rounds: opts.max_rounds,
            max_cost_usd: opts.budget_usd,
            runner: opts.repair_runner.unwrap_or(opts.runner),
            json: false,
        };
        match execute_items(&repo, &head, &repair_items, &objective, &repair_opts) {
            Ok((ok, summary)) => {
                repair_ok = ok;
                summary
            }
            Err(err) => {
                repair_ok = false;
                obj([
                    ("status", string("error")),
                    ("error", string(err.to_string())),
                ])
            }
        }
    } else {
        J::Null
    };

    let has_errors = !buckets.get("error").is_none_or(Vec::is_empty);
    let has_blocked = !buckets.get("blocked").is_none_or(Vec::is_empty);
    let overall_status = if has_errors {
        "error"
    } else if opts.execute && !repair_items.is_empty() {
        if repair_ok && !has_blocked {
            "verified"
        } else {
            "incomplete"
        }
    } else if opts.execute && has_blocked {
        "incomplete"
    } else {
        "ok"
    };

    let mut summary_obj = BTreeMap::new();
    for (k, v) in buckets {
        summary_obj.insert(k.to_owned(), strings(&v));
    }
    Ok(obj([
        ("status", string(overall_status)),
        ("base", string(&head)),
        ("source", string(source.display())),
        ("execute", J::Bool(opts.execute)),
        ("total", J::Num(issues.len() as f64)),
        ("summary", J::Obj(summary_obj)),
        ("issues", J::Arr(results)),
        ("repair", repair_json),
    ]))
}

/// Format a crisp, human-readable developer review report for `--issues` or `--repair`.
pub fn format_review_report(report: &J) -> String {
    let mut lines = Vec::new();
    if let Some(issues) = report.get("issues").and_then(J::as_arr) {
        let base = field(report, "base");
        let short_base = &base[..base.len().min(10)];
        let status = field(report, "status");
        lines.push(format!(
            "Issue Backlog Review ({status}; {} issues at {short_base})",
            issues.len()
        ));
        lines.push(String::new());
        for row in issues {
            let id = field(row, "id");
            let title = field(row, "title");
            let class = field(row, "classification");
            let label = if title.is_empty() {
                id.to_owned()
            } else {
                format!("{id}: {title}")
            };
            let mut detail = format!("- [{class}] {label}");
            if class == "duplicate" {
                detail.push_str(&format!(" (duplicate of {})", field(row, "duplicate_of")));
            } else if matches!(class, "error" | "blocked") {
                detail.push_str(&format!(" — {}", field(row, "error")));
            } else {
                let unc = field(row, "uncertainty");
                if !unc.is_empty() {
                    detail.push_str(&format!(" (uncertainty: {unc})"));
                }
                if let Some(inner) = row.get("report") {
                    let reason = inner
                        .get("review")
                        .map(|r| field(r, "reason"))
                        .filter(|s| !s.is_empty())
                        .or_else(|| {
                            inner
                                .get("proposal")
                                .map(|p| field(p, "reason"))
                                .filter(|s| !s.is_empty())
                        })
                        .unwrap_or("");
                    if !reason.is_empty() {
                        detail.push_str(&format!("\n  Evidence: {reason}"));
                    }
                    if class == "needs_decision" {
                        detail.push_str(
                            "\n  Action: Developer decision required before changing behavior.",
                        );
                    }
                }
            }
            if let Some(deps) = row.get("depends_on").and_then(J::as_arr) {
                let dep_names: Vec<&str> = deps.iter().filter_map(J::as_str).collect();
                if !dep_names.is_empty() {
                    detail.push_str(&format!("\n  Related/Depends on: {}", dep_names.join(", ")));
                }
            }
            lines.push(detail);
        }
        if let Some(repair) = report.get("repair").filter(|v| !matches!(v, J::Null)) {
            lines.push(String::new());
            append_improve_summary(&mut lines, repair);
        }
    } else {
        let status = field(report, "status");
        lines.push(format!("Repair Review ({status})"));
        lines.push(format!("Issue: {}", field(report, "issue")));
        lines.push(format!("Uncertainty: {}", field(report, "uncertainty")));
        append_improve_summary(&mut lines, report);
    }
    lines.join("\n")
}

fn append_improve_summary(lines: &mut Vec<String>, wrapper: &J) {
    let improve = wrapper.get("improve").unwrap_or(wrapper);
    let status = field(improve, "status");
    let branch = field(improve, "branch");
    let base = field(improve, "base");
    let tip = field(improve, "tip");
    let rounds = improve.get("rounds").and_then(J::as_f64).unwrap_or(0.0) as usize;
    lines.push(format!("Repair status: {status} ({rounds} rounds)"));
    if let Some(passed) = improve.get("passed").and_then(J::as_arr) {
        let names: Vec<&str> = passed.iter().filter_map(J::as_str).collect();
        lines.push(format!("Passed checks: [{}]", names.join(", ")));
    }
    if let Some(failed) = improve.get("failed").and_then(J::as_arr) {
        let names: Vec<&str> = failed.iter().filter_map(J::as_str).collect();
        if !names.is_empty() {
            lines.push(format!("Failed checks: [{}]", names.join(", ")));
        }
    }
    if !branch.is_empty() {
        lines.push(format!("Review branch: {branch}"));
        if !base.is_empty() && !tip.is_empty() && base != tip {
            lines.push(format!(
                "Inspect diff: git diff {} {}",
                &base[..base.len().min(10)],
                &tip[..tip.len().min(10)]
            ));
        }
    }
    if let Some(err) = improve
        .get("error")
        .and_then(J::as_str)
        .filter(|s| !s.is_empty())
    {
        lines.push(format!("Error: {err}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_markdown_frontmatter_and_json_issues() {
        let md = "---\nid: 142\ntitle: Fix empty clamp\ndepends_on: [101, 102]\npaths: [src/math.py]\n---\nclamp([]) raises ValueError instead of returning [].\n";
        let issue = parse_issue_markdown(md, "fallback");
        assert_eq!(issue.id, "142");
        assert_eq!(issue.title, "Fix empty clamp");
        assert_eq!(issue.depends_on, vec!["101", "102"]);
        assert_eq!(issue.explicit_paths, vec!["src/math.py"]);
        assert!(issue.body.contains("clamp([])"));

        let j = parse_json(r#"{"id":167,"title":"Bug","body":"details"}"#).unwrap();
        let parsed = parse_issue_json(&j, "x").unwrap();
        assert_eq!(parsed.id, "167");
        assert_eq!(parsed.title, "Bug");
    }

    #[test]
    fn rejects_duplicate_ids_and_dependency_cycles() {
        let dup = vec![
            BacklogIssue {
                id: "1".into(),
                title: "a".into(),
                body: "a".into(),
                depends_on: vec![],
                explicit_paths: vec![],
            },
            BacklogIssue {
                id: "1".into(),
                title: "b".into(),
                body: "b".into(),
                depends_on: vec![],
                explicit_paths: vec![],
            },
        ];
        assert!(validate_issue_graph(&dup)
            .unwrap_err()
            .to_string()
            .contains("duplicate"));

        let cycle = vec![
            BacklogIssue {
                id: "a".into(),
                title: "a".into(),
                body: "a".into(),
                depends_on: vec!["b".into()],
                explicit_paths: vec![],
            },
            BacklogIssue {
                id: "b".into(),
                title: "b".into(),
                body: "b".into(),
                depends_on: vec!["a".into()],
                explicit_paths: vec![],
            },
        ];
        assert!(validate_issue_graph(&cycle)
            .unwrap_err()
            .to_string()
            .contains("cycle"));
    }

    #[test]
    fn detects_duplicates_and_shared_file_dependencies() {
        let issues = vec![
            BacklogIssue {
                id: "1".into(),
                title: "clamp raises on empty input list".into(),
                body: "clamp empty input list raises ValueError".into(),
                depends_on: vec![],
                explicit_paths: vec![],
            },
            BacklogIssue {
                id: "2".into(),
                title: "clamp raises on empty input list".into(),
                body: "calling clamp on empty input list raises ValueError".into(),
                depends_on: vec![],
                explicit_paths: vec![],
            },
            BacklogIssue {
                id: "3".into(),
                title: "sort reverses negative floats".into(),
                body: "negative floats are reversed by sort".into(),
                depends_on: vec![],
                explicit_paths: vec![],
            },
        ];
        let paths = vec![
            vec!["src/math.py".into()],
            vec!["src/math.py".into()],
            vec!["src/math.py".into()],
        ];
        let (dups, deps) = analyze_backlog(&issues, &paths);
        assert_eq!(dups.get("2").map(String::as_str), Some("1"));
        assert!(!dups.contains_key("3"));
        assert_eq!(deps.get("3"), Some(&vec!["1".to_owned()]));
    }
}
