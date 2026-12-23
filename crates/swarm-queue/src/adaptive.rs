//! Zero-token static structural router for scoped goals.
//!
//! Eliminates the LLM planner call when static codebase analysis and goal-text
//! analysis already prove whether candidate files are coupled (run 1 worker, or
//! contract-first waves) or cleanly separable (deterministic N-way parallel
//! partition).

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use crate::assist::MemorySummary;
use crate::cochange::CoChangeGraph;
use crate::intent::{defined_name, is_source};
use crate::json::json_escape;
use crate::process::git_command;
use crate::worker_git::read_tree_file;
use swarm_core::tasks::SlicedTask;

/// Largest source file read for static coupling analysis (2 MiB).
const MAX_SOURCE_BYTES: u64 = 2 * 1024 * 1024;
/// Minimum edge weight (in 0..=1000) that joins two files into one component.
const COMPONENT_EDGE_THRESHOLD: u32 = 400;
/// Minimum historical co-change confidence queried from [`CoChangeGraph`].
const MIN_COCHANGE_CONFIDENCE: f64 = 0.40;
/// Caution weight for pairs of hot conflict files from run memory (informational;
/// stays below [`COMPONENT_EDGE_THRESHOLD`] so it surfaces caution without
/// falsely collapsing separable files).
const HOT_CONFLICT_CAUTION_WEIGHT: u32 = 250;

/// One directed coupling signal between two candidate files.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CouplingEdge {
    pub from: String,
    pub to: String,
    pub reason: String,
    /// Coupling weight in `0..=1000` (integer milli-units so types implement `Eq`).
    pub weight_milli: u32,
}

/// Deterministic routing decision produced with zero LLM planner tokens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StaticRouting {
    SingleWorker {
        reason: String,
    },
    StaticParallel {
        groups: Vec<Vec<String>>,
        reason: String,
    },
    ContractFirstParallel {
        hub_files: Vec<String>,
        groups: Vec<Vec<String>>,
        reason: String,
    },
}

/// Full static coupling analysis report for a scoped goal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CouplingReport {
    pub files: Vec<String>,
    pub edges: Vec<CouplingEdge>,
    pub components: Vec<Vec<String>>,
    pub coupling_score_pct: u8,
    pub goal_coupled: bool,
    pub goal_coupling_reasons: Vec<String>,
    pub decision: StaticRouting,
}

impl CouplingReport {
    /// Serialize the coupling report as compact, deterministic JSON.
    pub fn to_json(&self) -> String {
        let files_json = json_string_array(&self.files);
        let edges_json: Vec<String> = self
            .edges
            .iter()
            .map(|e| {
                format!(
                    "{{\"from\":\"{}\",\"to\":\"{}\",\"reason\":\"{}\",\"weight_milli\":{}}}",
                    json_escape(&e.from),
                    json_escape(&e.to),
                    json_escape(&e.reason),
                    e.weight_milli
                )
            })
            .collect();
        let components_json: Vec<String> = self
            .components
            .iter()
            .map(|c| json_string_array(c))
            .collect();
        let reasons_json = json_string_array(&self.goal_coupling_reasons);
        let decision_json = match &self.decision {
            StaticRouting::SingleWorker { reason } => format!(
                "{{\"kind\":\"single_worker\",\"reason\":\"{}\"}}",
                json_escape(reason)
            ),
            StaticRouting::StaticParallel { groups, reason } => {
                let groups_json: Vec<String> =
                    groups.iter().map(|g| json_string_array(g)).collect();
                format!(
                    "{{\"kind\":\"static_parallel\",\"groups\":[{}],\"reason\":\"{}\"}}",
                    groups_json.join(","),
                    json_escape(reason)
                )
            }
            StaticRouting::ContractFirstParallel {
                hub_files,
                groups,
                reason,
            } => {
                let hubs_json = json_string_array(hub_files);
                let groups_json: Vec<String> =
                    groups.iter().map(|g| json_string_array(g)).collect();
                format!(
                    "{{\"kind\":\"contract_first_parallel\",\"hub_files\":{},\"groups\":[{}],\"reason\":\"{}\"}}",
                    hubs_json,
                    groups_json.join(","),
                    json_escape(reason)
                )
            }
        };
        format!(
            "{{\"files\":{},\"edges\":[{}],\"components\":[{}],\"coupling_score_pct\":{},\"goal_coupled\":{},\"goal_coupling_reasons\":{},\"decision\":{}}}",
            files_json,
            edges_json.join(","),
            components_json.join(","),
            self.coupling_score_pct,
            self.goal_coupled,
            reasons_json,
            decision_json
        )
    }

    /// Render a human-readable summary of the coupling analysis and decision.
    pub fn render(&self) -> String {
        let mut out = String::new();
        match &self.decision {
            StaticRouting::SingleWorker { reason } => {
                out.push_str(&format!("Static routing: single-worker ({reason})\n"));
            }
            StaticRouting::StaticParallel { groups, reason } => {
                out.push_str(&format!(
                    "Static routing: static-parallel across {} groups ({reason})\n",
                    groups.len()
                ));
            }
            StaticRouting::ContractFirstParallel {
                hub_files,
                groups,
                reason,
            } => {
                out.push_str(&format!(
                    "Static routing: contract-first-parallel (hubs: {}, {} worker groups; {reason})\n",
                    hub_files.join(", "),
                    groups.len()
                ));
            }
        }
        out.push_str(&format!(
            "  files: {}, components: {}, coupling score: {}%, goal coupled: {}\n",
            self.files.len(),
            self.components.len(),
            self.coupling_score_pct,
            self.goal_coupled
        ));
        if !self.edges.is_empty() {
            out.push_str("  codebase edges:\n");
            for edge in &self.edges {
                out.push_str(&format!(
                    "    {} -> {} (weight {}): {}\n",
                    edge.from, edge.to, edge.weight_milli, edge.reason
                ));
            }
        }
        if !self.goal_coupling_reasons.is_empty() {
            out.push_str("  goal coupling signals:\n");
            for reason in &self.goal_coupling_reasons {
                out.push_str(&format!("    - {reason}\n"));
            }
        }
        match &self.decision {
            StaticRouting::StaticParallel { groups, .. } => {
                out.push_str("  groups:\n");
                for (idx, group) in groups.iter().enumerate() {
                    out.push_str(&format!("    part-{}: {}\n", idx + 1, group.join(", ")));
                }
            }
            StaticRouting::ContractFirstParallel {
                hub_files, groups, ..
            } => {
                out.push_str(&format!("  hub files: {}\n", hub_files.join(", ")));
                out.push_str("  groups:\n");
                for (idx, group) in groups.iter().enumerate() {
                    out.push_str(&format!("    part-{}: {}\n", idx + 1, group.join(", ")));
                }
            }
            StaticRouting::SingleWorker { .. } => {}
        }
        out
    }
}

fn json_string_array(items: &[String]) -> String {
    let parts: Vec<String> = items
        .iter()
        .map(|s| format!("\"{}\"", json_escape(s)))
        .collect();
    format!("[{}]", parts.join(","))
}

