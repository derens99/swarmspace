//! Symbol-level Serializable Snapshot Isolation (SSI) and monotonicity
//! classification engine.
//!
//! Wraps [`swarm_coord::ConeLedger`] with deeper cross-file symbol extraction,
//! diff monotonicity classification (`AdditiveOnly` / `InternalBodyOnly` /
//! `InterfaceMutating`), and actionable peer-attributed [`SsiHazard`]
//! diagnostics so concurrent cross-file write-skew and read-write hazards
//! (CAID) are caught before bad landings reach trunk.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io;
use std::ops::Bound;
use std::path::{Component, Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicUsize, Ordering};

use swarm_coord::{ConeLedger, ConflictReason, DepCone, LinearizeVerdict};
use swarm_syntax::{is_ident_continue, is_ident_start, is_keyword_or_std_type};

use crate::cochange::CoChangeGraph;
use crate::gate_pool::{extract_dep_cone_from_diff, extract_dep_cone_with_cochange};
use crate::intent::{
    compute_blast_radius, defined_name, diff_files, is_comment_token, is_source, syntax_path,
    HunkSide, SignatureMutation,
};
use crate::process::{checked, git_command};
use crate::syntax;

/// Policy governing how the coordinator responds to detected SSI hazards.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SsiMode {
    /// SSI checking disabled.
    #[default]
    Off,
    /// On hazard, force a full-suite test gate (bypassing narrowed tests) and
    /// attach the SSI hazard summary to failure diagnostics.
    Escalate,
    /// On hazard, reject the candidate immediately with an actionable SSI
    /// diagnostic so the worker or repair agent rebases against the peer edit.
    Strict,
}

impl SsiMode {
    /// Canonical lowercase configuration/flag spelling.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Escalate => "escalate",
            Self::Strict => "strict",
        }
    }

    /// True when SSI checking is active (`Escalate` or `Strict`).
    pub fn is_enabled(&self) -> bool {
        !matches!(self, Self::Off)
    }
}

impl fmt::Display for SsiMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for SsiMode {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "off" => Ok(Self::Off),
            "escalate" => Ok(Self::Escalate),
            "strict" => Ok(Self::Strict),
            other => Err(format!(
                "invalid SSI mode '{other}': expected 'off', 'escalate', or 'strict'"
            )),
        }
    }
}

/// Structural monotonicity class of a candidate diff.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Monotonicity {
    /// Only new files or pure additions of new symbols/imports/tests with no
    /// removed non-blank/non-comment source lines.
    #[default]
    AdditiveOnly,
    /// Modifies existing source lines inside function/method bodies without
    /// mutating or removing any symbol signature or return type.
    InternalBodyOnly,
    /// Mutates a symbol signature, changes a return type, or removes an
    /// existing symbol.
    InterfaceMutating,
}

impl Monotonicity {
    /// Canonical lowercase string label.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::AdditiveOnly => "additive-only",
            Self::InternalBodyOnly => "internal-body-only",
            Self::InterfaceMutating => "interface-mutating",
        }
    }

    /// True when the change is purely additive (monotone).
    pub fn is_monotone(&self) -> bool {
        matches!(self, Self::AdditiveOnly)
    }
}

impl fmt::Display for Monotonicity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Enriched dependency cone combining path/symbol read-write sets with diff
/// monotonicity and interface blast radius.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SemanticCone {
    pub cone: DepCone,
    pub monotonicity: Monotonicity,
    pub mutated_interfaces: Vec<SignatureMutation>,
    pub removed_symbols: BTreeSet<String>,
    pub added_symbols: BTreeSet<String>,
}

/// Peer-attributed SSI concurrency hazard detected against already-landed work.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SsiHazard {
    pub task_id: String,
    pub reason: ConflictReason,
    pub conflicting_symbols: Vec<String>,
    pub conflicting_paths: Vec<String>,
    pub peer_tasks: Vec<String>,
    pub summary: String,
}

/// Counters tracking [`SsiGuard`] activity across a run.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SsiStats {
    pub checked: usize,
    pub monotone_landed: usize,
    pub hazards_detected: usize,
    pub escalations: usize,
    pub strict_rejections: usize,
}

/// Extract a [`SemanticCone`] from `base..commit` in `repo`, optionally
/// expanding `read_paths` via a [`CoChangeGraph`].
pub fn extract_semantic_cone(
    repo: &Path,
    base: &str,
    commit: &str,
    cochange: Option<&CoChangeGraph>,
) -> io::Result<SemanticCone> {
    let diff_output = checked(
        git_command(repo).args([
            "-c",
            "core.quotePath=false",
            "diff",
            // Include both blob windows around continuation-only edits.
            "--unified=128",
            "--no-renames",
            base,
            commit,
        ]),
        "compute diff for semantic cone",
    )?;
    let diff = String::from_utf8_lossy(&diff_output.stdout);
    // Keep dependency reads scoped to the ordinary diff. The larger
    // signature windows must not introduce reads of unrelated functions.
    let cone = extract_dep_cone_with_cochange(repo, base, commit, cochange)?;
    Ok(classify_diff(&diff, cone))
}

