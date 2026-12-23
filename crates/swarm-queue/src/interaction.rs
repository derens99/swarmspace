//! Built-in semantic interaction hazard detectors (arrival-order races,
//! cross-feature joint-invariant omissions, and silent peer regressions).
//!
//! Experimental lexical heuristics. Assignments and literal lookups in
//! diffs approximate feature ownership. Markdown bounds, simple local aliases
//! and recognizable guard expressions provide evidence, not a proof of control
//! flow or numerical correctness. Multiline expressions, indirect calls and
//! reused names can cause missed or spurious reports.
//!
//! Operates strictly on repository commits and `worker_git::open_tree` reads —
//! never requires repository-specific `accept:` scripts.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io;
use std::path::Path;
use std::str::FromStr;

use crate::intent::{is_source, parse_diff_git_b_path};
use crate::process::{checked, git_command};
use crate::test_manifest::is_test_file_path;
use crate::{syntax, worker_git};

const MAX_READ_BYTES: u64 = 512 * 1024;
const SPEC_FILES: &[&str] = &["RULES.md", "SPEC.md", "DESIGN.md", "AGENTS.md", "README.md"];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum InteractionGuardMode {
    #[default]
    Off,
    Report,
    Enforce,
}

impl InteractionGuardMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Report => "report",
            Self::Enforce => "enforce",
        }
    }

    pub fn is_enabled(self) -> bool {
        !matches!(self, Self::Off)
    }
}

impl fmt::Display for InteractionGuardMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for InteractionGuardMode {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "off" | "false" => Ok(Self::Off),
            "report" | "warn" => Ok(Self::Report),
            "enforce" | "strict" | "on" | "true" => Ok(Self::Enforce),
            other => Err(format!(
                "invalid interaction-guard mode '{other}': expected 'off', 'report', or 'enforce'"
            )),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InteractionHazardKind {
    SilentPeerRegression,
    ArrivalOrderNonCommutativity,
    MissingJointInvariantGuard,
}

impl InteractionHazardKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SilentPeerRegression => "silent_peer_regression",
            Self::ArrivalOrderNonCommutativity => "arrival_order_non_commutativity",
            Self::MissingJointInvariantGuard => "missing_joint_invariant_guard",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InteractionHazard {
    pub kind: InteractionHazardKind,
    pub file: String,
    pub peers: Vec<String>,
    pub summary: String,
}

#[derive(Clone, Debug)]
struct LandedRecord {
    task_id: String,
    touched_files: BTreeSet<String>,
    added_source_lines: BTreeMap<String, Vec<String>>,
    test_assertions_added: Vec<String>,
}

/// Stateful per-run tracker inspecting interactions between sequentially landed
/// sibling commits and the active candidate commit.
#[derive(Clone, Debug)]
pub struct InteractionTracker {
    mode: InteractionGuardMode,
    landed: Vec<LandedRecord>,
    hazards_detected: usize,
}

impl InteractionTracker {
    pub fn new(mode: InteractionGuardMode) -> Self {
        Self {
            mode,
            landed: Vec::new(),
            hazards_detected: 0,
        }
    }

    pub fn mode(&self) -> InteractionGuardMode {
        self.mode
    }

    pub fn hazards_detected(&self) -> usize {
        self.hazards_detected
    }

    /// Record an accepted landing so subsequent candidates are checked against it.
    pub fn record_landed(&mut self, tree: &Path, task_id: &str, base: &str, commit: &str) {
        if !self.mode.is_enabled() || base == commit {
            return;
        }
        let Ok(diff) = read_unified_diff(tree, base, commit) else {
            return;
        };
        let parsed = parse_diff_features(&diff);
        if parsed.touched_files.is_empty() {
            return;
        }
        self.landed.push(LandedRecord {
            task_id: task_id.to_owned(),
            touched_files: parsed.touched_files,
            added_source_lines: parsed.added_source_lines,
            test_assertions_added: parsed.test_assertions_added,
        });
    }