/// Analyze candidate `files` and `goal` to determine with zero LLM tokens
/// whether the goal should run on one worker, split deterministically into
/// parallel groups, or run a contract-first wave before parallel groups.
pub fn analyze_static_routing(
    repo: &Path,
    goal: &str,
    files: &[String],
    max_tasks: usize,
    contract_first: bool,
    memory_dir: Option<&Path>,
) -> CouplingReport {
    let norm_files = normalize_unique_files(files);
    if norm_files.len() <= 1 {
        let reason = if norm_files.is_empty() {
            "no candidate files".to_owned()
        } else {
            "single candidate file requires no split".to_owned()
        };
        let components = if norm_files.is_empty() {
            Vec::new()
        } else {
            vec![norm_files.clone()]
        };
        return CouplingReport {
            files: norm_files,
            edges: Vec::new(),
            components,
            coupling_score_pct: 100,
            goal_coupled: false,
            goal_coupling_reasons: Vec::new(),
            decision: StaticRouting::SingleWorker { reason },
        };
    }
    if max_tasks <= 1 {
        let components = vec![norm_files.clone()];
        return CouplingReport {
            files: norm_files,
            edges: Vec::new(),
            components,
            coupling_score_pct: 0,
            goal_coupled: false,
            goal_coupling_reasons: Vec::new(),
            decision: StaticRouting::SingleWorker {
                reason: "max_tasks is 1; running single worker".to_owned(),
            },
        };
    }

    // 1. Codebase layer: safely read candidate files, extract top-level public
    //    symbols, check cross-file imports & symbol references, query Git
    //    co-change history, and surface hot-conflict caution from run memory.
    let sources: Vec<Option<String>> = norm_files
        .iter()
        .map(|path| read_candidate_source(repo, path))
        .collect();
    let defined_symbols: Vec<BTreeSet<String>> = norm_files
        .iter()
        .zip(&sources)
        .map(|(path, src)| {
            src.as_deref()
                .map(|text| extract_top_level_symbols(path, text))
                .unwrap_or_default()
        })
        .collect();
    let stripped_codes: Vec<String> = norm_files
        .iter()
        .zip(&sources)
        .map(|(path, src)| {
            src.as_deref()
                .map(|text| strip_comments_and_strings(text, path_ext(path)))
                .unwrap_or_default()
        })
        .collect();
    let referenced_idents: Vec<BTreeSet<String>> = stripped_codes
        .iter()
        .map(|code| extract_identifiers(code))
        .collect();

    let mut edges: Vec<CouplingEdge> = Vec::new();

    // Cross-file imports (weight 900) and symbol references (weight 800).
    for (j, file_b) in norm_files.iter().enumerate() {
        let Some(src_b) = sources[j].as_deref() else {
            continue;
        };
        let ext_b = path_ext(file_b);
        for (i, file_a) in norm_files.iter().enumerate() {
            if i == j {
                continue;
            }
            if let Some(import_reason) = detect_import_edge(file_a, src_b, ext_b) {
                edges.push(CouplingEdge {
                    from: file_b.clone(),
                    to: file_a.clone(),
                    reason: import_reason,
                    weight_milli: 900,
                });
            }
            let shared: Vec<&str> = defined_symbols[i]
                .iter()
                .filter(|sym| {
                    referenced_idents[j].contains(sym.as_str())
                        && !defined_symbols[j].contains(sym.as_str())
                })
                .map(String::as_str)
                .collect();
            if !shared.is_empty() {
                let preview: Vec<&str> = shared.iter().copied().take(3).collect();
                let suffix = if shared.len() > 3 { ", ..." } else { "" };
                edges.push(CouplingEdge {
                    from: file_b.clone(),
                    to: file_a.clone(),
                    reason: format!(
                        "references symbols from {}: {}{suffix}",
                        base_name(file_a),
                        preview.join(", ")
                    ),
                    weight_milli: 800,
                });
            }
        }
    }

    // Historical Git co-change layer (confidence >= 0.40 -> (conf * 600.0) as u32).
    let file_set: BTreeSet<&str> = norm_files.iter().map(String::as_str).collect();
    if let Ok(graph) = CoChangeGraph::load_or_build(repo) {
        for file in &norm_files {
            for neighbor in graph.neighbors(file, MIN_COCHANGE_CONFIDENCE, 32) {
                if neighbor.path != *file && file_set.contains(neighbor.path.as_str()) {
                    let weight = ((neighbor.confidence.clamp(0.0, 1.0)) * 600.0) as u32;
                    edges.push(CouplingEdge {
                        from: file.clone(),
                        to: neighbor.path.clone(),
                        reason: format!(
                            "historical co-change (confidence {:.2}, {} commits)",
                            neighbor.confidence, neighbor.co_count
                        ),
                        weight_milli: weight.min(1000),
                    });
                }
            }
        }
    }

    // Run-memory hot conflict caution metadata.
    if let Some(mem_dir) = memory_dir {
        let summary = MemorySummary::load(mem_dir);
        let hot_map: BTreeMap<String, u32> = summary
            .hot_files(2, 64)
            .into_iter()
            .filter(|(p, _)| file_set.contains(p.as_str()))
            .collect();
        let hot_candidates: Vec<(&String, u32)> = norm_files
            .iter()
            .filter_map(|f| hot_map.get(f).map(|&count| (f, count)))
            .collect();
        if hot_candidates.len() >= 2 {
            for (idx_a, &(fa, ca)) in hot_candidates.iter().enumerate() {
                for &(fb, cb) in &hot_candidates[idx_a + 1..] {
                    edges.push(CouplingEdge {
                        from: fa.clone(),
                        to: fb.clone(),
                        reason: format!(
                            "caution: both are hot conflict files in run memory ({ca}x, {cb}x)"
                        ),
                        weight_milli: HOT_CONFLICT_CAUTION_WEIGHT,
                    });
                }
            }
        }
    }

    // 2. Goal-text coupling layer.
    let goal_coupling_reasons = analyze_goal_coupling(goal, &norm_files, &defined_symbols);
    let goal_coupled = !goal_coupling_reasons.is_empty();

    // 3. Connected components over codebase edges with weight >= 400.
    let components = connected_components(&norm_files, &edges, COMPONENT_EDGE_THRESHOLD);
    let coupling_score_pct =
        compute_coupling_score_pct(norm_files.len(), &components, goal_coupled);

    // 4. Conservative routing decision.
    let decision = if components.len() == 1 || goal_coupled {
        let reason = summarize_coupling_reason(&edges, &goal_coupling_reasons, components.len());
        if contract_first && norm_files.len() >= 2 {
            let (hub_files, groups) =
                partition_contract_first(&norm_files, &edges, max_tasks.max(1));
            StaticRouting::ContractFirstParallel {
                hub_files,
                groups,
                reason,
            }
        } else {
            StaticRouting::SingleWorker { reason }
        }
    } else {
        let groups = cap_groups(&components, max_tasks);
        let reason = format!(
            "{} independent file groups ({} connected components, 0 goal-coupling signals)",
            groups.len(),
            components.len()
        );
        StaticRouting::StaticParallel { groups, reason }
    };

    CouplingReport {
        files: norm_files,
        edges,
        components,
        coupling_score_pct,
        goal_coupled,
        goal_coupling_reasons,
        decision,
    }
}

/// Build deterministic [`SlicedTask`] entries (`part-1`, `part-2`, ...) with
/// plain `Target files:\n- <path>` blocks compatible with both
/// `crate::goal::routing::route` and unscoped `crate::goal::write_sliced_tasks`.
pub fn build_static_tasks(objective: &str, groups: &[Vec<String>]) -> Vec<SlicedTask> {
    let clean_objective = sanitize_objective_for_routing(objective.trim());
    let mut tasks = Vec::new();
    let mut part_num = 0usize;
    for group in groups {
        let paths = normalize_unique_files(group);
        if paths.is_empty() {
            continue;
        }
        part_num += 1;
        let mut prompt = String::new();
        prompt.push_str(
            "Implement only the portion of the goal that applies to your target files.\n",
        );
        if !clean_objective.is_empty() {
            prompt.push_str("\nGoal:\n");
            prompt.push_str(&clean_objective);
            prompt.push('\n');
        }
        prompt.push_str("\nTarget files:\n");
        for path in &paths {
            prompt.push_str("- ");
            prompt.push_str(path);
            prompt.push('\n');
        }
        tasks.push(SlicedTask {
            name: format!("part-{part_num}"),
            depends_on: Vec::new(),
            model: None,
            prompt,
        });
    }
    tasks
}

fn sanitize_objective_for_routing(objective: &str) -> String {
    let mut lines: Vec<String> = Vec::new();
    let mut in_fence: Option<(char, usize)> = None;
    for line in objective.lines() {
        let trimmed = line.trim();
        if let Some((mark, len)) = in_fence {
            let run = trimmed.chars().take_while(|&c| c == mark).count();
            if run >= len && trimmed[run..].trim().is_empty() {
                in_fence = None;
            }
            lines.push(line.to_owned());
            continue;
        }
        if let Some(mark) = trimmed.chars().next().filter(|c| matches!(c, '`' | '~')) {
            let len = trimmed.chars().take_while(|&c| c == mark).count();
            if len >= 3 {
                in_fence = Some((mark, len));
                lines.push(line.to_owned());
                continue;
            }
        }
        // Prevent a literal "Target files:" line inside the objective from
        // colliding with the single authoritative Target files section below.
        if trimmed == "Target files:" {
            lines.push("Requested files:".to_owned());
        } else {
            lines.push(line.to_owned());
        }
    }
    if let Some((mark, len)) = in_fence {
        lines.push(mark.to_string().repeat(len));
    }
    lines.join("\n")
}

// ---------------------------------------------------------------------------
// File reading & path helpers
// ---------------------------------------------------------------------------

fn normalize_unique_files(files: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for raw in files {
        let norm = raw.trim().strip_prefix("./").unwrap_or(raw.trim());
        if !norm.is_empty() && seen.insert(norm.to_owned()) {
            out.push(norm.to_owned());
        }
    }
    out
}

fn is_safe_rel_path(path: &str) -> bool {
    !path.is_empty()
        && !path.starts_with('/')
        && !path.starts_with('-')
        && !path.chars().any(char::is_control)
        && !path.split('/').any(|part| part == "..")
}