/// Extract a [`SemanticCone`] directly from unified diff text (with optional
/// `repo_root` to resolve sibling imports on disk).
pub fn extract_semantic_cone_from_diff(diff: &str, repo_root: Option<&Path>) -> SemanticCone {
    classify_diff(diff, extract_dep_cone_from_diff(diff, repo_root))
}

fn classify_diff(diff: &str, mut cone: DepCone) -> SemanticCone {
    let blast = compute_blast_radius(diff);
    cone.write_symbols
        .extend(blast.signature_mutations.iter().map(|m| m.symbol.clone()));
    cone.write_symbols
        .extend(blast.added_symbols.iter().cloned());

    // The dependency cone includes reads from narrow context as well as
    // import and co-change paths. Keep those reads only for visible tokens
    // in the wider window. Don't introduce reads from unrelated context.
    let inherited = std::mem::take(&mut cone.read_symbols);
    let mut removed_hub_content = false;
    let mut has_removed_source_code = false;
    for file in diff_files(diff) {
        let hub = is_append_only_hub_path(file.path);
        removed_hub_content |= hub && file.deleted;
        let path = syntax_path(file.path);
        for (header, old, new) in file.hunks {
            if !is_source(file.path) {
                removed_hub_content |= hub && old.changed.contains(&true);
                continue;
            }
            for (side, removed) in [(old, true), (new, false)] {
                let changes = scan_hunk_side(path, header, side, &inherited, &mut cone);
                if removed {
                    has_removed_source_code |= changes.code;
                    removed_hub_content |= hub && changes.import;
                }
            }
        }
    }

    // Keep read_symbols disjoint from symbols written by this same diff.
    cone.read_symbols
        .retain(|sym| !cone.write_symbols.contains(sym));

    let monotonicity = if removed_hub_content
        || !blast.signature_mutations.is_empty()
        || !blast.removed_symbols.is_empty()
        || !blast.return_type_changes.is_empty()
    {
        Monotonicity::InterfaceMutating
    } else if !has_removed_source_code {
        Monotonicity::AdditiveOnly
    } else {
        Monotonicity::InternalBodyOnly
    };

    SemanticCone {
        cone,
        monotonicity,
        mutated_interfaces: blast.signature_mutations,
        removed_symbols: blast.removed_symbols,
        added_symbols: blast.added_symbols,
    }
}

#[derive(Default)]
struct SourceEdits {
    code: bool,
    import: bool,
}

fn scan_hunk_side(
    path: &str,
    header: &str,
    side: HunkSide,
    inherited: &BTreeSet<String>,
    cone: &mut DepCone,
) -> SourceEdits {
    let mut edits = SourceEdits::default();
    let mut enclosing = parse_hunk_enclosing_symbol(header);
    let code = syntax::mask_non_code(&side.raw, path);
    let mut changes = side.changed.into_iter();
    // A removed literal alone is still a body edit, even though
    // none of its contents should contribute symbol reads.
    let mut literals = syntax::non_code_spans(&side.raw, path)
        .filter(|span| !is_comment_token(&side.raw[span.clone()], path))
        .peekable();
    for group in syntax::logical_spans(&side.raw, path) {
        let import = syntax::is_import(&code[group.clone()], path);
        let mut offset = group.start;
        for line in code[group].split_inclusive('\n') {
            let changed = changes.next().unwrap_or(false);
            while literals.next_if(|span| span.end <= offset).is_some() {}
            offset += line.len();
            let literal = literals.peek().is_some_and(|span| span.start < offset);
            for word in line.split(|c: char| !c.is_alphanumeric() && c != '_') {
                if inherited.contains(word) {
                    cone.read_symbols.insert(word.to_owned());
                }
            }
            if !changed {
                if let Some(name) = defined_name(line).filter(|_| line.contains('(')) {
                    enclosing = Some(name.to_owned());
                } else if is_top_level_block_closer(line) {
                    enclosing = None;
                }
                continue;
            }
            if !literal && line.trim().is_empty() {
                continue;
            }
            edits.code = true;
            edits.import |= import;
            if line.starts_with([' ', '\t']) && defined_name(line).is_none() {
                if let Some(name) = &enclosing {
                    cone.write_symbols.insert(name.clone());
                }
            }
            if is_top_level_block_closer(line) {
                enclosing = None;
            }
            extract_deep_symbol_refs(line, import, &cone.write_symbols, &mut cone.read_symbols);
        }
    }
    edits
}

/// Extract the symbol name from a unified diff hunk header context tail, e.g.
/// `@@ -12,4 +12,4 @@ pub fn compute_tax(amount: u64) -> u64 {`.
fn parse_hunk_enclosing_symbol(header: &str) -> Option<String> {
    let rest = header.strip_prefix("@@")?;
    let (_, tail) = rest.split_once("@@")?;
    let ctx = tail.trim();
    if ctx.is_empty() {
        return None;
    }
    defined_name(ctx).map(str::to_owned)
}