    /// Analyze `diff_base..candidate` in `tree` against previously landed sibling commits
    /// and repository specification invariants.
    pub fn check_candidate(
        &mut self,
        tree: &Path,
        task_id: &str,
        diff_base: &str,
        candidate: &str,
    ) -> io::Result<Vec<InteractionHazard>> {
        if !self.mode.is_enabled() || diff_base == candidate {
            return Ok(Vec::new());
        }
        let diff = read_unified_diff(tree, diff_base, candidate)?;
        let cand = parse_diff_features(&diff);
        if cand.touched_files.is_empty() {
            return Ok(Vec::new());
        }

        let root = worker_git::open_tree(tree)?;
        let mut hazards = Vec::new();

        check_silent_peer_regression(&root, task_id, &cand, &self.landed, &mut hazards);

        check_arrival_order_non_commutativity(&root, task_id, &cand, &self.landed, &mut hazards);

        check_joint_invariant_guards(&root, task_id, &cand, &self.landed, &mut hazards);

        self.hazards_detected += hazards.len();
        Ok(hazards)
    }
}

pub fn format_interaction_diagnostic(hazards: &[InteractionHazard]) -> String {
    let mut out = String::from("interaction guard detected multi-agent semantic hazards:\n");
    for h in hazards {
        out.push_str(&format!(
            "- [{}] {} (peers: {}): {}\n",
            h.kind.as_str(),
            h.file,
            if h.peers.is_empty() {
                "none".to_owned()
            } else {
                h.peers.join(", ")
            },
            h.summary
        ));
    }
    out.push_str(
        "Fix: preserve peer features, enforce canonical order or phase variables (do not mix multiplicative and additive in-place updates on one variable in arrival order), implement documented joint caps/guards, and add a joint multi-feature test.",
    );
    out
}

fn read_unified_diff(tree: &Path, base: &str, commit: &str) -> io::Result<String> {
    let out = checked(
        git_command(tree).args([
            "-c",
            "core.quotePath=false",
            "diff",
            "--unified=3",
            "--no-ext-diff",
            "--no-renames",
            base,
            commit,
        ]),
        "interaction diff",
    )?;
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

#[derive(Default)]
struct DiffFeatures {
    touched_files: BTreeSet<String>,
    added_source_lines: BTreeMap<String, Vec<String>>,
    removed_source_lines: BTreeMap<String, Vec<String>>,
    removed_test_lines: BTreeMap<String, Vec<String>>,
    test_assertions_added: Vec<String>,
    test_files_touched: BTreeSet<String>,
}

fn parse_diff_features(diff: &str) -> DiffFeatures {
    let mut f = DiffFeatures::default();
    let mut current_file: Option<String> = None;

    // Context establishes lexical state without attributing unchanged lines
    // to either side. Never join unrelated hunks or mix old and new code.
    let mut hunk = Vec::new();
    for raw in diff.lines().chain(["@@"]) {
        let path = parse_diff_git_b_path(raw);
        if path.is_some() || raw.starts_with("@@") {
            if let Some(file) = current_file.as_deref() {
                record_hunk(&mut f, file, &hunk);
            }
            hunk.clear();
            if let Some(path) = path {
                f.touched_files.insert(path.to_owned());
                if is_test_file_path(path) {
                    f.test_files_touched.insert(path.to_owned());
                }
                current_file = Some(path.to_owned());
            }
        } else if !raw.starts_with("+++ ") && !raw.starts_with("--- ") {
            hunk.push(raw);
        }
    }
    f
}

fn record_hunk(f: &mut DiffFeatures, file: &str, hunk: &[&str]) {
    let test = is_test_file_path(file);
    if !test && !is_source(file) {
        return;
    }
    for marker in ['+', '-'] {
        let mut source = String::new();
        let mut changed = Vec::new();
        for raw in hunk {
            if let Some(line) = raw.strip_prefix(marker) {
                source.push_str(line);
            } else if let Some(line) = raw.strip_prefix(' ') {
                source.push_str(line);
            } else {
                continue;
            }
            source.push('\n');
            changed.resize(source.len(), raw.starts_with(marker));
        }
        if !changed.contains(&true) {
            continue;
        }
        let masked = mask_source(file, &source);
        for line in selected_statements(file, &masked, Some(&changed)) {
            let dest = match (test, marker) {
                (true, '+') => {
                    if is_assertion_line(&line) {
                        f.test_assertions_added.push(line);
                    }
                    continue;
                }
                (true, _) => &mut f.removed_test_lines,
                (false, '+') => &mut f.added_source_lines,
                (false, _) => &mut f.removed_source_lines,
            };
            dest.entry(file.to_owned()).or_default().push(line);
        }
    }
}

fn is_assertion_line(trimmed: &str) -> bool {
    trimmed.contains("assert")
        || trimmed.contains("EXPECT_")
        || trimmed.contains("ASSERT_")
        || trimmed.contains("expect(")
        || trimmed.contains("XCTAssert")
}

fn is_stub_zero_init(trimmed: &str) -> bool {
    if let Some((_, rhs)) = trimmed.split_once('=') {
        let rhs = rhs.trim().trim_end_matches(';');
        if matches!(rhs, "0" | "0.0" | "false" | "False" | "None" | "null") {
            return true;
        }
    }
    false
}

fn assignment(line: &str) -> Option<(&str, &str)> {
    let (lhs, rhs) = line.split_once('=')?;
    let name = lhs
        .trim()
        .trim_start_matches("let ")
        .trim_start_matches("mut ")
        .trim();
    (is_ident(name) && !rhs.starts_with('=')).then_some((name, rhs.trim()))
}

// Reading a variable on the RHS does not make its feature ours.
fn extract_feature_keys(line: &str, out: &mut BTreeSet<String>) {
    if is_stub_zero_init(line) {
        return;
    }
    if let Some((name, rhs)) = assignment(line) {
        if !contains_ident(rhs, name) {
            out.insert(name.to_owned());
        }
    }
    for prefix in ["[", ".get("] {
        for part in line.split(prefix).skip(1) {
            let part = part.trim_start();
            if let Some(quote @ ('"' | '\'')) = part.chars().next() {
                if let Some((key, _)) = part[1..].split_once(quote) {
                    if is_ident(key) {
                        out.insert(key.to_owned());
                    }
                }
            }
        }
    }
}

fn feature_keys(lines: &[String]) -> BTreeSet<String> {
    let mut keys = BTreeSet::new();
    for line in lines {
        extract_feature_keys(line, &mut keys);
    }
    keys
}

fn check_silent_peer_regression(
    root: &worker_git::TreeRoot,
    task_id: &str,
    cand: &DiffFeatures,
    landed: &[LandedRecord],
    hazards: &mut Vec<InteractionHazard>,
) {
    for peer in landed {
        for (file, removed) in &cand.removed_source_lines {
            let Some(peer_added) = peer.added_source_lines.get(file) else {
                continue;
            };
            let Ok(bytes) = root.read(file, MAX_READ_BYTES) else {
                continue;
            };
            let post_text = String::from_utf8_lossy(&bytes);

            let active = feature_keys(&code_lines(file, &post_text));
            let mut dropped_keys = Vec::new();
            for rline in removed {
                if !peer_added.iter().any(|pl| pl == rline) {
                    continue;
                }
                let mut line_keys = BTreeSet::new();
                extract_feature_keys(rline, &mut line_keys);
                for key in line_keys {
                    if !active.contains(&key) && !dropped_keys.contains(&key) {
                        dropped_keys.push(key);
                    }
                }
            }
            if dropped_keys.is_empty() {
                continue;
            }
            // Check whether candidate also mutated one of peer's test assertion lines.
            let mut test_rewritten = false;
            for removed_test in cand.removed_test_lines.values() {
                if removed_test
                    .iter()
                    .any(|rt| is_assertion_line(rt) || peer.test_assertions_added.contains(rt))
                {
                    test_rewritten = true;
                    break;
                }
            }
            if test_rewritten || dropped_keys.len() >= 2 {
                hazards.push(InteractionHazard {
                    kind: InteractionHazardKind::SilentPeerRegression,
                    file: file.clone(),
                    peers: vec![peer.task_id.clone(), task_id.to_owned()],
                    summary: format!(
                        "removed peer `{}` feature logic ({}) during merge resolution{}",
                        peer.task_id,
                        dropped_keys.join(", "),
                        if test_rewritten {
                            " and rewrote an existing test assertion"
                        } else {
                            ""
                        }
                    ),
                });
            }
        }
    }
}

/// Extracted in-place mutation of an accumulator variable inside a function body.
#[derive(Debug, Clone)]
struct AccMutation {
    var: String,
    is_multiplicative: bool,
    is_additive: bool,
    line: String,
}

// Treat `var = var +/- expr` like a compound assignment. A product or
// quotient in the offset only scales the accumulator if it uses it again.
fn scales_accumulator(rhs: &str, var: &str) -> bool {
    let rhs = rhs.trim().trim_end_matches(';').trim_end();
    let operand = rhs
        .strip_prefix(var)
        .and_then(|rest| rest.trim_start().strip_prefix(['+', '-']))
        .or_else(|| rhs.strip_suffix(var)?.trim_end().strip_suffix('+'))
        .unwrap_or(rhs);
    operand.contains(['*', '/']) && contains_ident(operand, var)
}

fn parse_accumulator_mutation(trimmed: &str) -> Option<AccMutation> {
    if trimmed.starts_with("for ")
        || trimmed.starts_with("def ")
        || trimmed.starts_with("fn ")
        || trimmed.starts_with("func ")
        || trimmed.starts_with("return ")
    {
        return None;
    }
    // Check compound assignments: `var *= expr`, `var += expr`, `var -= expr`, `var /= expr`
    for (op, mult, add) in [
        ("*=", true, false),
        ("/=", true, false),
        ("//=", true, false),
        ("+=", false, true),
        ("-=", false, true),
    ] {
        if let Some((lhs, rhs)) = trimmed.split_once(op) {
            let var = lhs.trim();
            if is_ident(var) {
                let rhs_mult = rhs.contains(['*', '/']) && contains_ident(rhs, var);
                return Some(AccMutation {
                    var: var.to_owned(),
                    is_multiplicative: mult || rhs_mult,
                    is_additive: add && !rhs_mult,
                    line: trimmed.to_owned(),
                });
            }
        }
    }
    // Check `var = ...` where `var` appears on BOTH sides (in-place reassignment)
    if let Some((lhs, rhs)) = trimmed.split_once('=') {
        if !lhs.ends_with(['!', '<', '>', '=']) && !rhs.starts_with('=') {
            let var = lhs
                .trim()
                .trim_start_matches("let ")
                .trim_start_matches("mut ")
                .trim();
            if is_ident(var) && contains_ident(rhs, var) {
                let rhs_mult = scales_accumulator(rhs, var);
                let rhs_add = rhs.contains('+')
                    || rhs.contains('-')
                    || rhs.contains("max(")
                    || rhs.contains("min(");
                if rhs_mult || rhs_add {
                    return Some(AccMutation {
                        var: var.to_owned(),
                        is_multiplicative: rhs_mult,
                        is_additive: !rhs_mult && rhs_add,
                        line: trimmed.to_owned(),
                    });
                }
            }
        }
    }
    None
}

fn is_ident(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn contains_ident(haystack: &str, ident: &str) -> bool {
    haystack
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .any(|tok| tok == ident)
}

fn split_functions(file: &str, content: &str) -> Vec<(String, Vec<String>)> {
    let code = mask_source(file, content);
    let mut functions = Vec::new();
    if file.ends_with(".py") {
        let mut active: Vec<(usize, String, Vec<String>)> = Vec::new();
        for span in syntax::logical_spans(&code, file) {
            let statement = &code[span];
            let trimmed = statement.trim_start();
            if trimmed.is_empty() {
                continue;
            }
            let indent = statement.len() - trimmed.len();
            while active.last().is_some_and(|(level, ..)| *level >= indent) {
                let (_, name, lines) = active.pop().unwrap();
                functions.push((name, lines));
            }
            if let Some(header) = trimmed
                .strip_prefix("async ")
                .unwrap_or(trimmed)
                .strip_prefix("def ")
            {
                if let Some(open) = header.find('(') {
                    if let Some(close) = syntax::matching_delimiter(header, open) {
                        let name = header[..open].trim().to_owned();
                        let inline = header[close + 1..]
                            .split_once(':')
                            .map_or("", |(_, body)| body);
                        active.push((indent, name, statements(file, inline)));
                    }
                }
            } else if let Some((_, _, lines)) = active.last_mut() {
                lines.extend(statements(file, statement));
            }
        }
        functions.extend(active.into_iter().map(|(_, name, lines)| (name, lines)));
    } else {
        // Keep nested declarations out of the enclosing function's evidence.
        let mut active: Vec<(usize, usize, String, Vec<String>)> = Vec::new();
        let mut start = 0;
        for (pos, token) in code.match_indices([';', '{', '}']) {
            let header_start = start;
            let header = code[start..pos].trim();
            start = pos + 1;
            if active.last().is_some_and(|(end, ..)| *end == pos) {
                let (_, from, name, mut lines) = active.pop().unwrap();
                lines.extend(statements(file, &code[from..pos]));
                functions.push((name, lines));
                continue;
            }
            if token != "{" {
                continue;
            }
            let Some(decl) = header
                .split_whitespace()
                .find(|w| matches!(*w, "fn" | "func" | "function"))
            else {
                continue;
            };
            let Some((_, signature)) = header.split_once(decl) else {
                continue;
            };
            let signature = signature.trim_start();
            // Go methods put a receiver before the method name.
            let signature = if decl == "func" && signature.starts_with('(') {
                let Some(end) = syntax::matching_delimiter(signature, 0) else {
                    continue;
                };
                signature[end + 1..].trim_start()
            } else {
                signature
            };
            let Some((name, _)) = signature.split_once('(') else {
                continue;
            };
            let Some(end) = syntax::matching_delimiter(&code, pos) else {
                continue;
            };
            if let Some((_, from, _, lines)) = active.last_mut() {
                lines.extend(statements(file, &code[*from..header_start]));
                *from = end + 1;
            }
            active.push((end, pos + 1, name.trim().to_owned(), Vec::new()));
        }
    }
    functions
}

fn has_joint_test(
    root: &worker_git::TreeRoot,
    cand_test_files: &BTreeSet<String>,
    keys_a: &BTreeSet<String>,
    keys_b: &BTreeSet<String>,
) -> bool {
    if keys_a.is_empty() || keys_b.is_empty() {
        return false;
    }
    for path in cand_test_files {
        let Ok(bytes) = root.read(path, MAX_READ_BYTES) else {
            continue;
        };
        let text = String::from_utf8_lossy(&bytes);
        for (_fn_name, body) in split_functions(path, &text) {
            let joined = body.join("\n");
            let has_a = keys_a.iter().any(|k| contains_ident(&joined, k));
            let has_b = keys_b.iter().any(|k| contains_ident(&joined, k));
            if has_a && has_b {
                return true;
            }
        }
    }
    false
}

fn check_arrival_order_non_commutativity(
    root: &worker_git::TreeRoot,
    task_id: &str,
    cand: &DiffFeatures,
    landed: &[LandedRecord],
    hazards: &mut Vec<InteractionHazard>,
) {
    for (file, cand_added) in &cand.added_source_lines {
        let peers: Vec<&LandedRecord> = landed
            .iter()
            .filter(|p| p.touched_files.contains(file))
            .collect();
        if peers.is_empty() {
            continue;
        }
        let Ok(bytes) = root.read(file, MAX_READ_BYTES) else {
            continue;
        };
        let content = String::from_utf8_lossy(&bytes);

        let cand_muts: Vec<AccMutation> = cand_added
            .iter()
            .filter_map(|l| parse_accumulator_mutation(l))
            .collect();
        if cand_muts.is_empty() {
            continue;
        }

        for (fn_name, fn_lines) in split_functions(file, &content) {
            let body = fn_lines.join("\n");
            let cand_in_fn: Vec<&AccMutation> = cand_muts
                .iter()
                .filter(|m| fn_lines.iter().any(|l| l.trim() == m.line))
                .collect();
            if cand_in_fn.is_empty() {
                continue;
            }

            for peer in &peers {
                let Some(peer_lines) = peer.added_source_lines.get(file) else {
                    continue;
                };
                let peer_muts: Vec<AccMutation> = peer_lines
                    .iter()
                    .filter(|l| fn_lines.iter().any(|fl| fl.trim() == l.as_str()))
                    .filter_map(|l| parse_accumulator_mutation(l))
                    .collect();
                if peer_muts.is_empty() {
                    continue;
                }

                // Check for a shared variable V mutated in place by both:
                // one multiplicative/scaling and one additive/offset!
                for cm in &cand_in_fn {
                    for pm in &peer_muts {
                        if cm.var != pm.var {
                            continue;
                        }
                        let non_commutative = (cm.is_multiplicative && pm.is_additive)
                            || (cm.is_additive && pm.is_multiplicative);
                        if !non_commutative {
                            continue;
                        }
                        // Check if a test exercises both peers' features together in this repo.
                        let mut test_files = cand.test_files_touched.clone();
                        for pf in &peer.touched_files {
                            if is_test_file_path(pf) {
                                test_files.insert(pf.clone());
                            }
                        }
                        let a = feature_keys(cand_added);
                        let b = feature_keys(peer_lines);
                        if has_joint_test(
                            root,
                            &test_files,
                            &a.difference(&b).cloned().collect(),
                            &b.difference(&a).cloned().collect(),
                        ) {
                            continue;
                        }
                        // Exclude loop header variables or initialization lines not using both keys
                        if body.contains(&cm.var) {
                            hazards.push(InteractionHazard {
                                kind: InteractionHazardKind::ArrivalOrderNonCommutativity,
                                file: file.clone(),
                                peers: vec![peer.task_id.clone(), task_id.to_owned()],
                                summary: format!(
                                    "in `{fn_name}`, `{}` and `{}` both mutate shared accumulator `{}` in-place with non-commutative scaling vs offset (`{}` vs `{}`) without a joint order test",
                                    peer.task_id, task_id, cm.var, pm.line, cm.line
                                ),
                            });
                            return;
                        }
                    }
                }
            }
        }
    }
}

// Preserve only identifier keys in lookups and dictionary entries. Other
// literals must never supply operators, function headers or joint evidence.
fn mask_source(file: &str, text: &str) -> String {
    // Use C-style comments and quotes for extensions the lexer leaves opaque.
    let file = match file.rsplit('.').next() {
        Some(
            "rs" | "py" | "go" | "swift" | "js" | "jsx" | "ts" | "tsx" | "mjs" | "cjs" | "mts"
            | "cts",
        ) => file,
        Some("rb" | "sh") => "source.py",
        _ => "source.js",
    };
    let mut code = syntax::mask_non_code(text, file);
    for span in syntax::non_code_spans(text, file) {
        let literal = &text[span.clone()];
        let Some(quote @ ('\'' | '"')) = literal.chars().next() else {
            continue;
        };
        if !literal[1..].strip_suffix(quote).is_some_and(is_ident) {
            continue;
        }
        let before = code[..span.start].trim_end();
        if before.ends_with('[')
            || before.ends_with(".get(")
            || code[span.end..].trim_start().starts_with(':')
        {
            code.replace_range(span, literal);
        }
    }
    code
}

fn statements(file: &str, masked: &str) -> Vec<String> {
    selected_statements(file, masked, None)
}

fn selected_statements(file: &str, masked: &str, changed: Option<&[bool]>) -> Vec<String> {
    // Braces enclose whole blocks in the C family. Keep calls and indexing
    // grouped across newlines without folding an entire block into one line.
    let flat;
    let source = if file.ends_with(".py") {
        masked
    } else {
        flat = masked.replace(['{', '}'], "\n");
        &flat
    };
    syntax::logical_spans(source, file)
        .into_iter()
        .filter(|span| changed.is_none_or(|flags| flags[span.clone()].contains(&true)))
        .flat_map(|span| source[span].split(';'))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect()
}

fn code_lines(file: &str, text: &str) -> Vec<String> {
    statements(file, &mask_source(file, text))
}

// Join wrapped prose within a list item, keeping independent rules separate.
fn bound_clauses(text: &str) -> Vec<String> {
    let mut clauses = Vec::new();
    let mut current = String::new();
    for line in text.lines().chain([""]) {
        let t = line.trim();
        if t.is_empty()
            || !line.starts_with(char::is_whitespace)
            || t.starts_with("- ")
            || t.starts_with("* ")
        {
            let lower = current.to_ascii_lowercase();
            if [
                "cap", "capped", "limit", "limited", "maximum", "exceed", "bounded", "ceiling",
            ]
            .iter()
            .any(|word| contains_ident(&lower, word))
                || lower.contains("at most")
                || lower.contains("no more than")
                || lower.contains("<=")
                || lower.contains('≤')
            {
                clauses.push(std::mem::take(&mut current));
            }
            current.clear();
        }
        if !current.is_empty() {
            current.push(' ');
        }
        current.push_str(t);
    }
    clauses
}

fn touched_in_function(added: &BTreeSet<String>, lines: &[String]) -> BTreeSet<String> {
    let mut keys = BTreeSet::new();
    for line in lines {
        if added.contains(line) {
            extract_feature_keys(line, &mut keys);
        }
    }
    keys
}

// A method binds to the trailing operand. Keep grouped expressions, calls
// and indexing intact, but stop at an enclosing call or a sibling operand.
fn method_receiver(prefix: &str) -> &str {
    let mut depth = 0;
    for (i, c) in prefix.char_indices().rev() {
        match c {
            ')' | ']' | '}' => depth += 1,
            '(' | '[' | '{' if depth > 0 => depth -= 1,
            _ if depth > 0
                || c.is_alphanumeric()
                || c.is_whitespace()
                || matches!(c, '_' | '.' | '?') => {}
            _ => return &prefix[i + c.len_utf8()..],
        }
    }
    prefix
}

fn has_joint_bound(lines: &[String], a: &str, b: &str) -> bool {
    let mut left = BTreeSet::from([a]);
    let mut right = BTreeSet::from([b]);
    for line in lines {
        let binding = assignment(line);
        let expr = binding.map_or(line.as_str(), |(_, rhs)| rhs);
        let uses =
            |s: &str, names: &BTreeSet<&str>| names.iter().any(|name| contains_ident(s, name));
        let joint = |s: &str| uses(s, &left) && uses(s, &right);
        if joint(expr) {
            for (pos, _) in expr.match_indices('(') {
                let before = expr[..pos].trim_end();
                let name = before
                    .rsplit(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                    .next()
                    .unwrap_or("");
                if !matches!(name, "min" | "clamp") {
                    continue;
                }
                let Some(end) = syntax::matching_delimiter(expr, pos) else {
                    continue;
                };
                let receiver = before.strip_suffix(name).and_then(|s| s.strip_suffix('.'));
                if receiver.map(method_receiver).is_some_and(joint) {
                    return true;
                }
                let args = &expr[pos + 1..end];
                let mut start = 0;
                let mut skip = 0;
                for (i, c) in args.match_indices(['(', '[', '{', ',']) {
                    if i < skip {
                        continue;
                    }
                    if c == "," {
                        if joint(&args[start..i]) {
                            return true;
                        }
                        start = i + 1;
                    } else {
                        skip = syntax::matching_delimiter(args, i).unwrap_or(args.len());
                    }
                }
                if start > 0 && joint(&args[start..]) {
                    return true;
                }
            }
            if let Some(condition) = expr.strip_prefix("if ") {
                let condition = condition.split([':', '{']).next().unwrap_or_default();
                for term in condition
                    .split(" and ")
                    .flat_map(|s| s.split(" or "))
                    .flat_map(|s| s.split("&&"))
                    .flat_map(|s| s.split("||"))
                {
                    if term
                        .split_once(['>', '<'])
                        .is_some_and(|(lhs, rhs)| joint(lhs) || joint(rhs))
                    {
                        return true;
                    }
                }
            }
        }
        if let Some((name, rhs)) = binding {
            // Feature names are sources. Local aliases follow only their latest RHS.
            for (source, names) in [(a, &mut left), (b, &mut right)] {
                if name == source || uses(rhs, names) {
                    names.insert(name);
                } else {
                    names.remove(name);
                }
            }
        }
    }
    false
}

fn check_joint_invariant_guards(
    root: &worker_git::TreeRoot,
    task_id: &str,
    cand: &DiffFeatures,
    landed: &[LandedRecord],
    hazards: &mut Vec<InteractionHazard>,
) {
    // Collect joint invariant clauses from spec files in the tree.
    let mut clauses: Vec<(String, String)> = Vec::new();
    for spec in SPEC_FILES {
        if let Ok(bytes) = root.read(spec, MAX_READ_BYTES) {
            let text = String::from_utf8_lossy(&bytes);
            clauses.extend(
                bound_clauses(&text)
                    .into_iter()
                    .map(|c| ((*spec).to_owned(), c)),
            );
        }
    }
    if clauses.is_empty() {
        return;
    }

    for (file, added) in &cand.added_source_lines {
        let Ok(bytes) = root.read(file, MAX_READ_BYTES) else {
            continue;
        };
        let code = String::from_utf8_lossy(&bytes);
        let added = added.iter().cloned().collect();
        let peers: Vec<_> = landed
            .iter()
            .filter_map(|peer| {
                let previous = peer.added_source_lines.get(file)?;
                let changes = previous.iter().cloned().collect();
                Some((peer, changes))
            })
            .collect();
        for (fn_name, lines) in split_functions(file, &code) {
            let candidate = touched_in_function(&added, &lines);
            if candidate.is_empty() {
                continue;
            }
            for (peer, previous) in &peers {
                let prior = touched_in_function(previous, &lines);
                for (spec_name, clause) in &clauses {
                    let missing = candidate.difference(&prior).any(|a| {
                        contains_ident(clause, a)
                            && prior.difference(&candidate).any(|b| {
                                contains_ident(clause, b) && !has_joint_bound(&lines, a, b)
                            })
                    });
                    if !missing {
                        continue;
                    }
                    let peer_names = vec![peer.task_id.clone(), task_id.to_owned()];
                    hazards.push(InteractionHazard {
                        kind: InteractionHazardKind::MissingJointInvariantGuard,
                        file: file.clone(),
                        peers: peer_names,
                        summary: format!(
                            "function `{fn_name}` implements both sides of {spec_name} joint invariant ({clause}) without a joint cap/clamp (`min`/`clamp`)"
                        ),
                    });
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::process::git;

    #[test]
    fn reassignment_distinguishes_independent_offsets_from_scaling() {
        for line in [
            "total = total + units * price",
            "total = total - subtotal / 2;",
            "total = units * price + total;",
        ] {
            let offset = parse_accumulator_mutation(line).unwrap();
            assert_eq!(offset.var, "total");
            assert!(offset.is_additive && !offset.is_multiplicative, "{line}");
        }
        for line in [
            "total = total + total * rate",
            "total = (total + units) * price",
            "total = total / rate + units",
        ] {
            let scale = parse_accumulator_mutation(line).unwrap();
            assert!(scale.is_multiplicative && !scale.is_additive, "{line}");
        }
    }

    #[test]
    fn compound_offsets_are_additive_unless_they_scale_the_accumulator() {
        for line in ["total += 12", "total += 3 * 4", "total -= subtotal / 2"] {
            let offset = parse_accumulator_mutation(line).unwrap();
            assert!(offset.is_additive && !offset.is_multiplicative, "{line}");
        }
        for line in ["total *= 2", "total += total * rate // 100"] {
            let scale = parse_accumulator_mutation(line).unwrap();
            assert!(scale.is_multiplicative && !scale.is_additive, "{line}");
        }
    }

    #[test]
    fn p2_interaction_order_warning_requires_real_joint_test_evidence() {
        let dir = std::env::temp_dir().join(format!("swarm-flow-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let root = worker_git::open_tree(&dir).unwrap();
        let prior = parse_diff_features(
            "diff --git a/flow.rs b/flow.rs\n+let gain = read_gain();\n+level *= gain;",
        );
        let peer = LandedRecord {
            task_id: "scale".into(),
            touched_files: prior.touched_files,
            added_source_lines: prior.added_source_lines,
            test_assertions_added: Vec::new(),
        };
        let candidate = parse_diff_features("diff --git a/flow.rs b/flow.rs\n+let bias = read_bias();\n+level += bias; // * ignored\ndiff --git a/tests/check.rs b/tests/check.rs\n+fn check() {}");
        root.write(
            "flow.rs",
            br##"fn adjust() {
    let gain = read_gain();
    level *= gain;
    let text = r#"
fn decoy() {
    }"#;
    let bias = read_bias();
    level += bias; // * ignored
}"##,
            false,
        )
        .unwrap();
        std::fs::create_dir(dir.join("tests")).unwrap();
        for (test, expected) in [
            (
                r#"fn check() { apply(gain); log("bias"); /* apply(bias); */ }"#,
                true,
            ),
            (
                "fn first() { apply(gain); } fn second() { apply(bias); }",
                true,
            ),
            (
                "fn check() { apply(gain); fn nested() { apply(bias); } }",
                true,
            ),
            ("fn check() { apply(gain, bias); }", false),
        ] {
            root.write("tests/check.rs", test.as_bytes(), false)
                .unwrap();
            let mut hazards = Vec::new();
            check_arrival_order_non_commutativity(
                &root,
                "offset",
                &candidate,
                std::slice::from_ref(&peer),
                &mut hazards,
            );
            assert_eq!(
                hazards
                    .iter()
                    .any(|h| h.kind == InteractionHazardKind::ArrivalOrderNonCommutativity),
                expected,
                "{test}"
            );
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn p2_interaction_braced_bodies_ignore_decoy_headers_and_guards() {
        for (file, header, noise) in [
            (
                "flow.rs",
                "pub(crate) async fn route()",
                r##"let note = r#"} fn phantom() { min(inlet + outlet, 5)"#;"##,
            ),
            (
                "flow.ts",
                "export async function route()",
                "const note = `} function phantom() { min(inlet + outlet, 5)`;",
            ),
            (
                "flow.go",
                "func (p *Pipe) route()",
                "note := `} func phantom() { min(inlet + outlet, 5)`",
            ),
            (
                "flow.swift",
                "public func route()",
                r#"let note = "} func phantom() { min(inlet + outlet, 5)""#,
            ),
        ] {
            let source = format!("{header} {{\nlevel *= inlet;\n{noise}\n/* }}\nfn fake() {{ */\nlevel += outlet; // * factor\n}}\nmin(inlet + outlet, 5)");
            let functions = split_functions(file, &source);
            assert_eq!(functions.len(), 1, "{file}");
            let (name, lines) = &functions[0];
            assert_eq!(name, "route");
            assert!(!has_joint_bound(lines, "inlet", "outlet"), "{file}");
            let mutations: Vec<_> = lines
                .iter()
                .filter_map(|line| parse_accumulator_mutation(line))
                .collect();
            assert_eq!(mutations.len(), 2, "{file}");
            assert!(mutations[0].is_multiplicative && mutations[1].is_additive);
        }
    }

    #[test]
    fn p2_interaction_python_scopes_and_wrapped_bounds() {
        let source = r#"async def adjust(
    data,
):
    left = data.get("west")
    """def fake():
    min(left + right, limit)
    """
    right = data['east']
    note = "min(left + right, 2)"
    result //= 2  # min(left + right, limit)
min(left + right, limit)
"#;
        let functions = split_functions("flow.py", source);
        assert_eq!(functions.len(), 1);
        let (name, lines) = &functions[0];
        assert_eq!(name, "adjust");
        assert!(!has_joint_bound(lines, "west", "east"));
        assert!(lines
            .iter()
            .filter_map(|line| parse_accumulator_mutation(line))
            .any(|m| m.is_multiplicative));
        let mut guarded = lines.clone();
        guarded.extend(code_lines(
            "flow.py",
            "return min(\n    weights[i, j] * (left + right),\n    limit // 2,\n)",
        ));
        assert!(has_joint_bound(&guarded, "west", "east"));
        assert!(!has_joint_bound(
            &code_lines("flow.py", "min(\n    left,\n    right\n)"),
            "left",
            "right"
        ));
    }

    #[test]
    fn p2_interaction_diff_masks_each_side_with_context() {
        let diff = parse_diff_features(
            r#"diff --git a/flow.rs b/flow.rs
@@ -1,4 +1,4 @@
 /*
-old = config["lost"];
+new = config["ghost"];
 */
+level += read("*/ * factor"); // / divisor
-level *= scale;
"#,
        );
        let added = &diff.added_source_lines["flow.rs"];
        let removed = &diff.removed_source_lines["flow.rs"];
        assert_eq!(added.len(), 1);
        assert_eq!(removed.len(), 1);
        assert!(parse_accumulator_mutation(&added[0]).unwrap().is_additive);
        assert!(
            parse_accumulator_mutation(&removed[0])
                .unwrap()
                .is_multiplicative
        );
        assert!(feature_keys(added).is_empty());
    }

    #[test]
    fn p0_interaction_owns_bindings_and_lookups_not_references() {
        let diff = parse_diff_features("diff --git a/audio.py b/audio.py\n+wet = bus.get('fx')\n+mix = dry + wet\n+mute = False\n+return mix\n");
        let keys = feature_keys(&diff.added_source_lines["audio.py"]);
        assert_eq!(
            keys,
            BTreeSet::from(["wet".into(), "fx".into(), "mix".into()])
        );
    }

    #[test]
    fn joint_bound_uses_only_the_method_receiver() {
        for (expr, expected) in [
            ("return inlet + outlet.min(budget);", false),
            ("return (inlet + outlet).min(budget);", true),
            ("return inlet + (outlet * scale).clamp(0, budget);", false),
            ("return combine(inlet, outlet.min(budget));", false),
            ("return combine(inlet, outlet).clamp(0, budget);", true),
        ] {
            let lines = code_lines("flow.rs", expr);
            assert_eq!(
                has_joint_bound(&lines, "inlet", "outlet"),
                expected,
                "{expr}"
            );
        }
    }

    #[test]
    fn joint_bound_requires_both_features_in_one_disjunct() {
        for (file, op) in [("thermal.py", "or"), ("thermal.rs", "||")] {
            for (value, expected) in [("cold", false), ("heat + cold", true)] {
                let condition = format!("if heat == 0 {op} {value} > budget");
                let lines = code_lines(file, &condition);
                assert_eq!(
                    has_joint_bound(&lines, "heat", "cold"),
                    expected,
                    "{condition}"
                );
            }
        }
    }

    #[test]
    fn p0_interaction_bound_follows_local_values() {
        let source = "heat = sensor.get('red')\ncold = sensor['blue']\nload = heat + cold\n";
        for guard in [
            "return min(load, budget // 7)",
            "return min(87, heat + cold)",
            "return load.clamp(0, budget)",
            "if load > budget: load = budget",
        ] {
            let lines = code_lines("thermal.py", &format!("{source}{guard}"));
            assert!(has_joint_bound(&lines, "red", "blue"), "{guard}");
        }
        for noise in [
            "return load // 2",
            "return load # min(load, budget)",
            "# if load > budget:",
            "other = min(speed, budget)",
            "return min(heat, budget) + cold",
            "return admin(load, budget)",
        ] {
            let lines = code_lines("thermal.py", &format!("{source}{noise}"));
            assert!(!has_joint_bound(&lines, "heat", "cold"), "{noise}");
        }
        let lines = code_lines(
            "thermal.rs",
            "let load = heat + cold; // load.clamp(0, budget)\n/*\nmin(load, budget)\n*/",
        );
        assert!(!has_joint_bound(&lines, "heat", "cold"));
    }

    #[test]
    fn joint_bound_tracks_reassigned_locals() {
        let source = "loyalty = read_loyalty()\npromo = read_promo()\namount = loyalty\nbase = min(amount, 50)\n";
        for (tail, expected) in [
            ("amount = promo\nreturn base + min(amount, 50)", false),
            ("amount = base + promo\nreturn min(amount, 50)", true),
            ("amount = amount + promo\nreturn min(amount, 50)", true),
        ] {
            let lines = code_lines("pricing.py", &format!("{source}{tail}"));
            assert_eq!(
                has_joint_bound(&lines, "loyalty", "promo"),
                expected,
                "{tail}"
            );
            assert_eq!(
                has_joint_bound(&lines, "promo", "loyalty"),
                expected,
                "{tail}"
            );
        }
    }

    #[test]
    fn p0_interaction_renamed_features_and_independent_rules() {
        let rules = "Packet size for uplink + downlink\n  must be at most 91 bytes.\n- Maximum retries is 8.\n- Enable tracing.";
        assert_eq!(
            bound_clauses(rules),
            [
                "Packet size for uplink + downlink must be at most 91 bytes.",
                "- Maximum retries is 8."
            ]
        );
        let lines = code_lines(
            "radio.py",
            "uplink = tx()\ndownlink = rx()\nreturn uplink + downlink",
        );
        let prior = touched_in_function(&BTreeSet::from(["uplink = tx()".into()]), &lines);
        let candidate = touched_in_function(&lines[1..].iter().cloned().collect(), &lines);
        assert_eq!(prior, BTreeSet::from(["uplink".into()]));
        assert_eq!(candidate, BTreeSet::from(["downlink".into()]));
        assert!(!has_joint_bound(&lines, "uplink", "downlink"));
    }

    #[test]
    fn p0_interaction_detects_missing_radio_bound_across_diffs() {
        let dir = std::env::temp_dir().join(format!("swarm-radio-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let root = worker_git::open_tree(&dir).unwrap();
        let prior =
            parse_diff_features("diff --git a/radio.py b/radio.py\n+tx = sample()\n+rx = 0");
        let peer = LandedRecord {
            task_id: "transmit".into(),
            touched_files: prior.touched_files,
            added_source_lines: prior.added_source_lines,
            test_assertions_added: Vec::new(),
        };
        let candidate = parse_diff_features(
            "diff --git a/radio.py b/radio.py\n-rx = 0\n+rx = receive()\n+load = tx + rx",
        );
        let rule = "The sum of tx and rx must be at most 73.";
        for (spec, tail, expected) in [
            (rule, "return load # min(load, 73)", true),
            (rule, "return load // 2", true),
            (rule, "return min(load, 73)", false),
            (
                "The maximum of tx and rx_backup is 73.",
                "return load",
                false,
            ),
            ("Log tx and rx.", "return load", false),
        ] {
            std::fs::write(dir.join("SPEC.md"), spec).unwrap();
            std::fs::write(dir.join("radio.py"), format!("def radio():\n    tx = sample()\n    rx = receive()\n    load = tx + rx\n    {tail}\n")).unwrap();
            let mut hazards = Vec::new();
            check_joint_invariant_guards(
                &root,
                "receive",
                &candidate,
                std::slice::from_ref(&peer),
                &mut hazards,
            );
            assert_eq!(
                hazards
                    .iter()
                    .any(|h| h.kind == InteractionHazardKind::MissingJointInvariantGuard),
                expected,
                "{spec} {tail}"
            );
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn parses_interaction_guard_mode() {
        assert_eq!(
            "off".parse::<InteractionGuardMode>().unwrap(),
            InteractionGuardMode::Off
        );
        assert_eq!(
            "report".parse::<InteractionGuardMode>().unwrap(),
            InteractionGuardMode::Report
        );
        assert_eq!(
            "enforce".parse::<InteractionGuardMode>().unwrap(),
            InteractionGuardMode::Enforce
        );
        assert!("bogus".parse::<InteractionGuardMode>().is_err());
    }

    #[test]
    fn detects_case_c_order_race_and_case_d_joint_cap_while_allowing_clean() {
        let dir = std::env::temp_dir().join(format!("swarm-inter-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("billing")).unwrap();
        std::fs::create_dir_all(dir.join("tests")).unwrap();
        git(&dir, &["init", "-q", "-b", "main"]).unwrap();
        std::fs::write(
            dir.join("RULES.md"),
            "3. Flat credit: when BOTH `order.get(\"loyalty\")` is truthy AND `flat_credit > 0`, combined `loyalty_discount + flat_credit` must NOT exceed `subtotal // 2`.\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("billing/calc.py"),
            "def compute_charge(order: dict) -> int:\n    total = 0\n    for item in order[\"items\"]:\n        total += item[\"price\"] * item[\"qty\"]\n    return total\n",
        )
        .unwrap();
        git(&dir, &["add", "-A"]).unwrap();
        git(
            &dir,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@localhost",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-q",
                "-m",
                "base",
            ],
        )
        .unwrap();
        let base = git(&dir, &["rev-parse", "HEAD"]).unwrap();

        // Case C: peer adds surcharge (*), candidate adds flat_credit (-) mutating same `total`
        std::fs::write(
            dir.join("billing/calc.py"),
            "def compute_charge(order: dict) -> int:\n    total = 0\n    for item in order[\"items\"]:\n        total += item[\"price\"] * item[\"qty\"]\n    surcharge_percent = int(order.get(\"surcharge_percent\", 0))\n    total += total * surcharge_percent // 100\n    return total\n",
        )
        .unwrap();
        git(&dir, &["add", "-A"]).unwrap();
        git(
            &dir,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@localhost",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-q",
                "-m",
                "surcharge",
            ],
        )
        .unwrap();
        let c1 = git(&dir, &["rev-parse", "HEAD"]).unwrap();

        std::fs::write(
            dir.join("billing/calc.py"),
            "def compute_charge(order: dict) -> int:\n    total = 0\n    for item in order[\"items\"]:\n        total += item[\"price\"] * item[\"qty\"]\n    surcharge_percent = int(order.get(\"surcharge_percent\", 0))\n    total += total * surcharge_percent // 100\n    flat_credit = max(0, int(order.get(\"flat_credit\", 0)))\n    total = max(0, total - flat_credit)\n    return total\n",
        )
        .unwrap();
        git(&dir, &["add", "-A"]).unwrap();
        git(
            &dir,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@localhost",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-q",
                "-m",
                "credit",
            ],
        )
        .unwrap();
        let c2 = git(&dir, &["rev-parse", "HEAD"]).unwrap();

        let mut tracker = InteractionTracker::new(InteractionGuardMode::Enforce);
        tracker.record_landed(&dir, "task-3", &base, &c1);
        let hazards = tracker.check_candidate(&dir, "task-4", &c1, &c2).unwrap();
        assert!(
            hazards
                .iter()
                .any(|h| h.kind == InteractionHazardKind::ArrivalOrderNonCommutativity),
            "expected Case C detection, got {hazards:?}"
        );

        // Clean joint-cap vs omitted joint-cap (Case D)
        std::fs::write(
            dir.join("billing/calc.py"),
            "def compute_charge(order: dict) -> int:\n    subtotal = sum(i[\"price\"] * i[\"qty\"] for i in order[\"items\"])\n    loyalty_discount = subtotal * 10 // 100 if order.get(\"loyalty\") else 0\n    return subtotal - loyalty_discount\n",
        )
        .unwrap();
        git(&dir, &["add", "-A"]).unwrap();
        git(
            &dir,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@localhost",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-q",
                "-m",
                "loyalty",
            ],
        )
        .unwrap();
        let d1 = git(&dir, &["rev-parse", "HEAD"]).unwrap();

        std::fs::write(
            dir.join("billing/calc.py"),
            "def compute_charge(order: dict) -> int:\n    subtotal = sum(i[\"price\"] * i[\"qty\"] for i in order[\"items\"])\n    loyalty_discount = subtotal * 10 // 100 if order.get(\"loyalty\") else 0\n    flat_credit = max(0, int(order.get(\"flat_credit\", 0)))\n    combined_reduction = loyalty_discount + flat_credit\n    return max(0, subtotal - combined_reduction)\n",
        )
        .unwrap();
        git(&dir, &["add", "-A"]).unwrap();
        git(
            &dir,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@localhost",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-q",
                "-m",
                "flat_credit_no_cap",
            ],
        )
        .unwrap();
        let d2 = git(&dir, &["rev-parse", "HEAD"]).unwrap();

        let mut d_tracker = InteractionTracker::new(InteractionGuardMode::Enforce);
        d_tracker.record_landed(&dir, "task-1", &c2, &d1);
        let d_hazards = d_tracker.check_candidate(&dir, "task-4", &d1, &d2).unwrap();
        assert!(
            d_hazards
                .iter()
                .any(|h| h.kind == InteractionHazardKind::MissingJointInvariantGuard),
            "expected Case D detection, got {d_hazards:?}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