fn read_candidate_source(repo: &Path, path: &str) -> Option<String> {
    if !is_safe_rel_path(path) {
        return None;
    }
    let spec = format!("HEAD:{path}");
    if let Ok(out) = git_command(repo)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .args(["show", &spec])
        .output()
    {
        if out.status.success() && out.stdout.len() as u64 <= MAX_SOURCE_BYTES {
            return Some(String::from_utf8_lossy(&out.stdout).into_owned());
        }
    }
    // Fallback for untracked/new files: read through worker_git::read_tree_file,
    // which verifies every directory component and never follows symlinks.
    let bytes = read_tree_file(repo, path, MAX_SOURCE_BYTES).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

fn base_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn path_ext(path: &str) -> &str {
    Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
}

fn module_stem(path: &str) -> Option<&str> {
    let base = base_name(path);
    let stem = base.rsplit_once('.').map_or(base, |(s, _)| s);
    let resolved = if matches!(stem, "mod" | "lib" | "index" | "__init__") {
        let parent = path.rsplit_once('/').map(|(p, _)| p)?;
        parent.rsplit('/').next()?
    } else {
        stem
    };
    (resolved.len() >= 2 && resolved != "main").then_some(resolved)
}

// ---------------------------------------------------------------------------
// Codebase layer: symbol extraction & import detection
// ---------------------------------------------------------------------------

fn extract_top_level_symbols(path: &str, source: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    if !is_source(path) {
        return out;
    }
    let ext = path_ext(path);
    let mut skip_cfg_test = false;
    let mut cfg_test_brace_depth: usize = 0;
    let mut cfg_test_opened = false;

    for raw_line in source.lines() {
        let trimmed = raw_line.trim();
        if ext == "rs" {
            if skip_cfg_test {
                for ch in trimmed.chars() {
                    match ch {
                        '{' => {
                            cfg_test_brace_depth += 1;
                            cfg_test_opened = true;
                        }
                        '}' => {
                            cfg_test_brace_depth = cfg_test_brace_depth.saturating_sub(1);
                            if cfg_test_opened && cfg_test_brace_depth == 0 {
                                skip_cfg_test = false;
                                cfg_test_opened = false;
                            }
                        }
                        _ => {}
                    }
                }
                continue;
            }
            if trimmed == "#[cfg(test)]" {
                skip_cfg_test = true;
                cfg_test_brace_depth = 0;
                cfg_test_opened = false;
                continue;
            }
        }

        // Top-level definitions start at column 0.
        if raw_line.starts_with(' ') || raw_line.starts_with('\t') || trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with("//")
            || trimmed.starts_with('#')
            || trimmed.starts_with("/*")
            || trimmed.starts_with('*')
        {
            continue;
        }

        let candidate: Option<&str> = match ext {
            "rs" => {
                if !(trimmed.starts_with("pub ") || trimmed.starts_with("pub("))
                    || is_rust_mod_decl(trimmed)
                {
                    None
                } else {
                    defined_name(trimmed)
                }
            }
            "swift" => {
                if trimmed.starts_with("private ")
                    || trimmed.starts_with("fileprivate ")
                    || is_swift_extension_decl(trimmed)
                {
                    None
                } else {
                    defined_name(trimmed)
                }
            }
            "py" => {
                if trimmed.starts_with("def ")
                    || trimmed.starts_with("async def ")
                    || trimmed.starts_with("class ")
                {
                    defined_name(trimmed).filter(|name| !name.starts_with('_'))
                } else {
                    None
                }
            }
            "js" | "jsx" | "ts" | "tsx" | "mjs" | "cjs" | "mts" | "cts" => {
                if trimmed.starts_with("export ")
                    || trimmed.starts_with("function ")
                    || trimmed.starts_with("async function ")
                    || trimmed.starts_with("class ")
                    || trimmed.starts_with("const ")
                    || trimmed.starts_with("interface ")
                    || trimmed.starts_with("type ")
                {
                    defined_name(trimmed)
                } else {
                    None
                }
            }
            "go" => {
                if (trimmed.starts_with("func ") && !trimmed.starts_with("func ("))
                    || trimmed.starts_with("type ")
                {
                    defined_name(trimmed)
                } else {
                    None
                }
            }
            _ => defined_name(trimmed),
        };

        if let Some(name) = candidate {
            if name.len() >= 4 && !is_generic_symbol(name) {
                out.insert(name.to_owned());
            }
        }
    }
    out
}

fn is_rust_mod_decl(trimmed: &str) -> bool {
    let rest = if let Some(after) = trimmed.strip_prefix("pub ") {
        after.trim_start()
    } else if let Some(after) = trimmed.strip_prefix("pub(") {
        after.split_once(')').map_or("", |(_, r)| r.trim_start())
    } else {
        trimmed
    };
    rest.starts_with("mod ")
}

fn is_swift_extension_decl(trimmed: &str) -> bool {
    let mut rest = trimmed;
    for prefix in [
        "public ",
        "internal ",
        "open ",
        "private ",
        "fileprivate ",
        "nonisolated ",
    ] {
        if let Some(after) = rest.strip_prefix(prefix) {
            rest = after.trim_start();
        }
    }
    rest.starts_with("extension ")
}

fn strip_comments_and_strings(source: &str, ext: &str) -> String {
    let hash_comments = matches!(ext, "py" | "rb" | "sh");
    let single_quote_strings = matches!(
        ext,
        "py" | "js" | "jsx" | "ts" | "tsx" | "mjs" | "cjs" | "mts" | "cts" | "rb" | "sh"
    );
    let bytes = source.as_bytes();
    let mut out = String::with_capacity(source.len());
    let mut i = 0;
    let mut in_block_comment = false;

    while i < bytes.len() {
        if in_block_comment {
            if i + 1 < bytes.len() && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                in_block_comment = false;
                out.push(' ');
                i += 2;
            } else {
                if bytes[i] == b'\n' {
                    out.push('\n');
                }
                i += 1;
            }
            continue;
        }

        let b = bytes[i];
        if !hash_comments && i + 1 < bytes.len() && b == b'/' && bytes[i + 1] == b'/' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if !hash_comments && i + 1 < bytes.len() && b == b'/' && bytes[i + 1] == b'*' {
            in_block_comment = true;
            out.push(' ');
            i += 2;
            continue;
        }
        if hash_comments && b == b'#' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'"' || (single_quote_strings && b == b'\'') {
            let quote = b;
            out.push(' ');
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    let next_len = source[i + 1..].chars().next().map_or(1, char::len_utf8);
                    i += 1 + next_len;
                    continue;
                }
                let cur = bytes[i];
                if cur == quote {
                    i += 1;
                    break;
                }
                if cur == b'\n' {
                    out.push('\n');
                }
                i += source[i..].chars().next().map_or(1, char::len_utf8);
            }
            continue;
        }

        let ch = source[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn extract_identifiers(code: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for tok in code.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')) {
        if tok.len() >= 4
            && tok
                .as_bytes()
                .first()
                .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_')
        {
            out.insert(tok.to_owned());
        }
    }
    out
}

fn detect_import_edge(target_path: &str, src_b: &str, ext_b: &str) -> Option<String> {
    let target_base = base_name(target_path);
    let stem = module_stem(target_path);

    for raw_line in src_b.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty()
            || trimmed.starts_with("//")
            || trimmed.starts_with("/*")
            || trimmed.starts_with('*')
        {
            continue;
        }
        match ext_b {
            "rs" => {
                let Some(stem) = stem else {
                    continue;
                };
                let code = trimmed.split("//").next().unwrap_or(trimmed).trim();
                for prefix in ["crate::", "super::", "self::"] {
                    let needle = format!("{prefix}{stem}");
                    if has_ident_path_token(code, &needle) {
                        return Some(format!("imports `{needle}` ({target_path})"));
                    }
                }
                let mod_decl = format!("mod {stem};");
                if code == mod_decl
                    || code.ends_with(&format!(" {mod_decl}"))
                    || code.starts_with(&format!("{mod_decl} "))
                {
                    return Some(format!("declares `mod {stem}` ({target_path})"));
                }
            }
            "py" => {
                let Some(stem) = stem else {
                    continue;
                };
                let code = trimmed.split('#').next().unwrap_or(trimmed).trim();
                if let Some(rest) = code.strip_prefix("from ") {
                    if let Some((module_part, _)) = rest.split_once(" import ") {
                        let module_part = module_part.trim().trim_start_matches('.');
                        if module_part == stem || module_part.ends_with(&format!(".{stem}")) {
                            return Some(format!("imports `{stem}` ({target_path})"));
                        }
                    }
                } else if let Some(rest) = code.strip_prefix("import ") {
                    for item in rest.split(',') {
                        let name = item.split_whitespace().next().unwrap_or("");
                        if name == stem || name.ends_with(&format!(".{stem}")) {
                            return Some(format!("imports `{stem}` ({target_path})"));
                        }
                    }
                }
            }
            "js" | "jsx" | "ts" | "tsx" | "mjs" | "cjs" | "mts" | "cts" => {
                let Some(stem) = stem else {
                    continue;
                };
                let code = trimmed.split("//").next().unwrap_or(trimmed);
                if !(code.contains("import")
                    || code.contains("export")
                    || code.contains("require("))
                {
                    continue;
                }
                for lit in extract_quoted_literals(code) {
                    if js_import_matches(&lit, stem) {
                        return Some(format!("imports `{lit}` ({target_path})"));
                    }
                }
            }
            "c" | "h" | "cc" | "cpp" | "hpp" | "m" | "mm" => {
                if let Some(rest) = trimmed.strip_prefix("#include") {
                    let rest = rest.trim();
                    let quoted = rest
                        .strip_prefix('"')
                        .and_then(|s| s.split_once('"').map(|(p, _)| p))
                        .or_else(|| {
                            rest.strip_prefix('<')
                                .and_then(|s| s.split_once('>').map(|(p, _)| p))
                        });
                    if let Some(inc) = quoted {
                        if inc == target_base || inc.ends_with(&format!("/{target_base}")) {
                            return Some(format!("includes `{inc}` ({target_path})"));
                        }
                    }
                }
            }
            "go" => {
                let Some((dir_a, _)) = target_path.rsplit_once('/') else {
                    continue;
                };
                let pkg = dir_a.rsplit('/').next().unwrap_or(dir_a);
                if pkg.len() < 2 {
                    continue;
                }
                let code = trimmed.split("//").next().unwrap_or(trimmed).trim();
                for lit in extract_quoted_literals(code) {
                    if lit == dir_a || lit.ends_with(&format!("/{dir_a}")) {
                        return Some(format!("imports Go package `{lit}` ({target_path})"));
                    }
                }
            }
            _ => {}
        }
    }
    None
}