fn is_top_level_block_closer(line: &str) -> bool {
    let starts_col0 = !line.starts_with(' ') && !line.starts_with('\t');
    let trimmed = line.trim();
    starts_col0 && (trimmed == "}" || trimmed == "};" || defined_name(trimmed).is_some())
}

/// Deep cross-file symbol reference scanner catching calls (`foo(`, `obj.method(`,
/// `foo::<T>(`, `mac!(`), qualified paths (`Type::method`, `use crate::foo::Bar`),
/// imports, and PascalCase type/Swift references.
fn extract_deep_symbol_refs(
    code: &str,
    is_import_line: bool,
    write_symbols: &BTreeSet<String>,
    read_symbols: &mut BTreeSet<String>,
) {
    let defined_on_line = defined_name(code);
    let bytes = code.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if is_ident_start(bytes[i]) {
            let start = i;
            i += 1;
            while i < bytes.len() && is_ident_continue(bytes[i]) {
                i += 1;
            }
            let ident = &code[start..i];
            if ident.len() < 2
                || is_keyword_or_std_type(ident)
                || defined_on_line == Some(ident)
                || write_symbols.contains(ident)
            {
                continue;
            }

            let prev = code[..start].trim_end();
            let after = code[i..].trim_start();
            let next_byte = after.as_bytes().first().copied();

            let is_call = next_byte == Some(b'(')
                || after.starts_with("::<")
                || after.starts_with("!(")
                || after.starts_with("![")
                || after.starts_with("!{");
            let is_path_member = prev.ends_with("::") || code[i..].starts_with("::");
            let is_dot_call = prev.ends_with('.') && is_call;
            let is_pascal_type_ref = (is_pascal_case(ident) || is_upper_snake_const(ident))
                && (prev.ends_with(':')
                    || prev.ends_with("->")
                    || prev.ends_with('<')
                    || prev.ends_with(',')
                    || prev.ends_with('.')
                    || ends_with_word(prev, "as")
                    || ends_with_word(prev, "is")
                    || ends_with_word(prev, "impl")
                    || ends_with_word(prev, "for")
                    || ends_with_word(prev, "new")
                    || ends_with_word(prev, "extends")
                    || ends_with_word(prev, "implements")
                    || matches!(
                        next_byte,
                        Some(b'{' | b'(' | b'.' | b':' | b'<' | b'>' | b'?' | b'!' | b'[' | b',')
                    ));

            if is_call || is_path_member || is_dot_call || is_import_line || is_pascal_type_ref {
                read_symbols.insert(ident.to_owned());
            }
        } else {
            i += 1;
        }
    }
}

fn ends_with_word(s: &str, word: &str) -> bool {
    let Some(before) = s.strip_suffix(word) else {
        return false;
    };
    before
        .as_bytes()
        .last()
        .is_none_or(|&b| !is_ident_continue(b))
}

fn is_upper_snake_const(ident: &str) -> bool {
    ident.len() >= 3
        && ident.contains('_')
        && ident
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
}

fn is_pascal_case(ident: &str) -> bool {
    let mut chars = ident.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    ident.len() >= 3 && first.is_ascii_uppercase() && chars.any(|c| c.is_ascii_lowercase())
}

/// Stateful symbol-level SSI guard tracking landed [`SemanticCone`]s and their
/// versioned read/write ledger across a run.
#[derive(Debug)]
pub struct SsiGuard {
    mode: SsiMode,
    ledger: ConeLedger,
    landed: BTreeMap<u64, (String, SemanticCone)>,
    checked: AtomicUsize,
    monotone_landed: usize,
    hazards_detected: AtomicUsize,
    escalations: usize,
    strict_rejections: usize,
}

impl Clone for SsiGuard {
    fn clone(&self) -> Self {
        Self {
            mode: self.mode,
            ledger: self.ledger.clone(),
            landed: self.landed.clone(),
            checked: AtomicUsize::new(self.checked.load(Ordering::Relaxed)),
            monotone_landed: self.monotone_landed,
            hazards_detected: AtomicUsize::new(self.hazards_detected.load(Ordering::Relaxed)),
            escalations: self.escalations,
            strict_rejections: self.strict_rejections,
        }
    }
}

impl SsiGuard {
    /// Create a fresh guard operating in `mode`.
    pub fn new(mode: SsiMode) -> Self {
        Self {
            mode,
            ledger: ConeLedger::new(),
            landed: BTreeMap::new(),
            checked: AtomicUsize::new(0),
            monotone_landed: 0,
            hazards_detected: AtomicUsize::new(0),
            escalations: 0,
            strict_rejections: 0,
        }
    }

    /// Active [`SsiMode`].
    pub fn mode(&self) -> SsiMode {
        self.mode
    }

    /// Current monotonically increasing landing version (`0` before first landing).
    pub fn tip_version(&self) -> u64 {
        self.ledger.tip_version()
    }

    /// Read-only view of the underlying [`ConeLedger`].
    pub fn ledger(&self) -> &ConeLedger {
        &self.ledger
    }