fn has_ident_path_token(line: &str, needle: &str) -> bool {
    let bytes = line.as_bytes();
    let mut start = 0;
    while let Some(pos) = line[start..].find(needle) {
        let abs = start + pos;
        let end = abs + needle.len();
        let left_ok = abs == 0 || !is_ident_byte(bytes[abs - 1]);
        let right_ok = end == bytes.len() || !is_ident_byte(bytes[end]);
        if left_ok && right_ok {
            return true;
        }
        start = abs + line[abs..].chars().next().map_or(1, char::len_utf8);
    }
    false
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn extract_quoted_literals(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if matches!(bytes[i], b'"' | b'\'') {
            let q = bytes[i];
            i += 1;
            let start = i;
            while i < bytes.len() && bytes[i] != q {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    let next_len = line[i + 1..].chars().next().map_or(1, char::len_utf8);
                    i += 1 + next_len;
                    continue;
                }
                i += line[i..].chars().next().map_or(1, char::len_utf8);
            }
            if i < bytes.len() {
                out.push(line[start..i].to_owned());
                i += 1;
            }
        } else {
            i += 1;
        }
    }
    out
}

fn js_import_matches(specifier: &str, stem: &str) -> bool {
    let cleaned = specifier.trim_end_matches('/');
    let stripped = cleaned
        .strip_suffix(".ts")
        .or_else(|| cleaned.strip_suffix(".tsx"))
        .or_else(|| cleaned.strip_suffix(".js"))
        .or_else(|| cleaned.strip_suffix(".jsx"))
        .or_else(|| cleaned.strip_suffix(".mjs"))
        .or_else(|| cleaned.strip_suffix(".cjs"))
        .or_else(|| cleaned.strip_suffix(".mts"))
        .or_else(|| cleaned.strip_suffix(".cts"))
        .or_else(|| cleaned.strip_suffix("/index"))
        .unwrap_or(cleaned);
    stripped == format!("./{stem}")
        || stripped == format!("../{stem}")
        || stripped.ends_with(&format!("/{stem}"))
}

// ---------------------------------------------------------------------------
// Goal-text coupling layer
// ---------------------------------------------------------------------------

const GOAL_BRIDGE_PHRASES: &[&str] = &[
    "used by",
    "used to",
    "using it",
    "using that",
    "calling ",
    "calls ",
    "call the new",
    "depends on",
    "rely on",
    "built on",
    "wired into",
    "integrate into",
    "from the new",
    "into json",
    "into a json",
    "to json",
    "delegate to",
    "shared interface",
    "shared contract",
    "must get its",
    "must build its",
    "must make its",
    "must call",
    "must use",
    "must delegate",
];

fn analyze_goal_coupling(
    goal: &str,
    files: &[String],
    defined_symbols: &[BTreeSet<String>],
) -> Vec<String> {
    let mut reasons = Vec::new();
    let mut seen = BTreeSet::new();
    let mut push_reason = |r: String| {
        if seen.insert(r.clone()) {
            reasons.push(r);
        }
    };

    let goal_norm_lower = goal
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();

    // 1. Explicit cross-part dependency bridge phrases.
    for &phrase in GOAL_BRIDGE_PHRASES {
        if contains_phrase(&goal_norm_lower, phrase) {
            push_reason(format!("goal phrase '{}'", phrase.trim()));
        }
    }
    if has_pass_to_pattern(&goal_norm_lower) {
        push_reason("goal phrase 'pass ... to'".to_owned());
    }

    // 2. Clause-level file attribution & cross-file identifier overlap.
    let clauses = attribute_goal_clauses(goal, files);
    let mut backtick_files: BTreeMap<String, BTreeSet<usize>> = BTreeMap::new();
    let mut declared_by_file: Vec<BTreeSet<String>> = vec![BTreeSet::new(); files.len()];
    let mut words_by_file: Vec<BTreeSet<String>> = vec![BTreeSet::new(); files.len()];
    let file_name_tokens: BTreeSet<String> = files
        .iter()
        .flat_map(|f| [f.clone(), base_name(f).to_owned()])
        .collect();

    // Candidate file PascalCase stems (e.g., SeededRandom.swift -> SeededRandom)
    // plus codebase top-level symbols for cross-section detection.
    let mut domain_symbols: Vec<BTreeSet<String>> = defined_symbols.to_vec();
    for (idx, file) in files.iter().enumerate() {
        if let Some(stem) = module_stem(file) {
            if stem.len() >= 4
                && stem.as_bytes().first().is_some_and(u8::is_ascii_uppercase)
                && !is_generic_symbol(stem)
            {
                domain_symbols[idx].insert(stem.to_owned());
            }
        }
    }

    for (f_idx, clause) in &clauses {
        // 2a. Backtick-quoted identifiers.
        for ident in extract_backtick_identifiers(clause) {
            if file_name_tokens.contains(&ident)
                || ident.len() < 3
                || is_trivial_backtick_token(&ident)
            {
                continue;
            }
            backtick_files.entry(ident).or_default().insert(*f_idx);
        }

        // 2b. Explicit Rust module path reference (`crate::<stem>::`, `super::<stem>::`).
        for (other_idx, other_file) in files.iter().enumerate() {
            if other_idx == *f_idx {
                continue;
            }
            if let Some(stem) = module_stem(other_file) {
                for prefix in ["crate::", "super::"] {
                    let needle = format!("{prefix}{stem}::");
                    if clause.contains(&needle) {
                        push_reason(format!(
                            "goal references `{needle}` ({}) in section for {}",
                            base_name(other_file),
                            base_name(&files[*f_idx])
                        ));
                    }
                }
            }
        }

        // Collect identifiers outside literal candidate filenames in this clause.
        let clause_no_filenames = strip_candidate_filenames(clause, files);
        let words = extract_identifiers(&clause_no_filenames);
        words_by_file[*f_idx].extend(words);
        declared_by_file[*f_idx].extend(extract_goal_declared_symbols(clause));
    }

    // 2a check: same backtick-quoted identifier across >= 2 different files.
    for (ident, f_set) in backtick_files {
        if f_set.len() >= 2 {
            let names: Vec<&str> = f_set.iter().map(|&i| base_name(&files[i])).collect();
            push_reason(format!(
                "shared backtick symbol `{ident}` across {}",
                names.join(" and ")
            ));
        }
    }

    // 2c check: existing codebase symbol / PascalCase type from file A mentioned
    // in file B's section.
    for (i, syms_a) in domain_symbols.iter().enumerate() {
        for (j, words_b) in words_by_file.iter().enumerate() {
            if i == j {
                continue;
            }
            for sym in syms_a {
                if words_b.contains(sym) && !domain_symbols[j].contains(sym) {
                    push_reason(format!(
                        "goal references '{}' from {} in section for {}",
                        sym,
                        base_name(&files[i]),
                        base_name(&files[j])
                    ));
                }
            }
        }
    }

    // 2d check: newly declared API symbol in file A's section referenced in
    // file B's section.
    for (i, decls_a) in declared_by_file.iter().enumerate() {
        for (j, words_b) in words_by_file.iter().enumerate() {
            if i == j {
                continue;
            }
            for sym in decls_a {
                if words_b.contains(sym) && !declared_by_file[j].contains(sym) {
                    push_reason(format!(
                        "goal references new API '{}' from {} in section for {}",
                        sym,
                        base_name(&files[i]),
                        base_name(&files[j])
                    ));
                }
            }
        }
    }

    reasons
}

fn contains_phrase(haystack_lower: &str, phrase: &str) -> bool {
    let bytes = haystack_lower.as_bytes();
    let trimmed_right_space = phrase.ends_with(' ');
    let mut start = 0;
    while let Some(pos) = haystack_lower[start..].find(phrase) {
        let abs = start + pos;
        let end = abs + phrase.len();
        let left_ok = abs == 0 || !is_ident_byte(bytes[abs - 1]);
        let right_ok = trimmed_right_space || end == bytes.len() || !is_ident_byte(bytes[end]);
        if left_ok && right_ok {
            return true;
        }
        start = abs
            + haystack_lower[abs..]
                .chars()
                .next()
                .map_or(1, char::len_utf8);
    }
    false
}

fn has_pass_to_pattern(goal_lower: &str) -> bool {
    for sentence in goal_lower.split(['.', ';', '!', '?', '\n']) {
        let words: Vec<&str> = sentence
            .split_whitespace()
            .map(|w| w.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '_'))
            .filter(|w| !w.is_empty())
            .collect();
        for (i, &w) in words.iter().enumerate() {
            if w != "pass" {
                continue;
            }
            let next = words.get(i + 1).copied().unwrap_or("");
            if matches!(
                next,
                "" | "rate" | "rates" | "test" | "tests" | "existing" | "gate" | "checks" | "all"
            ) {
                continue;
            }
            let max_end = (i + 7).min(words.len());
            if words[(i + 2).min(max_end)..max_end].contains(&"to") {
                return true;
            }
        }
    }
    false
}

fn attribute_goal_clauses(goal: &str, files: &[String]) -> Vec<(usize, String)> {
    let mut result = Vec::new();
    let mut current_file: Option<usize> = None;

    for sentence in split_goal_sentences(goal) {
        let mentioned = mentioned_files_in_text(&sentence, files);
        match mentioned.as_slice() {
            [only] => {
                current_file = Some(*only);
                result.push((*only, sentence));
            }
            [] => {
                if let Some(active) = current_file {
                    result.push((active, sentence));
                }
            }
            _ => {
                // Sentence mentions >= 2 candidate files (e.g. a combined
                // one-liner or trailing "Allowed edits only in a.rs, b.rs").
                // Reset active section so trailing boilerplate doesn't attach
                // to the previous file, and split into sub-clauses if each side
                // names a distinct single file.
                current_file = None;
                for sub in split_multi_file_sentence(&sentence) {
                    let sub_mentioned = mentioned_files_in_text(&sub, files);
                    if let [only] = sub_mentioned.as_slice() {
                        result.push((*only, sub));
                    }
                }
            }
        }
    }
    result
}

fn split_goal_sentences(goal: &str) -> Vec<String> {
    let mut sentences = Vec::new();
    for line in goal.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let bytes = line.as_bytes();
        let mut start = 0;
        let mut i = 0;
        while i < bytes.len() {
            let is_end = matches!(bytes[i], b';' | b'!' | b'?')
                || (bytes[i] == b'.'
                    && (i + 1 == bytes.len() || bytes[i + 1].is_ascii_whitespace()));
            if is_end {
                let piece = line[start..=i].trim();
                if !piece.is_empty() {
                    sentences.push(piece.to_owned());
                }
                start = i + 1;
            }
            i += 1;
        }
        if start < bytes.len() {
            let tail = line[start..].trim();
            if !tail.is_empty() {
                sentences.push(tail.to_owned());
            }
        }
    }
    sentences
}

fn split_multi_file_sentence(sentence: &str) -> Vec<String> {
    let mut pieces = vec![sentence.to_owned()];
    for sep in [" and ", " then ", " while ", " whereas ", ", "] {
        let mut next = Vec::new();
        for piece in pieces {
            for part in piece.split(sep) {
                let trimmed = part.trim();
                if !trimmed.is_empty() {
                    next.push(trimmed.to_owned());
                }
            }
        }
        pieces = next;
    }
    pieces
}

fn mentioned_files_in_text(text: &str, files: &[String]) -> Vec<usize> {
    let mut found = Vec::new();
    for (idx, file) in files.iter().enumerate() {
        let base = base_name(file);
        if contains_path_token(text, file) || contains_path_token(text, base) {
            found.push(idx);
        }
    }
    found
}

fn contains_path_token(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    let bytes = haystack.as_bytes();
    let mut start = 0;
    while let Some(pos) = haystack[start..].find(needle) {
        let abs = start + pos;
        let end = abs + needle.len();
        let left_ok = abs == 0
            || !(bytes[abs - 1].is_ascii_alphanumeric()
                || matches!(bytes[abs - 1], b'_' | b'/' | b'-'));
        let right_ok = end == bytes.len()
            || !(bytes[end].is_ascii_alphanumeric() || matches!(bytes[end], b'_' | b'/' | b'-'));
        if left_ok && right_ok {
            return true;
        }
        start = abs + haystack[abs..].chars().next().map_or(1, char::len_utf8);
    }
    false
}

fn strip_candidate_filenames(text: &str, files: &[String]) -> String {
    let mut patterns: Vec<&str> = Vec::with_capacity(files.len() * 2);
    for file in files {
        patterns.push(file.as_str());
        let base = base_name(file);
        if !base.is_empty() {
            patterns.push(base);
        }
    }
    patterns.sort_by_key(|p| std::cmp::Reverse(p.len()));
    let mut out = text.to_owned();
    for pat in patterns {
        out = out.replace(pat, " ");
    }
    out
}

fn extract_backtick_identifiers(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some((_, after_open)) = rest.split_once('`') {
        let Some((inside, after_close)) = after_open.split_once('`') else {
            break;
        };
        rest = after_close;
        let cleaned = inside.trim();
        if cleaned.is_empty() || cleaned.contains(' ') {
            continue;
        }
        // Normalize method mentions like `chance(percent:)` -> `chance` or
        // `JsonVal::object(...)` -> `JsonVal::object`.
        let core = cleaned.split('(').next().unwrap_or(cleaned).trim();
        if !core.is_empty()
            && core
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | ':' | '.'))
        {
            out.push(core.to_owned());
        }
    }
    out
}

fn extract_goal_declared_symbols(clause: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let tokens: Vec<&str> = clause.split_whitespace().collect();
    for (i, &tok) in tokens.iter().enumerate() {
        let clean_tok = tok.trim_matches(['`', '"', '\'', '(', ',', ':']);
        // `fn foo(...)`, `func foo(...)`, `struct Foo`, `enum Foo`, `trait Foo`,
        // `protocol Foo`, `class Foo`, `def foo(...)`.
        if matches!(
            clean_tok,
            "fn" | "func" | "struct" | "enum" | "trait" | "protocol" | "class" | "def"
        ) {
            if let Some(&next) = tokens.get(i + 1) {
                if let Some(name) = leading_ident(next) {
                    if name.len() >= 4 && !is_generic_symbol(name) {
                        out.insert(name.to_owned());
                    }
                }
            }
        }
        // `Type::method(` (e.g., `TaskDag::transitive_dependencies(`, `JsonVal::object(`).
        if let Some((ty_raw, method_raw)) = clean_tok.rsplit_once("::") {
            if method_raw.contains('(') {
                if let Some(method) = leading_ident(method_raw) {
                    if method.len() >= 4 && !is_generic_symbol(method) {
                        out.insert(method.to_owned());
                    }
                }
                let ty = ty_raw.rsplit("::").next().unwrap_or(ty_raw);
                if let Some(ty_ident) = leading_ident(ty) {
                    if ty_ident.len() >= 4
                        && ty_ident
                            .as_bytes()
                            .first()
                            .is_some_and(u8::is_ascii_uppercase)
                        && !is_generic_symbol(ty_ident)
                    {
                        out.insert(ty_ident.to_owned());
                    }
                }
            }
        }
    }
    out
}

fn leading_ident(token: &str) -> Option<&str> {
    let trimmed = token.trim_start_matches(['`', '"', '\'', '&', '*']);
    let end = trimmed
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .unwrap_or(trimmed.len());
    let ident = &trimmed[..end];
    if !ident.is_empty()
        && ident
            .as_bytes()
            .first()
            .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_')
    {
        Some(ident)
    } else {
        None
    }
}

fn is_trivial_backtick_token(token: &str) -> bool {
    matches!(
        token,
        "str"
            | "int"
            | "u8"
            | "u16"
            | "u32"
            | "u64"
            | "i32"
            | "i64"
            | "f32"
            | "f64"
            | "usize"
            | "isize"
            | "bool"
            | "Int"
            | "Double"
            | "Float"
            | "Bool"
            | "String"
            | "Option"
            | "Result"
            | "Vec"
            | "None"
            | "Some"
            | "true"
            | "false"
            | "nil"
            | "null"
            | "self"
            | "Self"
    )
}