    /// Check whether `candidate` (produced from `base_version`) conflicts with
    /// any peer landed in `(base_version, tip_version]`.
    ///
    /// Returns `None` when:
    /// - `mode` is [`SsiMode::Off`],
    /// - `base_version == tip_version` (no concurrent peer landed since base),
    /// - the dependency cones are disjoint, or
    /// - `candidate` and all overlapping peers are `AdditiveOnly` with zero
    ///   symbol overlap touching only shared append-only hub paths (such as
    ///   `src/lib.rs` or `Cargo.toml`).
    ///
    /// Any symbol-level `WriteSkew`, `ReadWrite`, or `WriteWrite` overlap
    /// always produces an [`SsiHazard`].
    pub fn check_candidate(
        &self,
        task_id: &str,
        base_version: u64,
        candidate: &SemanticCone,
    ) -> Option<SsiHazard> {
        self.checked.fetch_add(1, Ordering::Relaxed);
        if !self.mode.is_enabled() || base_version == self.ledger.tip_version() {
            return None;
        }

        let verdict = self
            .ledger
            .can_linearize(base_version, &candidate.cone, &[]);
        let LinearizeVerdict::Conflict {
            reason,
            overlapping_paths,
            overlapping_symbols,
        } = verdict
        else {
            return None;
        };

        let conflicting_paths: Vec<String> = overlapping_paths
            .iter()
            .map(|p| normalize_path(p))
            .filter(|p| !p.is_empty())
            .collect();
        let conflicting_symbols: Vec<String> = overlapping_symbols.iter().cloned().collect();

        let mut peer_tasks: Vec<String> = Vec::new();
        let mut peer_seen: BTreeSet<String> = BTreeSet::new();
        let mut all_matching_peers_additive = true;
        let mut symbol_origin_file: Option<String> = None;

        for (_, (peer_id, peer_cone)) in self
            .landed
            .range((Bound::Excluded(base_version), Bound::Unbounded))
        {
            let sym_hit = peer_matches_symbols(&reason, peer_cone, &conflicting_symbols);
            let path_hit = peer_matches_paths(&reason, peer_cone, &conflicting_paths);
            if sym_hit || path_hit {
                if !peer_cone.monotonicity.is_monotone() {
                    all_matching_peers_additive = false;
                }
                if symbol_origin_file.is_none() {
                    symbol_origin_file =
                        find_symbol_file(peer_cone, &conflicting_symbols, &conflicting_paths);
                }
                if peer_seen.insert(peer_id.clone()) {
                    peer_tasks.push(peer_id.clone());
                }
            }
        }

        // Purely additive concurrent registrations in shared append-only hub
        // files with ZERO symbol overlap are commutative, not semantic skew.
        if candidate.monotonicity == Monotonicity::AdditiveOnly
            && conflicting_symbols.is_empty()
            && !conflicting_paths.is_empty()
            && conflicting_paths.iter().all(|p| is_append_only_hub_path(p))
            && all_matching_peers_additive
        {
            return None;
        }

        let summary = format_hazard_summary(
            &reason,
            &peer_tasks,
            &conflicting_symbols,
            &conflicting_paths,
            symbol_origin_file.as_deref(),
        );
        self.hazards_detected.fetch_add(1, Ordering::Relaxed);

        Some(SsiHazard {
            task_id: task_id.to_owned(),
            reason,
            conflicting_symbols,
            conflicting_paths,
            peer_tasks,
            summary,
        })
    }

    /// Record an accepted landing, advancing the version ledger and storing
    /// the peer's [`SemanticCone`] for future hazard attribution.
    pub fn record_landed(&mut self, task_id: &str, cone: SemanticCone) -> u64 {
        if cone.monotonicity.is_monotone() {
            self.monotone_landed += 1;
        }
        let version = self.ledger.record_landed(cone.cone.clone());
        self.landed.insert(version, (task_id.to_owned(), cone));
        version
    }

    /// Record that a detected hazard triggered full-suite gate escalation.
    pub fn record_escalation(&mut self) {
        self.escalations += 1;
    }

    /// Record that a detected hazard rejected a candidate in strict SSI mode.
    pub fn record_rejection(&mut self) {
        self.strict_rejections += 1;
    }

    /// Snapshot of SSI guard statistics.
    pub fn stats(&self) -> SsiStats {
        SsiStats {
            checked: self.checked.load(Ordering::Relaxed),
            monotone_landed: self.monotone_landed,
            hazards_detected: self.hazards_detected.load(Ordering::Relaxed),
            escalations: self.escalations,
            strict_rejections: self.strict_rejections,
        }
    }
}

fn normalize_path(path: &Path) -> String {
    let cleaned = path.to_string_lossy().replace('\\', "/");
    let mut parts: Vec<String> = Vec::new();
    for comp in Path::new(&cleaned).components() {
        match comp {
            Component::CurDir | Component::RootDir | Component::Prefix(_) => {}
            Component::ParentDir => {
                if parts.pop().is_none() {
                    return String::new();
                }
            }
            Component::Normal(seg) => {
                if let Some(s) = seg.to_str() {
                    if !s.is_empty() {
                        parts.push(s.to_owned());
                    }
                }
            }
        }
    }
    parts.join("/")
}