fn is_generic_symbol(name: &str) -> bool {
    matches!(
        name,
        "main"
            | "init"
            | "test"
            | "tests"
            | "default"
            | "from"
            | "into"
            | "clone"
            | "copy"
            | "drop"
            | "hash"
            | "read"
            | "write"
            | "open"
            | "close"
            | "load"
            | "save"
            | "next"
            | "prev"
            | "last"
            | "first"
            | "push"
            | "pop"
            | "find"
            | "sort"
            | "iter"
            | "size"
            | "count"
            | "clear"
            | "reset"
            | "check"
            | "parse"
            | "format"
            | "render"
            | "build"
            | "create"
            | "update"
            | "delete"
            | "remove"
            | "insert"
            | "append"
            | "extend"
            | "merge"
            | "split"
            | "join"
            | "trim"
            | "strip"
            | "encode"
            | "decode"
            | "value"
            | "values"
            | "items"
            | "entry"
            | "error"
            | "result"
            | "config"
            | "options"
            | "state"
            | "status"
            | "index"
            | "path"
            | "file"
            | "files"
            | "line"
            | "lines"
            | "text"
            | "name"
            | "kind"
            | "mode"
            | "type"
            | "data"
            | "info"
            | "meta"
            | "title"
            | "label"
            | "color"
            | "style"
            | "self"
            | "super"
            | "crate"
            | "none"
            | "some"
            | "null"
            | "void"
            | "true"
            | "false"
            | "String"
            | "Error"
            | "Result"
            | "Option"
            | "Config"
            | "State"
            | "Status"
            | "Type"
            | "Mode"
            | "Kind"
            | "Item"
            | "Node"
            | "Entry"
            | "Value"
            | "Data"
            | "Info"
            | "Meta"
            | "Test"
            | "Tests"
            | "Helper"
            | "Utils"
            | "Common"
            | "Main"
    )
}

// ---------------------------------------------------------------------------
// Connected components, scoring & partitioning
// ---------------------------------------------------------------------------

fn connected_components(
    files: &[String],
    edges: &[CouplingEdge],
    min_weight: u32,
) -> Vec<Vec<String>> {
    let n = files.len();
    let index_of: BTreeMap<&str, usize> = files
        .iter()
        .enumerate()
        .map(|(i, f)| (f.as_str(), i))
        .collect();
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n];
    for edge in edges {
        if edge.weight_milli < min_weight {
            continue;
        }
        if let (Some(&u), Some(&v)) = (
            index_of.get(edge.from.as_str()),
            index_of.get(edge.to.as_str()),
        ) {
            if u != v {
                adj[u].push(v);
                adj[v].push(u);
            }
        }
    }

    let mut visited = vec![false; n];
    let mut components = Vec::new();
    for start in 0..n {
        if visited[start] {
            continue;
        }
        let mut stack = vec![start];
        visited[start] = true;
        let mut indices = Vec::new();
        while let Some(u) = stack.pop() {
            indices.push(u);
            for &v in &adj[u] {
                if !visited[v] {
                    visited[v] = true;
                    stack.push(v);
                }
            }
        }
        indices.sort_unstable();
        components.push(indices.into_iter().map(|i| files[i].clone()).collect());
    }
    components
}

fn compute_coupling_score_pct(
    file_count: usize,
    components: &[Vec<String>],
    goal_coupled: bool,
) -> u8 {
    if file_count <= 1 || goal_coupled {
        return 100;
    }
    let total_pairs = file_count * (file_count - 1) / 2;
    let coupled_pairs: usize = components
        .iter()
        .map(|c| c.len() * c.len().saturating_sub(1) / 2)
        .sum();
    ((coupled_pairs * 100) / total_pairs) as u8
}

fn summarize_coupling_reason(
    edges: &[CouplingEdge],
    goal_reasons: &[String],
    component_count: usize,
) -> String {
    let mut parts = Vec::new();
    if let Some(strongest) = edges
        .iter()
        .filter(|e| e.weight_milli >= COMPONENT_EDGE_THRESHOLD)
        .max_by_key(|e| e.weight_milli)
    {
        parts.push(format!(
            "code coupling: {} -> {} ({})",
            base_name(&strongest.from),
            base_name(&strongest.to),
            strongest.reason
        ));
    } else if component_count == 1 {
        parts.push("all candidate files belong to one coupled component".to_owned());
    }
    if !goal_reasons.is_empty() {
        let preview: Vec<&str> = goal_reasons.iter().take(2).map(String::as_str).collect();
        parts.push(format!("goal coupling: {}", preview.join("; ")));
    }
    if parts.is_empty() {
        "files are coupled".to_owned()
    } else {
        parts.join("; ")
    }
}

fn cap_groups(components: &[Vec<String>], max_tasks: usize) -> Vec<Vec<String>> {
    let cap = max_tasks.max(1);
    let mut groups: Vec<Vec<String>> = components.to_vec();
    while groups.len() > cap {
        // Merge the two smallest groups deterministically (earliest index first).
        let mut order: Vec<usize> = (0..groups.len()).collect();
        order.sort_by_key(|&i| (groups[i].len(), i));
        let first = order[0].min(order[1]);
        let second = order[0].max(order[1]);
        let moved = groups.remove(second);
        groups[first].extend(moved);
    }
    groups
}