fn paths_overlap(a: &str, b: &str) -> bool {
    if a.is_empty() || b.is_empty() || a == b {
        return true;
    }
    let (short, long) = if a.len() < b.len() { (a, b) } else { (b, a) };
    long.starts_with(short) && long.as_bytes()[short.len()] == b'/'
}

fn peer_matches_symbols(reason: &ConflictReason, peer: &SemanticCone, symbols: &[String]) -> bool {
    if symbols.is_empty() {
        return false;
    }
    match reason {
        ConflictReason::WriteWrite | ConflictReason::ReadWrite => {
            symbols.iter().any(|s| peer.cone.write_symbols.contains(s))
        }
        ConflictReason::WriteSkew => symbols
            .iter()
            .any(|s| peer.cone.read_symbols.contains(s) || peer.cone.write_symbols.contains(s)),
        ConflictReason::ActiveGateConflict | ConflictReason::InvalidBaseVersion => symbols
            .iter()
            .any(|s| peer.cone.write_symbols.contains(s) || peer.cone.read_symbols.contains(s)),
    }
}

fn peer_matches_paths(reason: &ConflictReason, peer: &SemanticCone, paths: &[String]) -> bool {
    if paths.is_empty() {
        return false;
    }
    let touches = |set: &BTreeSet<PathBuf>| {
        set.iter().any(|pp| {
            let norm = normalize_path(pp);
            paths.iter().any(|cp| paths_overlap(&norm, cp))
        })
    };
    match reason {
        ConflictReason::WriteWrite | ConflictReason::ReadWrite => touches(&peer.cone.write_paths),
        ConflictReason::WriteSkew => {
            touches(&peer.cone.read_paths) || touches(&peer.cone.write_paths)
        }
        ConflictReason::ActiveGateConflict | ConflictReason::InvalidBaseVersion => {
            touches(&peer.cone.write_paths) || touches(&peer.cone.read_paths)
        }
    }
}

fn find_symbol_file(
    peer: &SemanticCone,
    symbols: &[String],
    conflicting_paths: &[String],
) -> Option<String> {
    for sym in symbols {
        if let Some(m) = peer.mutated_interfaces.iter().find(|m| &m.symbol == sym) {
            return Some(m.file.clone());
        }
    }
    if let Some(first) = conflicting_paths.first() {
        return Some(first.clone());
    }
    peer.cone
        .write_paths
        .iter()
        .next()
        .map(|p| normalize_path(p))
        .filter(|p| !p.is_empty())
}

fn is_append_only_hub_path(path: &str) -> bool {
    let base = path.rsplit('/').next().unwrap_or(path);
    matches!(
        base,
        "lib.rs"
            | "mod.rs"
            | "main.rs"
            | "index.ts"
            | "index.tsx"
            | "index.js"
            | "index.jsx"
            | "__init__.py"
            | "Cargo.toml"
            | "package.json"
            | "pyproject.toml"
            | "go.mod"
            | "Package.swift"
            | "CHANGELOG.md"
            | "README.md"
    )
}

fn reason_label(reason: &ConflictReason) -> &'static str {
    match reason {
        ConflictReason::WriteWrite => "WriteWrite",
        ConflictReason::ReadWrite => "ReadWrite",
        ConflictReason::WriteSkew => "WriteSkew",
        ConflictReason::ActiveGateConflict => "ActiveGateConflict",
        ConflictReason::InvalidBaseVersion => "InvalidBaseVersion",
    }
}