fn partition_contract_first(
    files: &[String],
    edges: &[CouplingEdge],
    max_tasks: usize,
) -> (Vec<String>, Vec<Vec<String>>) {
    let n = files.len();
    let index_of: BTreeMap<&str, usize> = files
        .iter()
        .enumerate()
        .map(|(i, f)| (f.as_str(), i))
        .collect();

    // Score each file by distinct incident neighbors, then in-degree (provider
    // files imported/referenced by peers make the best contract hubs), then
    // total incident weight.
    let mut neighbors: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); n];
    let mut in_deg: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); n];
    let mut total_weight: Vec<u64> = vec![0; n];
    for edge in edges {
        if edge.weight_milli < COMPONENT_EDGE_THRESHOLD {
            continue;
        }
        if let (Some(&u), Some(&v)) = (
            index_of.get(edge.from.as_str()),
            index_of.get(edge.to.as_str()),
        ) {
            if u != v {
                neighbors[u].insert(v);
                neighbors[v].insert(u);
                in_deg[v].insert(u);
                total_weight[u] += u64::from(edge.weight_milli);
                total_weight[v] += u64::from(edge.weight_milli);
            }
        }
    }

    let mut ranked: Vec<usize> = (0..n).collect();
    ranked.sort_by(|&a, &b| {
        neighbors[b]
            .len()
            .cmp(&neighbors[a].len())
            .then_with(|| in_deg[b].len().cmp(&in_deg[a].len()))
            .then_with(|| total_weight[b].cmp(&total_weight[a]))
            .then_with(|| a.cmp(&b))
    });

    // Pick strictly top-degree hub file(s) while guaranteeing at least one
    // remaining file for parallel Wave-1 worker groups.
    let top = ranked[0];
    let top_deg = neighbors[top].len();
    let top_in = in_deg[top].len();
    let mut hub_indices: BTreeSet<usize> = BTreeSet::new();
    hub_indices.insert(top);
    if top_deg > 0 {
        for &idx in &ranked[1..] {
            if hub_indices.len() + 1 >= n {
                break;
            }
            if neighbors[idx].len() == top_deg && in_deg[idx].len() == top_in && top_deg >= 2 {
                hub_indices.insert(idx);
            } else {
                break;
            }
        }
    }

    let hub_files: Vec<String> = (0..n)
        .filter(|i| hub_indices.contains(i))
        .map(|i| files[i].clone())
        .collect();
    let remaining: Vec<String> = (0..n)
        .filter(|i| !hub_indices.contains(i))
        .map(|i| files[i].clone())
        .collect();

    // Group remaining files by their residual connected components, capped to max_tasks.
    let residual_edges: Vec<CouplingEdge> = edges
        .iter()
        .filter(|e| {
            e.weight_milli >= COMPONENT_EDGE_THRESHOLD
                && !hub_files.contains(&e.from)
                && !hub_files.contains(&e.to)
        })
        .cloned()
        .collect();
    let residual_components =
        connected_components(&remaining, &residual_edges, COMPONENT_EDGE_THRESHOLD);
    let groups = cap_groups(&residual_components, max_tasks);
    (hub_files, groups)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TestRepo(PathBuf);

    impl TestRepo {
        fn new(label: &str) -> Self {
            static NONCE: AtomicU64 = AtomicU64::new(0);
            let root = std::env::temp_dir().join(format!(
                "swarm-adaptive-{label}-{}-{}",
                std::process::id(),
                NONCE.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(&root).unwrap();
            let repo = Self(root);
            repo.git(&["init", "--quiet"], 1_750_000_000);
            repo
        }

        fn git(&self, args: &[&str], unix_ts: i64) {
            let ts = format!("{unix_ts} +0000");
            let out = git_command(&self.0)
                .env("GIT_AUTHOR_DATE", &ts)
                .env("GIT_COMMITTER_DATE", &ts)
                .args(args)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }

        fn commit_files(&self, files: &[(&str, &str)], msg: &str, unix_ts: i64) {
            for (rel, body) in files {
                let full = self.0.join(rel);
                if let Some(parent) = full.parent() {
                    fs::create_dir_all(parent).unwrap();
                }
                fs::write(full, body).unwrap();
                self.git(&["add", rel], unix_ts);
            }
            self.git(&["commit", "--quiet", "-m", msg], unix_ts);
        }
    }

    impl Drop for TestRepo {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn separable_rust_and_swift_files_route_static_parallel() {
        let repo = TestRepo::new("separable");
        repo.commit_files(
            &[
                (
                    "src/toml_lite.rs",
                    "pub enum TomlVal { Int(i64), Str(String) }\npub fn read_toml(s: &str) -> usize { s.len() }\n",
                ),
                (
                    "src/sha256.rs",
                    "pub fn sha256(data: &[u8]) -> [u8; 32] { let _ = data; [0; 32] }\n",
                ),
                (
                    "src/json.rs",
                    "pub enum JsonVal { Null, Str(String) }\npub fn parse_json(s: &str) -> JsonVal { JsonVal::Str(s.into()) }\n",
                ),
                (
                    "src/run_results.rs",
                    "pub struct RunDisposition { pub rows: usize }\npub fn parse_results(s: &str) -> RunDisposition { RunDisposition { rows: s.len() } }\n",
                ),
                (
                    "Sources/ClubOffensiveStyle.swift",
                    "public enum ClubOffensiveStyle: CaseIterable { case runFocused, balanced, passFocused }\n",
                ),
                (
                    "Sources/ControlPreferences.swift",
                    "public enum AimSensitivity: CaseIterable { case low, standard, high }\n",
                ),
            ],
            "initial",
            1_750_000_000,
        );

        // W1-style separable Rust goal.
        let w1_files = vec!["src/toml_lite.rs".to_owned(), "src/sha256.rs".to_owned()];
        let w1_goal = "In toml_lite.rs add pub fn parse_byte_size(text: &str) -> Option<u64>. \
            In sha256.rs add pub fn sha256_parts(parts: &[&[u8]]) -> [u8; 32] and short_hex.";
        let w1 = analyze_static_routing(&repo.0, w1_goal, &w1_files, 2, false, None);
        assert!(!w1.goal_coupled, "{:?}", w1.goal_coupling_reasons);
        assert_eq!(w1.coupling_score_pct, 0);
        assert!(w1.edges.is_empty(), "{:?}", w1.edges);
        assert_eq!(
            w1.decision,
            StaticRouting::StaticParallel {
                groups: vec![
                    vec!["src/toml_lite.rs".to_owned()],
                    vec!["src/sha256.rs".to_owned()],
                ],
                reason:
                    "2 independent file groups (2 connected components, 0 goal-coupling signals)"
                        .to_owned(),
            }
        );

        // W2-style separable Rust goal.
        let w2_files = vec!["src/json.rs".to_owned(), "src/run_results.rs".to_owned()];
        let w2_goal = "Make a saved run readable: indented JSON, and a tally of how tasks ended. \
            In json.rs add JsonVal::to_pretty_string. \
            In run_results.rs add RunDisposition::outcome_counts.";
        let w2 = analyze_static_routing(&repo.0, w2_goal, &w2_files, 2, false, None);
        assert!(
            matches!(w2.decision, StaticRouting::StaticParallel { .. }),
            "{w2:?}"
        );

        // K1-style separable Swift goal (even when both define `title`).
        let k1_files = vec![
            "Sources/ClubOffensiveStyle.swift".to_owned(),
            "Sources/ControlPreferences.swift".to_owned(),
        ];
        let k1_goal = "Give the settings screen its text and stepping for two unrelated pickers. \
            In ClubOffensiveStyle.swift add to ClubOffensiveStyle: public var title: String and closest(toPassRate:). \
            In ControlPreferences.swift add to AimSensitivity: public var title: String and stepped(by:).";
        let k1 = analyze_static_routing(&repo.0, k1_goal, &k1_files, 2, false, None);
        assert!(
            matches!(k1.decision, StaticRouting::StaticParallel { .. }),
            "{k1:?}"
        );
        assert_eq!(k1.coupling_score_pct, 0);

        // Capping 3 independent files down to max_tasks = 2 merges into 2 groups.
        let three = vec![
            "src/toml_lite.rs".to_owned(),
            "src/sha256.rs".to_owned(),
            "src/run_results.rs".to_owned(),
        ];
        let capped = analyze_static_routing(&repo.0, "Independent updates", &three, 2, false, None);
        match capped.decision {
            StaticRouting::StaticParallel { groups, .. } => {
                assert_eq!(groups.len(), 2);
                let total: usize = groups.iter().map(Vec::len).sum();
                assert_eq!(total, 3);
            }
            other => panic!("expected StaticParallel, got {other:?}"),
        }
    }

    #[test]
    fn code_coupled_files_route_single_worker_or_contract_first() {
        let repo = TestRepo::new("code-coupled");
        repo.commit_files(
            &[
                (
                    "src/types.rs",
                    "pub struct SharedInvoice { pub cents: u64 }\npub fn normalize_invoice(v: u64) -> SharedInvoice { SharedInvoice { cents: v } }\n",
                ),
                (
                    "src/billing.rs",
                    "use crate::types::SharedInvoice;\npub fn bill(i: SharedInvoice) -> u64 { i.cents }\n",
                ),
                (
                    "src/receipt.rs",
                    "use crate::types::normalize_invoice;\npub fn render_receipt(v: u64) -> u64 { normalize_invoice(v).cents }\n",
                ),
                (
                    "Sources/SeededRandom.swift",
                    "public struct SeededRandom { public mutating func nextInt() -> Int { 0 } }\n",
                ),
                (
                    "Sources/PlayCaller.swift",
                    "public struct PlayCaller { public func pick(rng: inout SeededRandom) -> Int { rng.nextInt() } }\n",
                ),
            ],
            "initial",
            1_750_000_000,
        );

        // Rust import + symbol coupling -> SingleWorker when contract_first=false.
        let rust_files = vec![
            "src/types.rs".to_owned(),
            "src/billing.rs".to_owned(),
            "src/receipt.rs".to_owned(),
        ];
        let single =
            analyze_static_routing(&repo.0, "Refactor invoice", &rust_files, 2, false, None);
        assert_eq!(single.components.len(), 1);
        assert_eq!(single.coupling_score_pct, 100);
        assert!(single.edges.iter().any(|e| e.weight_milli == 900));
        assert!(single.edges.iter().any(|e| e.weight_milli == 800));
        assert!(matches!(
            single.decision,
            StaticRouting::SingleWorker { .. }
        ));

        // With contract_first=true, `src/types.rs` is detected as the hub and
        // `billing.rs` + `receipt.rs` split into 2 parallel Wave-1 groups!
        let contract =
            analyze_static_routing(&repo.0, "Refactor invoice", &rust_files, 2, true, None);
        match contract.decision {
            StaticRouting::ContractFirstParallel {
                hub_files, groups, ..
            } => {
                assert_eq!(hub_files, vec!["src/types.rs".to_owned()]);
                assert_eq!(
                    groups,
                    vec![
                        vec!["src/billing.rs".to_owned()],
                        vec!["src/receipt.rs".to_owned()],
                    ]
                );
            }
            other => panic!("expected ContractFirstParallel, got {other:?}"),
        }

        // Swift cross-file symbol reference (no explicit file import!) -> weight 800 -> SingleWorker.
        let swift_files = vec![
            "Sources/SeededRandom.swift".to_owned(),
            "Sources/PlayCaller.swift".to_owned(),
        ];
        let swift = analyze_static_routing(&repo.0, "Extend RNG", &swift_files, 2, false, None);
        assert!(swift.edges.iter().any(|e| {
            e.from == "Sources/PlayCaller.swift"
                && e.to == "Sources/SeededRandom.swift"
                && e.weight_milli == 800
        }));
        assert!(matches!(swift.decision, StaticRouting::SingleWorker { .. }));
    }

    #[test]
    fn goal_coupled_files_route_single_worker_even_when_code_is_disjoint() {
        let repo = TestRepo::new("goal-coupled");
        repo.commit_files(
            &[
                ("src/dag.rs", "pub struct TaskDag {}\n"),
                ("src/run_results.rs", "pub struct RunDisposition {}\n"),
                ("src/json.rs", "pub enum JsonVal { Null }\n"),
                ("src/toml_lite.rs", "pub struct TomlDoc {}\n"),
            ],
            "initial",
            1_750_000_000,
        );

        let files = vec!["src/dag.rs".to_owned(), "src/run_results.rs".to_owned()];

        // 1. Bridge phrase ("used by").
        let r1 = analyze_static_routing(
            &repo.0,
            "Add transitive_deps in src/dag.rs, used by src/run_results.rs to compute blockers.",
            &files,
            2,
            false,
            None,
        );
        assert!(r1.goal_coupled);
        assert_eq!(r1.coupling_score_pct, 100);
        assert!(matches!(
            r1.decision,
            StaticRouting::SingleWorker { ref reason } if reason.contains("used by")
        ));

        // 2. Shared backtick-quoted identifier across different file clauses.
        let r2 = analyze_static_routing(
            &repo.0,
            "In src/dag.rs implement `transitive_deps`. In src/run_results.rs report `transitive_deps`.",
            &files,
            2,
            false,
            None,
        );
        assert!(r2.goal_coupled);
        assert!(r2
            .goal_coupling_reasons
            .iter()
            .any(|s| s.contains("transitive_deps")));
        assert!(matches!(r2.decision, StaticRouting::SingleWorker { .. }));

        // 3. W5-style cross-format conversion + crate::json:: reference.
        let w5_files = vec!["src/json.rs".to_owned(), "src/toml_lite.rs".to_owned()];
        let r3 = analyze_static_routing(
            &repo.0,
            "Turn a parsed TOML document into a JSON value. \
             In json.rs add JsonVal::object(pairs: Vec<(String, JsonVal)>) and JsonVal::strings. \
             In toml_lite.rs add TomlDoc::to_json(&self) -> crate::json::JsonVal.",
            &w5_files,
            2,
            false,
            None,
        );
        assert!(r3.goal_coupled);
        assert!(matches!(r3.decision, StaticRouting::SingleWorker { .. }));
    }

    #[test]
    fn cochange_history_and_hot_conflict_memory_surface_signals() {
        let repo = TestRepo::new("cochange-memory");
        let base_ts = 1_750_000_000i64;
        // 4 paired commits for alpha+beta and 4 unrelated commits so statistical
        // lift (~2.0) exceeds CoChangeGraph's 1.5 threshold and confidence (~0.80)
        // yields edge weight >= 400.
        for i in 0..4 {
            repo.commit_files(
                &[
                    ("src/alpha.rs", &format!("pub fn alpha_{i}() {{}}\n")),
                    ("src/beta.rs", &format!("pub fn beta_{i}() {{}}\n")),
                ],
                &format!("paired change {i}"),
                base_ts + i * 3600,
            );
        }
        for i in 0..4 {
            repo.commit_files(
                &[("src/other.rs", &format!("pub fn other_{i}() {{}}\n"))],
                &format!("unrelated change {i}"),
                base_ts + (4 + i) * 3600,
            );
        }
        repo.commit_files(
            &[
                ("src/lone_a.rs", "pub fn lone_a() {}\n"),
                ("src/lone_b.rs", "pub fn lone_b() {}\n"),
            ],
            "independent files",
            base_ts + 40_000,
        );

        let coupled = analyze_static_routing(
            &repo.0,
            "Adjust alpha and beta",
            &["src/alpha.rs".to_owned(), "src/beta.rs".to_owned()],
            2,
            false,
            None,
        );
        assert!(
            coupled
                .edges
                .iter()
                .any(|e| e.reason.contains("co-change") && e.weight_milli >= 400),
            "{:?}",
            coupled.edges
        );
        assert!(matches!(
            coupled.decision,
            StaticRouting::SingleWorker { .. }
        ));

        // Hot conflict files in RunMemory add caution edges without blocking separable split.
        let mem = repo.0.join(".test-memory");
        let rec = |task: &str| crate::assist::TaskRecord {
            unix: 1,
            run_id: "r1".to_owned(),
            task: task.to_owned(),
            outcome: "conflict".to_owned(),
            agent_s: 5.0,
            land_attempts: 1,
            check_failures: 0,
            model: String::new(),
            files: vec!["src/lone_a.rs".to_owned(), "src/lone_b.rs".to_owned()],
            conflict_files: vec!["src/lone_a.rs".to_owned(), "src/lone_b.rs".to_owned()],
        };
        crate::assist::persist_run(&mem, &[rec("t1"), rec("t2")], &[]).unwrap();

        let with_mem = analyze_static_routing(
            &repo.0,
            "Independent cleanups",
            &["src/lone_a.rs".to_owned(), "src/lone_b.rs".to_owned()],
            2,
            false,
            Some(&mem),
        );
        assert!(with_mem
            .edges
            .iter()
            .any(|e| e.reason.contains("hot conflict")));
        assert!(matches!(
            with_mem.decision,
            StaticRouting::StaticParallel { .. }
        ));
    }

    #[test]
    fn untracked_fallback_refuses_symlinks() {
        let repo = TestRepo::new("symlink");
        repo.commit_files(
            &[("src/provider.rs", "pub struct SecretProvider;\n")],
            "initial",
            1_750_000_000,
        );
        let outside = TestRepo::new("symlink-outside");
        let target = outside.0.join("evil.rs");
        fs::write(&target, "use crate::provider::SecretProvider;\n").unwrap();
        std::os::unix::fs::symlink(&target, repo.0.join("src/linked.rs")).unwrap();

        // Untracked symlink must NOT be followed, so no import edge is read from outside.
        assert!(read_candidate_source(&repo.0, "src/linked.rs").is_none());
        // A regular untracked file IS readable safely.
        fs::write(
            repo.0.join("src/regular.rs"),
            "use crate::provider::SecretProvider;\n",
        )
        .unwrap();
        assert!(read_candidate_source(&repo.0, "src/regular.rs")
            .unwrap()
            .contains("SecretProvider"));
    }

    #[test]
    fn build_static_tasks_routes_cleanly_with_exact_file_ownership() {
        let allowed = vec!["src/toml_lite.rs".to_owned(), "src/sha256.rs".to_owned()];
        let groups = vec![
            vec!["src/toml_lite.rs".to_owned()],
            vec!["src/sha256.rs".to_owned()],
        ];
        // Even if the objective text itself contains a stray "Target files:" line,
        // build_static_tasks sanitizes it so goal::routing::route keeps the split!
        let objective = "Do two independent tasks.\nTarget files:\n- note";
        let tasks = build_static_tasks(objective, &groups);
        assert_eq!(tasks.len(), 2);
        assert_eq!(tasks[0].name, "part-1");
        assert_eq!(tasks[1].name, "part-2");
        assert!(tasks
            .iter()
            .all(|t| t.depends_on.is_empty() && t.model.is_none()));

        let (routed, scopes) = crate::goal::routing::route(objective, &allowed, tasks);
        assert_eq!(routed.len(), 2);
        assert_eq!(scopes, groups);
        assert!(routed[0]
            .prompt
            .contains("Edit scope (exact files):\n- src/toml_lite.rs\n"));
        assert!(routed[1]
            .prompt
            .contains("Edit scope (exact files):\n- src/sha256.rs\n"));
    }

    #[test]
    fn report_to_json_and_render_cover_all_decision_variants() {
        let reports = [
            CouplingReport {
                files: vec!["a.rs".to_owned()],
                edges: Vec::new(),
                components: vec![vec!["a.rs".to_owned()]],
                coupling_score_pct: 100,
                goal_coupled: false,
                goal_coupling_reasons: Vec::new(),
                decision: StaticRouting::SingleWorker {
                    reason: "single file".to_owned(),
                },
            },
            CouplingReport {
                files: vec!["a.rs".to_owned(), "b.rs".to_owned()],
                edges: Vec::new(),
                components: vec![vec!["a.rs".to_owned()], vec!["b.rs".to_owned()]],
                coupling_score_pct: 0,
                goal_coupled: false,
                goal_coupling_reasons: Vec::new(),
                decision: StaticRouting::StaticParallel {
                    groups: vec![vec!["a.rs".to_owned()], vec!["b.rs".to_owned()]],
                    reason: "2 components".to_owned(),
                },
            },
            CouplingReport {
                files: vec!["hub.rs".to_owned(), "a.rs".to_owned(), "b.rs".to_owned()],
                edges: vec![CouplingEdge {
                    from: "a.rs".to_owned(),
                    to: "hub.rs".to_owned(),
                    reason: "imports hub".to_owned(),
                    weight_milli: 900,
                }],
                components: vec![vec![
                    "hub.rs".to_owned(),
                    "a.rs".to_owned(),
                    "b.rs".to_owned(),
                ]],
                coupling_score_pct: 100,
                goal_coupled: true,
                goal_coupling_reasons: vec!["goal phrase 'used by'".to_owned()],
                decision: StaticRouting::ContractFirstParallel {
                    hub_files: vec!["hub.rs".to_owned()],
                    groups: vec![vec!["a.rs".to_owned()], vec!["b.rs".to_owned()]],
                    reason: "code coupling".to_owned(),
                },
            },
        ];
        for report in &reports {
            let json = report.to_json();
            let parsed = crate::json::parse_json(&json).expect("valid json");
            assert!(parsed.get("decision").is_some());
            assert!(parsed.get("coupling_score_pct").is_some());
            let text = report.render();
            assert!(text.contains("Static routing:"));
        }

        // Non-ASCII UTF-8 filenames and phrases must never panic on char boundaries.
        assert!(!contains_path_token("my_éfile.rs", "éfile.rs"));
        assert!(contains_path_token("in éfile.rs add fn", "éfile.rs"));
        assert!(!contains_phrase("recalls foo", "calls "));
        assert!(!has_ident_path_token("xécrate::foo", "écrate::foo"));
    }
}