fn format_hazard_summary(
    reason: &ConflictReason,
    peer_tasks: &[String],
    conflicting_symbols: &[String],
    conflicting_paths: &[String],
    origin_file: Option<&str>,
) -> String {
    let label = reason_label(reason);
    let peers = if peer_tasks.is_empty() {
        "a concurrent peer".to_owned()
    } else if peer_tasks.len() == 1 {
        format!("peer {}", peer_tasks[0])
    } else {
        format!("peers {}", peer_tasks.join(", "))
    };
    let in_file = origin_file.map(|f| format!(" in {f}")).unwrap_or_default();

    if !conflicting_symbols.is_empty() {
        let syms = conflicting_symbols
            .iter()
            .take(4)
            .map(|s| format!("'{s}'"))
            .collect::<Vec<_>>()
            .join(", ");
        let noun = if conflicting_symbols.len() == 1 {
            "symbol"
        } else {
            "symbols"
        };
        match reason {
            ConflictReason::ReadWrite => format!(
                "SSI {label}: {peers} mutated {noun} {syms}{in_file} after your base; your diff references {syms}"
            ),
            ConflictReason::WriteSkew => format!(
                "SSI {label}: {peers} read {noun} {syms}{in_file} after your base; your diff mutates {syms}"
            ),
            ConflictReason::WriteWrite => format!(
                "SSI {label}: {peers} also modified {noun} {syms}{in_file} after your base"
            ),
            _ => format!("SSI {label}: {peers} conflicted on {noun} {syms}{in_file}"),
        }
    } else if !conflicting_paths.is_empty() {
        let paths = conflicting_paths
            .iter()
            .take(4)
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        match reason {
            ConflictReason::ReadWrite => format!(
                "SSI {label}: {peers} modified {paths} after your base; your diff depends on {paths}"
            ),
            ConflictReason::WriteSkew => format!(
                "SSI {label}: {peers} depended on {paths} after your base; your diff modifies {paths}"
            ),
            _ => format!("SSI {label}: {peers} also modified {paths} after your base"),
        }
    } else {
        format!("SSI {label}: {peers} invalidated your base snapshot")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn p2_signatures_mask_multiline_prose_and_preserve_real_calls() {
        let diff = r##"diff --git a/core.rs b/core.rs
@@ -1,3 +1,4 @@
 let sample = r#"
-fn imaginary() { phantom(); }
+fn fictional() { ghost(); }
 "#;
+/* hidden(); */ actual();
"##;
        let sem = extract_semantic_cone_from_diff(diff, None);
        assert_eq!(sem.monotonicity, Monotonicity::InternalBodyOnly);
        assert!(sem.cone.write_symbols.is_empty());
        assert!(sem.cone.read_symbols.contains("actual"));
        for name in ["imaginary", "fictional", "phantom", "ghost", "hidden"] {
            assert!(!sem.cone.read_symbols.contains(name), "{name}");
        }
    }

    #[test]
    fn p2_signatures_import_groups_and_hub_deletions() {
        let diff = "diff --git a/index.ts b/index.ts
@@ -1,3 +1,4 @@
 export {
-    previous,
+    current,
 } from './api';
+export function work(input: string) { return input; }
";
        let sem = extract_semantic_cone_from_diff(diff, None);
        assert_eq!(sem.monotonicity, Monotonicity::InterfaceMutating);
        assert!(sem.cone.read_symbols.contains("current"));
        assert!(!sem.cone.read_symbols.contains("input"));
        let deletion = "diff --git a/lib.rs b/lib.rs\ndeleted file mode 100644\n";
        assert_eq!(
            extract_semantic_cone_from_diff(deletion, None).monotonicity,
            Monotonicity::InterfaceMutating
        );
    }

    #[test]
    fn p1_semantic_manifest_removals_are_not_append_only() {
        for path in ["pkg/Cargo.toml", "package.json", "pyproject.toml", "go.mod"] {
            let header = format!("diff --git a/{path} b/{path}\n");
            for change in ["deleted file mode 100644\n", "@@ -1 +1 @@\n-old\n+new\n"] {
                let sem = extract_semantic_cone_from_diff(&format!("{header}{change}"), None);
                assert_eq!(sem.monotonicity, Monotonicity::InterfaceMutating, "{path}");
            }
            let add = format!("{header}--- a/{path}\n+++ b/{path}\n@@ -0,0 +1 @@\n+new\n");
            assert_eq!(
                extract_semantic_cone_from_diff(&add, None).monotonicity,
                Monotonicity::AdditiveOnly
            );
        }
    }

    #[test]
    fn p1_semantic_parameter_insertion_writes_existing_interface() {
        let diff = "diff --git a/lib.rs b/lib.rs
@@ -1,7 +1,8 @@
 pub fn price(
     a: u32,
     b: u32,
     c: u32,
     d: u32,
+    tax: u32,
 ) -> u32 {
     a
";
        let sem = extract_semantic_cone_from_diff(diff, None);
        assert_eq!(sem.monotonicity, Monotonicity::InterfaceMutating);
        assert!(sem.cone.write_symbols.contains("price"));
        assert!(sem.added_symbols.is_empty());
    }

    #[test]
    fn ssi_mode_round_trips_strings_and_defaults_to_off() {
        assert_eq!(SsiMode::default(), SsiMode::Off);
        assert!(!SsiMode::Off.is_enabled());
        assert!(SsiMode::Escalate.is_enabled());
        assert!(SsiMode::Strict.is_enabled());

        for (raw, expected) in [
            ("off", SsiMode::Off),
            ("ESCALATE", SsiMode::Escalate),
            (" strict ", SsiMode::Strict),
        ] {
            let parsed: SsiMode = raw.parse().unwrap();
            assert_eq!(parsed, expected);
            assert_eq!(parsed.to_string(), expected.as_str());
        }
        let err = "bogus".parse::<SsiMode>().unwrap_err();
        assert!(err.contains("bogus"), "{err}");
    }

    #[test]
    fn cross_file_caid_write_skew_and_read_write_caught_in_both_landing_orders() {
        // Task A mutates `calc_discount` signature in `src/pricing.rs`.
        let diff_a = "\
diff --git a/src/pricing.rs b/src/pricing.rs
index 1111111..2222222 100644
--- a/src/pricing.rs
+++ b/src/pricing.rs
@@ -1,3 +1,3 @@
-pub fn calc_discount(price: u64) -> u64 {
-    price / 10
+pub fn calc_discount(price: u64, tier: u8) -> u64 {
+    price * u64::from(tier) / 100
 }
";
        // Task B adds a caller of `calc_discount` in `src/checkout.rs` (different file!).
        let diff_b = "\
diff --git a/src/checkout.rs b/src/checkout.rs
index 3333333..4444444 100644
--- a/src/checkout.rs
+++ b/src/checkout.rs
@@ -1,2 +1,6 @@
 pub fn subtotal(items: &[u64]) -> u64 {
     items.iter().sum()
 }
+
+pub fn final_total(items: &[u64]) -> u64 {
+    let s = subtotal(items);
+    s - calc_discount(s)
+}
";

        let cone_a = extract_semantic_cone_from_diff(diff_a, None);
        let cone_b = extract_semantic_cone_from_diff(diff_b, None);

        assert_eq!(cone_a.monotonicity, Monotonicity::InterfaceMutating);
        assert!(cone_a.cone.write_symbols.contains("calc_discount"));
        assert_eq!(cone_b.monotonicity, Monotonicity::AdditiveOnly);
        assert!(cone_b.cone.read_symbols.contains("calc_discount"));

        // Order 1: agent-1 (Task A) lands at v1; agent-2 (Task B, from base=0) checks -> ReadWrite!
        let mut guard1 = SsiGuard::new(SsiMode::Strict);
        let base = guard1.tip_version();
        assert!(guard1.check_candidate("agent-1", base, &cone_a).is_none());
        let v1 = guard1.record_landed("agent-1", cone_a.clone());
        assert_eq!(v1, 1);

        let hazard_b = guard1
            .check_candidate("agent-2", base, &cone_b)
            .expect("expected ReadWrite hazard on calc_discount");
        assert_eq!(hazard_b.task_id, "agent-2");
        assert_eq!(hazard_b.reason, ConflictReason::ReadWrite);
        assert!(hazard_b
            .conflicting_symbols
            .contains(&"calc_discount".to_owned()));
        assert_eq!(hazard_b.peer_tasks, vec!["agent-1".to_owned()]);
        assert!(
            hazard_b.summary.contains("calc_discount"),
            "{}",
            hazard_b.summary
        );
        assert!(hazard_b.summary.contains("agent-1"), "{}", hazard_b.summary);
        assert!(
            hazard_b.summary.contains("src/pricing.rs"),
            "{}",
            hazard_b.summary
        );

        // Once rebased onto v1 (base_version == tip_version), no false hazard fires.
        assert!(guard1.check_candidate("agent-2", v1, &cone_b).is_none());

        // Order 2: agent-2 (Task B) lands first at v1; agent-1 (Task A, from base=0) checks -> WriteSkew!
        let mut guard2 = SsiGuard::new(SsiMode::Escalate);
        let base2 = guard2.tip_version();
        guard2.record_landed("agent-2", cone_b);
        let hazard_a = guard2
            .check_candidate("agent-1", base2, &cone_a)
            .expect("expected WriteSkew hazard on calc_discount");
        assert_eq!(hazard_a.reason, ConflictReason::WriteSkew);
        assert!(hazard_a
            .conflicting_symbols
            .contains(&"calc_discount".to_owned()));
        assert_eq!(hazard_a.peer_tasks, vec!["agent-2".to_owned()]);
        assert!(
            hazard_a.summary.contains("WriteSkew"),
            "{}",
            hazard_a.summary
        );
        assert!(
            hazard_a.summary.contains("calc_discount"),
            "{}",
            hazard_a.summary
        );

        guard2.record_escalation();
        guard2.record_rejection();
        let stats = guard2.stats();
        assert_eq!(stats.checked, 1);
        assert_eq!(stats.monotone_landed, 1);
        assert_eq!(stats.hazards_detected, 1);
        assert_eq!(stats.escalations, 1);
        assert_eq!(stats.strict_rejections, 1);
    }

    #[test]
    fn disjoint_additive_tasks_and_hub_registrations_have_zero_hazard() {
        let diff_a = "\
diff --git a/src/lib.rs b/src/lib.rs
index 1111111..2222222 100644
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1,2 +1,3 @@
 pub mod core;
+pub mod alpha;
diff --git a/src/alpha.rs b/src/alpha.rs
new file mode 100644
index 0000000..1111111
--- /dev/null
+++ b/src/alpha.rs
@@ -0,0 +1,3 @@
+pub fn alpha_score() -> u64 {
+    42
+}
";
        let diff_b = "\
diff --git a/src/lib.rs b/src/lib.rs
index 1111111..3333333 100644
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1,2 +1,3 @@
 pub mod core;
+pub mod beta;
diff --git a/src/beta.rs b/src/beta.rs
new file mode 100644
index 0000000..2222222
--- /dev/null
+++ b/src/beta.rs
@@ -0,0 +1,3 @@
+pub fn beta_score() -> u64 {
+    99
+}
";

        let cone_a = extract_semantic_cone_from_diff(diff_a, None);
        let cone_b = extract_semantic_cone_from_diff(diff_b, None);
        assert_eq!(cone_a.monotonicity, Monotonicity::AdditiveOnly);
        assert!(cone_a.monotonicity.is_monotone());
        assert_eq!(cone_b.monotonicity, Monotonicity::AdditiveOnly);
        assert!(cone_b.monotonicity.is_monotone());

        let mut guard = SsiGuard::new(SsiMode::Strict);
        let base = guard.tip_version();
        guard.record_landed("agent-1", cone_a);
        assert!(
            guard.check_candidate("agent-2", base, &cone_b).is_none(),
            "disjoint additive hub registrations should not falsely trigger SSI hazard"
        );
    }

    #[test]
    fn classifies_interface_mutation_vs_internal_body_vs_additive() {
        let additive = "\
diff --git a/src/math.rs b/src/math.rs
index 1111111..2222222 100644
--- a/src/math.rs
+++ b/src/math.rs
@@ -1,3 +1,7 @@
 pub fn add(a: i32, b: i32) -> i32 {
     a + b
 }
+
+pub fn mul(a: i32, b: i32) -> i32 {
+    a * b
+}
";
        let internal_body = "\
diff --git a/src/math.rs b/src/math.rs
index 1111111..2222222 100644
--- a/src/math.rs
+++ b/src/math.rs
@@ -1,3 +1,3 @@ pub fn add(a: i32, b: i32) -> i32 {
-    a + b
+    a.saturating_add(b)
 }
";
        let return_type_change = "\
diff --git a/src/math.rs b/src/math.rs
index 1111111..2222222 100644
--- a/src/math.rs
+++ b/src/math.rs
@@ -1,3 +1,3 @@
-pub fn add(a: i32, b: i32) -> i32 {
-    a + b
+pub fn add(a: i32, b: i32) -> Option<i32> {
+    a.checked_add(b)
 }
";
        let removal = "\
diff --git a/src/math.rs b/src/math.rs
index 1111111..2222222 100644
--- a/src/math.rs
+++ b/src/math.rs
@@ -1,3 +0,0 @@
-pub fn legacy_add(a: i32, b: i32) -> i32 {
-    a + b
-}
";

        let c_add = extract_semantic_cone_from_diff(additive, None);
        assert_eq!(c_add.monotonicity, Monotonicity::AdditiveOnly);
        assert!(c_add.added_symbols.contains("mul"));
        assert!(!c_add.cone.write_symbols.contains("add"));

        let c_body = extract_semantic_cone_from_diff(internal_body, None);
        assert_eq!(c_body.monotonicity, Monotonicity::InternalBodyOnly);
        assert!(!c_body.monotonicity.is_monotone());
        assert!(c_body.mutated_interfaces.is_empty());
        assert!(c_body.cone.write_symbols.contains("add"));

        let c_ret = extract_semantic_cone_from_diff(return_type_change, None);
        assert_eq!(c_ret.monotonicity, Monotonicity::InterfaceMutating);
        assert!(!c_ret.mutated_interfaces.is_empty());

        let c_rem = extract_semantic_cone_from_diff(removal, None);
        assert_eq!(c_rem.monotonicity, Monotonicity::InterfaceMutating);
        assert!(c_rem.removed_symbols.contains("legacy_add"));
    }

    #[test]
    fn deep_scanner_captures_swift_and_method_call_cross_file_edges() {
        let diff = "\
diff --git a/Sources/CheckoutView.swift b/Sources/CheckoutView.swift
index 1111111..2222222 100644
--- a/Sources/CheckoutView.swift
+++ b/Sources/CheckoutView.swift
@@ -1,2 +1,6 @@
 import Foundation
+func renderReceipt(engine: PricingEngine, cart: ShoppingCart) -> ReceiptSummary {
+    let rate = PricingEngine.defaultRate()
+    return engine.computeReceipt(cart, rate: rate)
+}
";
        let cone = extract_semantic_cone_from_diff(diff, None);
        assert!(cone.cone.read_symbols.contains("PricingEngine"));
        assert!(cone.cone.read_symbols.contains("ShoppingCart"));
        assert!(cone.cone.read_symbols.contains("ReceiptSummary"));
        assert!(cone.cone.read_symbols.contains("defaultRate"));
        assert!(cone.cone.read_symbols.contains("computeReceipt"));
        assert!(!cone.cone.read_symbols.contains("renderReceipt"));
        assert!(cone.cone.write_symbols.contains("renderReceipt"));
    }

    #[test]
    fn ssi_mode_off_never_emits_hazards() {
        let mut guard = SsiGuard::new(SsiMode::Off);
        let cone_a = SemanticCone {
            cone: DepCone::new().with_write_symbol("shared_fn"),
            monotonicity: Monotonicity::InterfaceMutating,
            ..SemanticCone::default()
        };
        let cone_b = SemanticCone {
            cone: DepCone::new().with_read_symbol("shared_fn"),
            monotonicity: Monotonicity::AdditiveOnly,
            ..SemanticCone::default()
        };
        guard.record_landed("agent-1", cone_a);
        assert!(guard.check_candidate("agent-2", 0, &cone_b).is_none());
    }
}
