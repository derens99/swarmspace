//! Textual and structural conflict union resolution, including diff3
//! hunk-geometry `AppendOnly` mode and structure-aware `Structural` mode.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::Path;

use crate::process::{checked, git, git_command};
use crate::syntax;

/// Strategy for resolving textual merge conflicts automatically before
/// falling back to conflict rejection or agent repair.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum UnionMode {
    /// Never auto-union conflicts.
    #[default]
    Off,
    /// Legacy `git merge-file --union`: keep both sides' lines on all hunks.
    All,
    /// Hunk-geometry 3-way diff3 union: auto-union ONLY pure insert-insert
    /// append hunks (`|base| == 0`); leave clean diff3 conflict markers on any
    /// in-place rewrite or deletion conflict (`|base| > 0`).
    AppendOnly,
    /// Structure-aware 3-way diff3 union: resolves pure insert-insert hunks
    /// with deduplication, import/use/mod 3-way set merges, trailing-comma /
    /// delimiter list extensions, and single-line TOML/INI/JSON key-value
    /// registry merges while preserving genuine rewrite/deletion conflicts.
    Structural,
}

impl UnionMode {
    pub fn is_enabled(self) -> bool {
        !matches!(self, Self::Off)
    }

    pub fn as_str(self) -> &'static str {
        self.as_land_flag()
    }

    pub(crate) fn as_land_flag(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::All => "all",
            Self::AppendOnly => "append-only",
            Self::Structural => "structural",
        }
    }
}

/// Per-strategy hunk counts produced by [`resolve_diff3_structural`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StructuralStats {
    pub append_hunks: usize,
    pub import_hunks: usize,
    pub delimited_list_hunks: usize,
    pub kv_hunks: usize,
    pub remaining_conflicts: usize,
}

impl StructuralStats {
    /// Total conflict hunks resolved automatically across all structural strategies.
    pub fn resolved_hunks(&self) -> usize {
        self.append_hunks + self.import_hunks + self.delimited_list_hunks + self.kv_hunks
    }

    /// Accumulate counts from another [`StructuralStats`] into `self`.
    pub fn merge_from(&mut self, other: &Self) {
        self.append_hunks += other.append_hunks;
        self.import_hunks += other.import_hunks;
        self.delimited_list_hunks += other.delimited_list_hunks;
        self.kv_hunks += other.kv_hunks;
        self.remaining_conflicts += other.remaining_conflicts;
    }
}

/// An unmerged index entry with its regular-file stage blob ids.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unmerged {
    pub path: String,
    /// Blob ids for the base, ours and theirs stages; `None` for a missing
    /// stage or anything other than a regular file.
    pub stages: [Option<String>; 3],
}

/// List currently unmerged entries in the working tree index.
pub fn unmerged(worker: &Path) -> io::Result<Vec<Unmerged>> {
    let listing = git(worker, &["ls-files", "--unmerged", "-z"])?;
    let mut entries: Vec<Unmerged> = Vec::new();
    for record in listing.split('\0').filter(|record| !record.is_empty()) {
        let (meta, path) = record
            .split_once('\t')
            .ok_or_else(|| io::Error::other("unexpected git ls-files output"))?;
        let fields: Vec<&str> = meta.split(' ').collect();
        let [mode, blob, stage] = fields[..] else {
            return Err(io::Error::other("unexpected git ls-files output"));
        };
        let stage: usize = stage.parse().map_err(io::Error::other)?;
        if entries.last().is_none_or(|entry| entry.path != path) {
            entries.push(Unmerged {
                path: path.to_owned(),
                stages: [None, None, None],
            });
        }
        if let (Some(entry), true) = (entries.last_mut(), mode.starts_with("100")) {
            if let Some(slot) = entry.stages.get_mut(stage.wrapping_sub(1)) {
                *slot = Some(blob.to_owned());
            }
        }
    }
    Ok(entries)
}

fn is_marker_line(line: &str, prefix: &str) -> bool {
    let stripped = line.trim_end_matches(['\r', '\n']);
    stripped == prefix || stripped.starts_with(&format!("{prefix} "))
}

fn is_separator_line(line: &str) -> bool {
    line.trim_end_matches(['\r', '\n']) == "======="
}

/// Parse `git merge-file --diff3` output and auto-union ONLY conflict blocks
/// whose base section (`||||||| .. =======`) is empty (`|base| == 0`).
///
/// Any conflict block with `|base| > 0` (in-place rewrite or deletion) or
/// missing a diff3 base section is preserved verbatim with clean conflict
/// markers, and counted in the returned remaining-conflict total.
pub fn resolve_diff3_append_only(content: &str) -> (String, usize) {
    enum State<'a> {
        Normal,
        InOurs {
            header: &'a str,
            ours: Vec<&'a str>,
        },
        InBase {
            header: &'a str,
            ours: Vec<&'a str>,
            base_header: &'a str,
            base: Vec<&'a str>,
        },
        InTheirs {
            header: &'a str,
            ours: Vec<&'a str>,
            base_header: Option<&'a str>,
            base: Vec<&'a str>,
            sep: &'a str,
            theirs: Vec<&'a str>,
        },
    }

    let mut out = String::with_capacity(content.len());
    let mut remaining = 0usize;
    let mut state = State::Normal;

    for line in content.split_inclusive('\n') {
        state = match state {
            State::Normal => {
                if is_marker_line(line, "<<<<<<<") {
                    State::InOurs {
                        header: line,
                        ours: Vec::new(),
                    }
                } else {
                    out.push_str(line);
                    State::Normal
                }
            }
            State::InOurs { header, mut ours } => {
                if is_marker_line(line, "|||||||") {
                    State::InBase {
                        header,
                        ours,
                        base_header: line,
                        base: Vec::new(),
                    }
                } else if is_separator_line(line) {
                    // 2-way conflict marker without diff3 base: cannot prove
                    // |base| == 0, so preserve as conflicted.
                    State::InTheirs {
                        header,
                        ours,
                        base_header: None,
                        base: Vec::new(),
                        sep: line,
                        theirs: Vec::new(),
                    }
                } else {
                    ours.push(line);
                    State::InOurs { header, ours }
                }
            }
            State::InBase {
                header,
                ours,
                base_header,
                mut base,
            } => {
                if is_separator_line(line) {
                    State::InTheirs {
                        header,
                        ours,
                        base_header: Some(base_header),
                        base,
                        sep: line,
                        theirs: Vec::new(),
                    }
                } else {
                    base.push(line);
                    State::InBase {
                        header,
                        ours,
                        base_header,
                        base,
                    }
                }
            }
            State::InTheirs {
                header,
                ours,
                base_header,
                base,
                sep,
                mut theirs,
            } => {
                if is_marker_line(line, ">>>>>>>") {
                    if base_header.is_some() && base.is_empty() {
                        // Pure insert-insert append conflict (|base| == 0):
                        // keep both sides' inserted lines cleanly.
                        for l in ours {
                            out.push_str(l);
                        }
                        for l in theirs {
                            out.push_str(l);
                        }
                    } else {
                        // In-place rewrite, deletion, or unknown base:
                        // preserve exact diff3 conflict markers.
                        remaining += 1;
                        out.push_str(header);
                        for l in ours {
                            out.push_str(l);
                        }
                        if let Some(bh) = base_header {
                            out.push_str(bh);
                            for l in base {
                                out.push_str(l);
                            }
                        }
                        out.push_str(sep);
                        for l in theirs {
                            out.push_str(l);
                        }
                        out.push_str(line);
                    }
                    State::Normal
                } else {
                    theirs.push(line);
                    State::InTheirs {
                        header,
                        ours,
                        base_header,
                        base,
                        sep,
                        theirs,
                    }
                }
            }
        };
    }

    // Flush any unterminated marker block untouched and mark as conflicted.
    match state {
        State::Normal => {}
        State::InOurs { header, ours } => {
            remaining += 1;
            out.push_str(header);
            for l in ours {
                out.push_str(l);
            }
        }
        State::InBase {
            header,
            ours,
            base_header,
            base,
        } => {
            remaining += 1;
            out.push_str(header);
            for l in ours {
                out.push_str(l);
            }
            out.push_str(base_header);
            for l in base {
                out.push_str(l);
            }
        }
        State::InTheirs {
            header,
            ours,
            base_header,
            base,
            sep,
            theirs,
        } => {
            remaining += 1;
            out.push_str(header);
            for l in ours {
                out.push_str(l);
            }
            if let Some(bh) = base_header {
                out.push_str(bh);
                for l in base {
                    out.push_str(l);
                }
            }
            out.push_str(sep);
            for l in theirs {
                out.push_str(l);
            }
        }
    }

    (out, remaining)
}

/// Parse `git merge-file --diff3` output and apply structure-aware 3-way
/// conflict resolution across each conflict block:
///
/// 1. Pure insert-insert with top-level line deduplication, except JSON properties
///    which use the key-value merge below.
/// 2. Import / `use` / `mod` 3-way set merge (respecting deliberate deletions).
/// 3. Trailing-comma / delimiter (`,` or `;`) list extension merge.
/// 4. Key-value / manifest registry 3-way merge (`key = value` or `"key": value`).
/// 5. Any genuine semantic rewrite or deletion conflict is preserved verbatim
///    with exact diff3 conflict markers.
pub fn resolve_diff3_structural(path: &str, content: &str) -> (String, usize, StructuralStats) {
    enum State<'a> {
        Normal,
        InOurs {
            header: &'a str,
            ours: Vec<&'a str>,
        },
        InBase {
            header: &'a str,
            ours: Vec<&'a str>,
            base_header: &'a str,
            base: Vec<&'a str>,
        },
        InTheirs {
            header: &'a str,
            ours: Vec<&'a str>,
            base_header: Option<&'a str>,
            base: Vec<&'a str>,
            sep: &'a str,
            theirs: Vec<&'a str>,
        },
    }

    let mut out = String::with_capacity(content.len());
    let mut stats = StructuralStats::default();
    let mut state = State::Normal;
    let lexer = lexical_path(path);
    let mut tokens = syntax::non_code_spans(content, lexer).peekable();
    let mut offset = 0;
    let mut inside_token = false;

    for line in content.split_inclusive('\n') {
        state = match state {
            State::Normal => {
                if is_marker_line(line, "<<<<<<<") {
                    // A conflict may start inside a literal or comment opened
                    // in the shared context before the first arm.
                    while tokens.next_if(|span| span.end <= offset).is_some() {}
                    inside_token = tokens.peek().is_some_and(|span| span.contains(&offset));
                    State::InOurs {
                        header: line,
                        ours: Vec::new(),
                    }
                } else {
                    out.push_str(line);
                    State::Normal
                }
            }
            State::InOurs { header, mut ours } => {
                if is_marker_line(line, "|||||||") {
                    State::InBase {
                        header,
                        ours,
                        base_header: line,
                        base: Vec::new(),
                    }
                } else if is_separator_line(line) {
                    State::InTheirs {
                        header,
                        ours,
                        base_header: None,
                        base: Vec::new(),
                        sep: line,
                        theirs: Vec::new(),
                    }
                } else {
                    ours.push(line);
                    State::InOurs { header, ours }
                }
            }
            State::InBase {
                header,
                ours,
                base_header,
                mut base,
            } => {
                if is_separator_line(line) {
                    State::InTheirs {
                        header,
                        ours,
                        base_header: Some(base_header),
                        base,
                        sep: line,
                        theirs: Vec::new(),
                    }
                } else {
                    base.push(line);
                    State::InBase {
                        header,
                        ours,
                        base_header,
                        base,
                    }
                }
            }
            State::InTheirs {
                header,
                ours,
                base_header,
                base,
                sep,
                mut theirs,
            } => {
                if is_marker_line(line, ">>>>>>>") {
                    let resolved = if base_header.is_some() {
                        // Line deduplication cannot detect two values for one new key.
                        if base.is_empty()
                            && (inside_token
                                || ours.is_empty()
                                || theirs.is_empty()
                                || !is_all_json_kv(&base, &ours, &theirs))
                        {
                            stats.append_hunks += 1;
                            Some(resolve_append_dedup(&ours, &theirs, lexer))
                        } else if inside_token
                            || ![&base, &ours, &theirs]
                                .iter()
                                .all(|lines| independent_lines(lines, lexer))
                        {
                            None
                        } else if let Some(merged) = try_merge_imports(path, &base, &ours, &theirs)
                        {
                            stats.import_hunks += 1;
                            Some(merged)
                        } else if let Some(merged) =
                            try_merge_delimited_list(&base, &ours, &theirs, lexer)
                        {
                            stats.delimited_list_hunks += 1;
                            Some(merged)
                        } else if let Some(merged) = try_merge_kv(path, &base, &ours, &theirs) {
                            stats.kv_hunks += 1;
                            Some(merged)
                        } else {
                            None
                        }
                    } else {
                        None
                    };

                    if let Some(merged) = resolved {
                        out.push_str(&merged);
                    } else {
                        stats.remaining_conflicts += 1;
                        out.push_str(header);
                        for l in ours {
                            out.push_str(l);
                        }
                        if let Some(bh) = base_header {
                            out.push_str(bh);
                            for l in base {
                                out.push_str(l);
                            }
                        }
                        out.push_str(sep);
                        for l in theirs {
                            out.push_str(l);
                        }
                        out.push_str(line);
                    }
                    State::Normal
                } else {
                    theirs.push(line);
                    State::InTheirs {
                        header,
                        ours,
                        base_header,
                        base,
                        sep,
                        theirs,
                    }
                }
            }
        };
        offset += line.len();
    }

    // Flush any unterminated marker block untouched and mark as conflicted.
    match state {
        State::Normal => {}
        State::InOurs { header, ours } => {
            stats.remaining_conflicts += 1;
            out.push_str(header);
            for l in ours {
                out.push_str(l);
            }
        }
        State::InBase {
            header,
            ours,
            base_header,
            base,
        } => {
            stats.remaining_conflicts += 1;
            out.push_str(header);
            for l in ours {
                out.push_str(l);
            }
            out.push_str(base_header);
            for l in base {
                out.push_str(l);
            }
        }
        State::InTheirs {
            header,
            ours,
            base_header,
            base,
            sep,
            theirs,
        } => {
            stats.remaining_conflicts += 1;
            out.push_str(header);
            for l in ours {
                out.push_str(l);
            }
            if let Some(bh) = base_header {
                out.push_str(bh);
                for l in base {
                    out.push_str(l);
                }
            }
            out.push_str(sep);
            for l in theirs {
                out.push_str(l);
            }
        }
    }

    let remaining = stats.remaining_conflicts;
    (out, remaining, stats)
}

fn split_eol(line: &str) -> (&str, &str) {
    if let Some(body) = line.strip_suffix("\r\n") {
        (body, "\r\n")
    } else if let Some(body) = line.strip_suffix('\n') {
        (body, "\n")
    } else {
        (line, "")
    }
}

fn push_joined_line(out: &mut String, line: &str) {
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(line);
}

fn leading_indent(body: &str) -> usize {
    body.bytes()
        .take_while(|&b| b == b' ' || b == b'\t')
        .count()
}

fn min_non_blank_indent(lines: &[&str]) -> usize {
    lines
        .iter()
        .map(|l| split_eol(l).0)
        .filter(|b| !b.trim().is_empty())
        .map(leading_indent)
        .min()
        .unwrap_or(0)
}

// Unknown extensions are unmasked by syntax. Use JS quoting for generic
// lists (including JSON), and Python hash comments and triple quotes for TOML.
fn lexical_path(path: &str) -> &str {
    if path.ends_with(".toml") {
        "config.py"
    } else if syntax::non_code_spans("\"\"", path).next().is_none() {
        "generic.js"
    } else {
        path
    }
}

fn line_comment(token: &str, path: &str) -> bool {
    token.starts_with("//") || (token.starts_with('#') && !path.ends_with(".swift"))
}

// Validate a whole arm before treating physical lines as independent records.
fn independent_lines(lines: &[&str], path: &str) -> bool {
    let source = lines.concat();
    let mut spans = syntax::non_code_spans(&source, path);
    spans.all(|span| {
        let token = &source[span.clone()];
        if line_comment(token, path) {
            return true;
        }
        if token.contains('\n') {
            return false;
        }
        // At LF or EOF the lexer also returns unterminated tokens. A closed
        // token won't absorb a space appended immediately after it.
        if span.end == source.len() || source[span.end..].starts_with('\n') {
            let probe = format!("{token} ");
            return syntax::non_code_spans(&probe, path).next() == Some(0..token.len());
        }
        true
    })
}

fn is_structural_token_only(trimmed: &str) -> bool {
    if !trimmed.chars().any(char::is_alphanumeric) {
        return true;
    }
    matches!(
        trimmed,
        "else"
            | "else {"
            | "end"
            | "fi"
            | "done"
            | "pass"
            | "break"
            | "break;"
            | "continue"
            | "continue;"
            | "return"
            | "return;"
    )
}

// Only complete logical statements occupying one physical line are
// candidates for deduplication. Keep multiline strings and groups intact.
fn append_lines<'a>(
    source: &'a str,
    path: &'a str,
    indent: usize,
) -> impl Iterator<Item = (&'a str, bool)> {
    syntax::logical_spans(source, path)
        .into_iter()
        .map(move |span| {
            let line = &source[span];
            let body = split_eol(line).0;
            let eligible = !body.contains('\n')
                && leading_indent(body) == indent
                && !is_structural_token_only(body.trim())
                && syntax::balanced(&syntax::mask_non_code(body, path));
            (line, eligible)
        })
}

/// Strategy 1: Pure insert-insert with deduplication of identical blocks or
/// identical self-contained top-level lines from ours.
fn resolve_append_dedup(ours: &[&str], theirs: &[&str], path: &str) -> String {
    let left = ours.concat();
    if ours.len() == theirs.len()
        && ours
            .iter()
            .zip(theirs)
            .all(|(a, b)| split_eol(a).0 == split_eol(b).0)
    {
        return left;
    }
    let seen: BTreeSet<_> = append_lines(&left, path, min_non_blank_indent(ours))
        .filter_map(|(line, eligible)| eligible.then_some(split_eol(line).0))
        .collect();
    let mut out = left.clone();
    for (line, eligible) in append_lines(&theirs.concat(), path, min_non_blank_indent(theirs)) {
        if !eligible || !seen.contains(split_eol(line).0) {
            push_joined_line(&mut out, line);
        }
    }
    out
}

fn strip_rust_vis_prefix(trimmed: &str) -> &str {
    if let Some(after) = trimmed.strip_prefix("pub(") {
        if let Some((_, rest)) = after.split_once(')') {
            return rest.trim_start();
        }
    } else if let Some(after) = trimmed.strip_prefix("pub ") {
        return after.trim_start();
    }
    trimmed
}

fn strip_swift_import_prefixes(trimmed: &str) -> &str {
    let mut rest = trimmed;
    while let Some(after) = [
        "@testable ",
        "@_exported ",
        "@preconcurrency ",
        "@_implementationOnly ",
        "public ",
        "internal ",
        "private ",
        "fileprivate ",
        "package ",
    ]
    .iter()
    .find_map(|p| rest.strip_prefix(p))
    {
        rest = after.trim_start();
    }
    rest
}

fn split_trailing_line_comment<'a>(body: &'a str, path: &str) -> (&'a str, &'a str) {
    for span in syntax::non_code_spans(body, path) {
        let token = &body[span.clone()];
        if line_comment(token, path)
            || (token.starts_with("/*") && body[span.end..].trim().is_empty())
        {
            return body.split_at(body[..span.start].trim_end().len());
        }
    }
    (body, "")
}

fn is_go_quoted_import_spec(trimmed: &str) -> bool {
    let (code, _) = split_trailing_line_comment(trimmed, "spec.go");
    let code = code.trim();
    if code.is_empty() || code.ends_with(',') || code.ends_with(';') || code.ends_with(':') {
        return false;
    }
    let quoted = if code.starts_with('"') {
        code
    } else {
        let Some((alias, rest)) = code.split_once(char::is_whitespace) else {
            return false;
        };
        let alias_ok = alias == "."
            || alias == "_"
            || (!alias.is_empty() && alias.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'));
        if !alias_ok {
            return false;
        }
        rest.trim_start()
    };
    quoted.len() >= 2
        && quoted.starts_with('"')
        && quoted.ends_with('"')
        && !quoted[1..quoted.len() - 1].contains('"')
}

fn is_single_line_import(path: &str, line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty()
        || trimmed.starts_with("//")
        || trimmed.starts_with('#')
        || trimmed.starts_with("/*")
    {
        return false;
    }
    let masked = syntax::mask_non_code(trimmed, path);
    if !syntax::balanced(&masked) {
        return false;
    }
    if path.ends_with(".go") && is_go_quoted_import_spec(trimmed) {
        return true;
    }
    let code = masked.trim_end();
    if !syntax::is_import(trimmed, path) || code.strip_suffix(';').unwrap_or(code).contains(';') {
        return false;
    }
    // Classification alone doesn't establish that the whole statement is
    // safe to reorder. In particular, never split a comment on a comma.
    if path.ends_with(".rs") {
        if masked != trimmed || !trimmed.ends_with(';') {
            return false;
        }
        let rest = strip_rust_vis_prefix(trimmed);
        if let Some(module) = rest.strip_prefix("mod ") {
            let name = module.trim_end_matches(';').trim();
            return !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
        }
        return rest.starts_with("use ") || rest.starts_with("extern crate ");
    }

    let (statement, _) = split_trailing_line_comment(trimmed, path);
    if statement.ends_with('\\') || code.ends_with('\\') {
        return false;
    }
    if let Some(rest) = statement.strip_prefix("from ") {
        return rest.contains(" import ");
    }
    // Exclude re-exports, dynamic imports and parenthesized import groups.
    strip_swift_import_prefixes(statement)
        .strip_prefix("import ")
        .is_some_and(|tail| {
            let tail = tail.trim();
            !tail.is_empty() && !tail.starts_with('(') && !tail.ends_with('{')
        })
}

/// Parse a flat single-line Rust braced use such as `pub use crate::foo::{A, B};`
/// into `(raw_prefix_with_open_brace, items, eol)`. Returns `None` for nested `{}`.
fn parse_rust_braced_use(line: &str) -> Option<(&str, Vec<&str>, &str)> {
    let (body, eol) = split_eol(line);
    let trimmed = body.trim();
    let rust_rest = strip_rust_vis_prefix(trimmed);
    if !rust_rest.starts_with("use ") || !rust_rest.ends_with("};") {
        return None;
    }
    let open = body.find("::{")? + 3;
    let close = body.rfind("};")?;
    if open > close {
        return None;
    }
    let inner = &body[open..close];
    if inner.contains('{') || inner.contains('}') {
        return None;
    }
    let items: Vec<&str> = inner
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if items.is_empty() {
        return None;
    }
    Some((&body[..open], items, eol))
}

fn rust_braced_prefix_key(line: &str) -> Option<&str> {
    let trimmed = line.trim();
    let rust_rest = strip_rust_vis_prefix(trimmed);
    if !rust_rest.starts_with("use ") || !rust_rest.ends_with("};") {
        return None;
    }
    let open = trimmed.find("::{")?;
    Some(&trimmed[..open + 3])
}

/// Strategy 2: 3-way set merge of single-line import / `use` / `mod` blocks.
fn try_merge_imports(path: &str, base: &[&str], ours: &[&str], theirs: &[&str]) -> Option<String> {
    let mut non_blank_count = 0usize;
    for section in [base, ours, theirs] {
        let mut groups = BTreeSet::new();
        for &l in section {
            if l.trim().is_empty() {
                continue;
            }
            if !is_single_line_import(path, l) {
                return None;
            }
            if let Some(prefix) = rust_braced_prefix_key(l) {
                if !groups.insert(prefix) || parse_rust_braced_use(l).is_none() {
                    return None;
                }
            }
            non_blank_count += 1;
        }
    }
    if non_blank_count == 0 {
        return None;
    }

    let base_set: BTreeSet<&str> = base
        .iter()
        .map(|l| l.trim())
        .filter(|s| !s.is_empty())
        .collect();
    let ours_by_key: BTreeMap<&str, &str> = ours
        .iter()
        .filter(|l| !l.trim().is_empty())
        .map(|&l| (l.trim(), l))
        .collect();
    let theirs_set: BTreeSet<&str> = theirs
        .iter()
        .map(|l| l.trim())
        .filter(|s| !s.is_empty())
        .collect();

    // Detect concurrent edits to the same Rust `use prefix::{...};` group so we
    // merge items cleanly rather than emitting duplicate-import compile errors.
    let mut base_braced: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for &l in base {
        if let Some((prefix, items, _)) = parse_rust_braced_use(l) {
            base_braced.insert(prefix.trim(), items);
        }
    }
    let mut ours_new_braced: BTreeMap<&str, &str> = BTreeMap::new();
    for &l in ours {
        let key = l.trim();
        if !key.is_empty() && !base_set.contains(key) {
            if let Some(pkey) = rust_braced_prefix_key(l) {
                ours_new_braced.insert(pkey, l);
            }
        }
    }
    let mut merged_braced: BTreeMap<&str, String> = BTreeMap::new();
    for &l in theirs {
        let key = l.trim();
        if key.is_empty() || base_set.contains(key) {
            continue;
        }
        let Some(pkey) = rust_braced_prefix_key(l) else {
            continue;
        };
        let Some(&ours_line) = ours_new_braced.get(pkey) else {
            continue;
        };
        if ours_line.trim() == key {
            continue;
        }
        let (Some((o_prefix, o_items, o_eol)), Some((_, t_items, _))) =
            (parse_rust_braced_use(ours_line), parse_rust_braced_use(l))
        else {
            // Nested or unparseable concurrent braced edit on same prefix: do not guess.
            return None;
        };
        let b_items = base_braced.get(pkey).map(Vec::as_slice).unwrap_or(&[]);
        let b_set: BTreeSet<&str> = b_items.iter().copied().collect();
        let o_set: BTreeSet<&str> = o_items.iter().copied().collect();
        let t_set: BTreeSet<&str> = t_items.iter().copied().collect();
        let mut combined: Vec<&str> = Vec::new();
        let mut seen: BTreeSet<&str> = BTreeSet::new();
        for &item in b_items {
            if o_set.contains(item) && t_set.contains(item) && seen.insert(item) {
                combined.push(item);
            }
        }
        for &item in &o_items {
            if !b_set.contains(item) && seen.insert(item) {
                combined.push(item);
            }
        }
        for &item in &t_items {
            if !b_set.contains(item) && !o_set.contains(item) && seen.insert(item) {
                combined.push(item);
            }
        }
        if combined.is_empty() {
            return None;
        }
        let eol = if o_eol.is_empty() { "\n" } else { o_eol };
        let joined = combined.join(", ");
        merged_braced.insert(pkey, format!("{o_prefix}{joined}}};{eol}"));
    }

    let mut out = String::new();
    let mut emitted: BTreeSet<&str> = BTreeSet::new();
    let mut emitted_braced: BTreeSet<&str> = BTreeSet::new();

    // 1. Keep items present in (base ∩ ours ∩ theirs) in original order.
    for &l in base {
        let key = l.trim();
        if key.is_empty() {
            continue;
        }
        if let Some(&ours_line) = ours_by_key.get(key) {
            if theirs_set.contains(key) && emitted.insert(key) {
                push_joined_line(&mut out, ours_line);
            }
        }
    }

    // 2. Append new items in (ours \ base).
    for &l in ours {
        let key = l.trim();
        if key.is_empty() || base_set.contains(key) {
            continue;
        }
        if let Some(pkey) = rust_braced_prefix_key(l) {
            if let Some(merged_line) = merged_braced.get(pkey) {
                if emitted_braced.insert(pkey) {
                    push_joined_line(&mut out, merged_line);
                }
                continue;
            }
        }
        if emitted.insert(key) {
            push_joined_line(&mut out, l);
        }
    }

    // 3. Append new items in (theirs \ base) not already in ours.
    for &l in theirs {
        let key = l.trim();
        if key.is_empty() || base_set.contains(key) || ours_by_key.contains_key(key) {
            continue;
        }
        if let Some(pkey) = rust_braced_prefix_key(l) {
            if merged_braced.contains_key(pkey) {
                continue;
            }
        }
        if emitted.insert(key) {
            push_joined_line(&mut out, l);
        }
    }

    Some(out)
}

fn ensure_line_trailing_delim(line: &str, delim: char, path: &str) -> String {
    let (body, eol) = split_eol(line);
    let (code, comment) = split_trailing_line_comment(body, path);
    let code_trimmed = code.trim_end();
    if code_trimmed.ends_with(delim) {
        return line.to_owned();
    }
    let eol = if eol.is_empty() { "\n" } else { eol };
    format!("{code_trimmed}{delim}{comment}{eol}")
}

fn strip_line_trailing_delim(line: &str, delim: char, path: &str) -> String {
    let (body, _eol) = split_eol(line);
    let (code, comment) = split_trailing_line_comment(body, path);
    let trimmed = code.trim_end();
    let stripped = trimmed.strip_suffix(delim).unwrap_or(trimmed).trim_end();
    format!("{stripped}{comment}")
}

fn last_code_line_index(lines: &[&str], path: &str) -> Option<usize> {
    lines.iter().rposition(|line| {
        !split_trailing_line_comment(split_eol(line).0, path)
            .0
            .trim()
            .is_empty()
    })
}

fn tails_equal_ignoring_trailing_delim(
    ours_tail: &[&str],
    theirs_tail: &[&str],
    delim: char,
    path: &str,
) -> bool {
    if ours_tail.len() != theirs_tail.len() {
        return false;
    }
    let last_ours = last_code_line_index(ours_tail, path);
    let last_theirs = last_code_line_index(theirs_tail, path);
    if last_ours != last_theirs {
        return false;
    }
    for (idx, (&a, &b)) in ours_tail.iter().zip(theirs_tail.iter()).enumerate() {
        if Some(idx) == last_ours {
            if strip_line_trailing_delim(a, delim, path)
                != strip_line_trailing_delim(b, delim, path)
            {
                return false;
            }
        } else if split_eol(a).0.trim_end() != split_eol(b).0.trim_end() {
            return false;
        }
    }
    true
}

/// Strategy 3: Trailing-comma / delimiter (`,` or `;`) list extension merge.
fn try_merge_delimited_list(
    base: &[&str],
    ours: &[&str],
    theirs: &[&str],
    path: &str,
) -> Option<String> {
    if base.is_empty() {
        return None;
    }
    // Let Strategy 4 handle JSON object key-value hunks so conflicting values on
    // the same JSON key are rejected rather than duplicated.
    if is_all_json_kv(base, ours, theirs) {
        return None;
    }

    // Peel any shared exact suffix lines while keeping at least 1 base line.
    let mut suffix_len = 0usize;
    while base.len() - suffix_len > 1
        && ours.len() - suffix_len > 1
        && theirs.len() - suffix_len > 1
    {
        let b = base[base.len() - 1 - suffix_len];
        let o = ours[ours.len() - 1 - suffix_len];
        let t = theirs[theirs.len() - 1 - suffix_len];
        if split_eol(b).0 == split_eol(o).0 && split_eol(b).0 == split_eol(t).0 {
            suffix_len += 1;
        } else {
            break;
        }
    }

    let base_core = &base[..base.len() - suffix_len];
    let ours_core = &ours[..ours.len() - suffix_len];
    let theirs_core = &theirs[..theirs.len() - suffix_len];
    let common_suffix = &base[base.len() - suffix_len..];

    let k = base_core.len();
    if ours_core.len() <= k || theirs_core.len() <= k {
        return None;
    }

    // All earlier base lines before `k - 1` must match verbatim (ignoring trailing spaces).
    for ((&b_line, &o_line), &t_line) in base_core[..k - 1]
        .iter()
        .zip(&ours_core[..k - 1])
        .zip(&theirs_core[..k - 1])
    {
        let b = split_eol(b_line).0.trim_end();
        let o = split_eol(o_line).0.trim_end();
        let t = split_eol(t_line).0.trim_end();
        if o != b || t != b {
            return None;
        }
    }

    let base_last = base_core[k - 1];
    let ours_last = ours_core[k - 1];
    let theirs_last = theirs_core[k - 1];
    let (b_code, b_comment) = split_trailing_line_comment(split_eol(base_last).0, path);
    let (o_code, o_comment) = split_trailing_line_comment(split_eol(ours_last).0, path);
    let (t_code, t_comment) = split_trailing_line_comment(split_eol(theirs_last).0, path);
    let b_trim = b_code.trim_end();
    let o_trim = o_code.trim_end();
    let t_trim = t_code.trim_end();
    if b_trim.is_empty()
        || o_comment.trim() != b_comment.trim()
        || t_comment.trim() != b_comment.trim()
    {
        return None;
    }

    let mut matched_delim = None;
    for delim in [',', ';'] {
        if b_trim.ends_with(delim) {
            continue;
        }
        let o_matches = o_trim == b_trim
            || o_trim
                .strip_suffix(delim)
                .is_some_and(|s| s.trim_end() == b_trim);
        let t_matches = t_trim == b_trim
            || t_trim
                .strip_suffix(delim)
                .is_some_and(|s| s.trim_end() == b_trim);
        let delim_added = o_trim != b_trim || t_trim != b_trim;
        if o_matches && t_matches && delim_added {
            matched_delim = Some(delim);
            break;
        }
    }
    let delim = matched_delim?;

    let ours_tail = &ours_core[k..];
    let theirs_tail = &theirs_core[k..];
    for tail in [ours_tail, theirs_tail] {
        if !syntax::balanced(&syntax::mask_non_code(&tail.concat(), path)) {
            return None;
        }
    }
    let ours_last_code_idx = last_code_line_index(ours_tail, path)?;
    last_code_line_index(theirs_tail, path)?;

    let mut out = String::new();
    for &l in &base_core[..k - 1] {
        out.push_str(l);
    }

    // Emit base's last line with the delimiter ensured.
    let base_with_delim = if o_trim != b_trim {
        ours_last.to_owned()
    } else if t_trim != b_trim {
        theirs_last.to_owned()
    } else {
        ensure_line_trailing_delim(base_last, delim, path)
    };
    push_joined_line(&mut out, &base_with_delim);

    if tails_equal_ignoring_trailing_delim(ours_tail, theirs_tail, delim, path) {
        // Deduplicate identical extensions, preserving whether `theirs_tail`
        // ended with a trailing delimiter.
        for &l in theirs_tail {
            push_joined_line(&mut out, l);
        }
    } else {
        for (idx, &l) in ours_tail.iter().enumerate() {
            if idx == ours_last_code_idx {
                let with_delim = ensure_line_trailing_delim(l, delim, path);
                push_joined_line(&mut out, &with_delim);
            } else {
                push_joined_line(&mut out, l);
            }
        }
        for &l in theirs_tail {
            push_joined_line(&mut out, l);
        }
    }

    for &l in common_suffix {
        push_joined_line(&mut out, l);
    }

    Some(out)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum KvStyle {
    Equals { toml: bool },
    Json,
}

struct KvEntry<'a> {
    key: String,
    norm_value: String,
    raw_line: &'a str,
    has_comma: bool,
    leading_comments: Vec<&'a str>,
}

struct KvSection<'a> {
    entries: Vec<KvEntry<'a>>,
    by_key: BTreeMap<String, usize>,
    last_had_comma: bool,
}

fn parse_json_kv_line(trimmed: &str) -> Option<(String, String, bool)> {
    if !trimmed.starts_with('"') {
        return None;
    }
    let span = syntax::non_code_spans(trimmed, "value.js").next()?;
    // Compare decoded names across stages. KvEntry keeps the original line for output.
    let crate::json::JsonVal::Str(key) = crate::json::parse_json(&trimmed[span.clone()]).ok()?
    else {
        return None;
    };
    let after_key = trimmed[span.end..].trim_start();
    let after_colon = after_key.strip_prefix(':')?.trim();
    if after_colon.is_empty() {
        return None;
    }
    let (val_part, has_comma) = match after_colon.strip_suffix(',') {
        Some(v) => (v.trim_end(), true),
        None => (after_colon, false),
    };
    if val_part.is_empty()
        || val_part.ends_with(',')
        || !syntax::balanced(&syntax::mask_non_code(val_part, "value.js"))
    {
        return None;
    }
    Some((key, val_part.to_owned(), has_comma))
}

fn parse_equals_kv_line(trimmed: &str, toml: bool) -> Option<(String, String, bool)> {
    if trimmed.starts_with('[') || trimmed.ends_with(';') {
        return None;
    }
    let eq_pos = syntax::mask_non_code(trimmed, "config.py").find('=')?;
    let raw_key = trimmed[..eq_pos].trim();
    let raw_val = &trimmed[eq_pos + 1..];
    if raw_key.is_empty()
        || raw_val.starts_with('=')
        || raw_val.starts_with('>')
        || raw_key.ends_with(['!', '<', '>', '+', '-', '*', '/', ':'])
    {
        return None;
    }
    let key_valid = (raw_key.starts_with('"') && raw_key.ends_with('"') && raw_key.len() >= 2)
        || (raw_key.starts_with('\'') && raw_key.ends_with('\'') && raw_key.len() >= 2)
        || raw_key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'));
    if !key_valid {
        return None;
    }
    let val = raw_val.trim();
    if val.is_empty() || !syntax::balanced(&syntax::mask_non_code(val, "config.py")) {
        return None;
    }
    let key = if toml && raw_key.starts_with(['"', '\'']) {
        // Compare decoded names, leaving the original spelling on the output line.
        // Decline compound quoted paths instead of flattening their components.
        if syntax::non_code_spans(raw_key, "config.py").next() != Some(0..raw_key.len()) {
            return None;
        }
        let name = crate::toml_lite::quoted_strings(raw_key).pop()?;
        if name.contains('.') {
            // A literal "a.b" is distinct from the dotted path a.b.
            format!("\"{name}\"")
        } else {
            name
        }
    } else {
        raw_key.to_owned()
    };
    Some((key, val.to_owned(), false))
}

fn parse_kv_section<'a>(lines: &[&'a str], style: KvStyle) -> Option<KvSection<'a>> {
    let mut entries: Vec<KvEntry<'a>> = Vec::new();
    let mut by_key: BTreeMap<String, usize> = BTreeMap::new();
    let mut pending_comments: Vec<&'a str> = Vec::new();
    let mut last_had_comma = false;

    for &line in lines {
        let trimmed = split_eol(line).0.trim();
        if trimmed.is_empty() {
            continue;
        }
        let is_comment = match style {
            KvStyle::Equals { .. } => trimmed.starts_with('#') || trimmed.starts_with(';'),
            KvStyle::Json => trimmed.starts_with("//"),
        };
        if is_comment {
            pending_comments.push(line);
            continue;
        }
        let (key, norm_value, has_comma) = match style {
            KvStyle::Equals { toml } => parse_equals_kv_line(trimmed, toml)?,
            KvStyle::Json => parse_json_kv_line(trimmed)?,
        };
        if by_key.contains_key(&key) {
            return None;
        }
        let idx = entries.len();
        by_key.insert(key.clone(), idx);
        last_had_comma = has_comma;
        entries.push(KvEntry {
            key,
            norm_value,
            raw_line: line,
            has_comma,
            leading_comments: std::mem::take(&mut pending_comments),
        });
    }
    if !pending_comments.is_empty() {
        return None;
    }
    Some(KvSection {
        entries,
        by_key,
        last_had_comma,
    })
}

fn is_all_json_kv(base: &[&str], ours: &[&str], theirs: &[&str]) -> bool {
    let (Some(b), Some(o), Some(t)) = (
        parse_kv_section(base, KvStyle::Json),
        parse_kv_section(ours, KvStyle::Json),
        parse_kv_section(theirs, KvStyle::Json),
    ) else {
        return false;
    };
    !b.entries.is_empty() || !o.entries.is_empty() || !t.entries.is_empty()
}

fn format_json_kv_line(raw_line: &str, had_comma: bool, need_comma: bool) -> String {
    let (body, eol) = split_eol(raw_line);
    let eol = if eol.is_empty() { "\n" } else { eol };
    if had_comma == need_comma {
        return format!("{body}{eol}");
    }
    let trimmed_end = body.trim_end();
    if need_comma {
        format!("{trimmed_end},{eol}")
    } else {
        let without = trimmed_end.strip_suffix(',').unwrap_or(trimmed_end);
        format!("{without}{eol}")
    }
}

// parse_json_kv_line has already checked delimiter balance and stripped
// the optional trailing comma. Only a top-level comma separates members.
fn has_extra_json_member(value: &str) -> bool {
    let mut depth = 0;
    for byte in syntax::mask_non_code(value, "value.js").bytes() {
        match byte {
            b'{' | b'[' | b'(' => depth += 1,
            b'}' | b']' | b')' => depth -= 1,
            b',' if depth == 0 => return true,
            _ => {}
        }
    }
    false
}

/// Strategy 4: Key-value / manifest registry 3-way merge (`key = value` or `"key": value`).
fn try_merge_kv(path: &str, base: &[&str], ours: &[&str], theirs: &[&str]) -> Option<String> {
    let mut styles = vec![KvStyle::Json];
    if path.is_empty() || !crate::intent::is_source(path) {
        styles.push(KvStyle::Equals {
            toml: path.ends_with(".toml"),
        });
    }

    for style in styles {
        let (Some(b_sec), Some(o_sec), Some(t_sec)) = (
            parse_kv_section(base, style),
            parse_kv_section(ours, style),
            parse_kv_section(theirs, style),
        ) else {
            continue;
        };
        if b_sec.entries.is_empty() && o_sec.entries.is_empty() && t_sec.entries.is_empty() {
            continue;
        }
        // Keep multi-member lines recognizable by is_all_json_kv so the
        // list strategy skips them, but never merge them under just one key.
        if style == KvStyle::Json
            && [&b_sec, &o_sec, &t_sec]
                .iter()
                .flat_map(|section| &section.entries)
                .any(|entry| has_extra_json_member(&entry.norm_value))
        {
            return None;
        }

        let mut merged: Vec<&KvEntry<'_>> = Vec::new();
        let mut conflict = false;

        // 1. Reconcile keys present in base.
        for b in &b_sec.entries {
            let o = o_sec.by_key.get(&b.key).map(|&i| &o_sec.entries[i]);
            let t = t_sec.by_key.get(&b.key).map(|&i| &t_sec.entries[i]);
            match (o, t) {
                (Some(o), Some(t)) => {
                    if o.norm_value == t.norm_value || t.norm_value == b.norm_value {
                        merged.push(o);
                    } else if o.norm_value == b.norm_value {
                        merged.push(t);
                    } else {
                        conflict = true;
                        break;
                    }
                }
                (None, Some(t)) => {
                    if t.norm_value != b.norm_value {
                        conflict = true;
                        break;
                    }
                }
                (Some(o), None) => {
                    if o.norm_value != b.norm_value {
                        conflict = true;
                        break;
                    }
                }
                (None, None) => {}
            }
        }
        if conflict {
            return None;
        }

        // 2. Append keys newly added in ours.
        for o in &o_sec.entries {
            if b_sec.by_key.contains_key(&o.key) {
                continue;
            }
            if let Some(&t_idx) = t_sec.by_key.get(&o.key) {
                if t_sec.entries[t_idx].norm_value != o.norm_value {
                    return None;
                }
            }
            merged.push(o);
        }

        // 3. Append keys newly added in theirs.
        for t in &t_sec.entries {
            if b_sec.by_key.contains_key(&t.key) || o_sec.by_key.contains_key(&t.key) {
                continue;
            }
            merged.push(t);
        }

        if matches!(style, KvStyle::Equals { toml: true }) {
            // Only surviving assignments matter. A dotted path needs each
            // ancestor to be a table, never an assigned value.
            let keys: BTreeSet<_> = merged.iter().map(|entry| entry.key.as_str()).collect();
            for &key in &keys {
                // Quoted names containing literal dots retain their quotes.
                if !key.starts_with('"')
                    && key
                        .match_indices('.')
                        .any(|(i, _)| keys.contains(&key[..i]))
                {
                    return None;
                }
            }
        }

        let mut out = String::new();
        let keep_last_comma =
            b_sec.last_had_comma || (o_sec.last_had_comma && t_sec.last_had_comma);
        for (idx, entry) in merged.iter().enumerate() {
            for &comment in &entry.leading_comments {
                push_joined_line(&mut out, comment);
            }
            match style {
                KvStyle::Equals { .. } => push_joined_line(&mut out, entry.raw_line),
                KvStyle::Json => {
                    let need_comma = (idx + 1 < merged.len()) || keep_last_comma;
                    let formatted =
                        format_json_kv_line(entry.raw_line, entry.has_comma, need_comma);
                    push_joined_line(&mut out, &formatted);
                }
            }
        }
        return Some(out);
    }

    None
}

/// True for structured Xcode project/workspace/scheme/testplan files where blind
/// line unioning can corrupt nested blocks, JSON structure, or duplicate UUIDs.
pub fn is_excluded_from_append_union(path: &str) -> bool {
    Path::new(path)
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            ext.eq_ignore_ascii_case("pbxproj")
                || ext.eq_ignore_ascii_case("xcworkspacedata")
                || ext.eq_ignore_ascii_case("xcscheme")
                || ext.eq_ignore_ascii_case("xctestplan")
        })
}

/// Resolve each conflicted regular file according to `mode`.
/// Returns the entries that remain conflicted.
pub fn union(
    worker: &Path,
    workspace: &Path,
    entries: Vec<Unmerged>,
    mode: UnionMode,
) -> io::Result<Vec<Unmerged>> {
    union_with_stats(worker, workspace, entries, mode).map(|(open, _)| open)
}

/// Resolve each conflicted regular file according to `mode`, returning both
/// remaining conflicted entries and accumulated [`StructuralStats`] (populated
/// when `mode == UnionMode::Structural`).
pub fn union_with_stats(
    worker: &Path,
    workspace: &Path,
    entries: Vec<Unmerged>,
    mode: UnionMode,
) -> io::Result<(Vec<Unmerged>, StructuralStats)> {
    if mode == UnionMode::Off || entries.is_empty() {
        return Ok((entries, StructuralStats::default()));
    }
    let scratch = workspace.join("union-tmp");
    let _ = fs::remove_dir_all(&scratch);
    fs::create_dir(&scratch)?;
    let result = (|| -> io::Result<(Vec<Unmerged>, StructuralStats)> {
        let mut open = Vec::new();
        let mut total_stats = StructuralStats::default();
        for entry in entries {
            if is_excluded_from_append_union(&entry.path) {
                open.push(entry);
                continue;
            }
            let [Some(base), Some(ours), Some(theirs)] = &entry.stages else {
                open.push(entry);
                continue;
            };
            let mut is_binary = false;
            for (name, blob) in [("base", base), ("ours", ours), ("theirs", theirs)] {
                let content = checked(
                    git_command(worker).args(["cat-file", "blob", blob]),
                    "read conflict stage",
                )?;
                if content.stdout.contains(&0) {
                    is_binary = true;
                }
                fs::write(scratch.join(name), content.stdout)?;
            }
            match mode {
                UnionMode::Off => unreachable!(),
                UnionMode::All => {
                    let merged = git_command(&scratch)
                        .args(["merge-file", "--union", "-p", "ours", "base", "theirs"])
                        .output()?;
                    if merged.status.success() {
                        write_resolved(worker, &entry.path, &merged.stdout)?;
                        git(worker, &["add", "--", &entry.path])?;
                    } else {
                        open.push(entry);
                    }
                }
                UnionMode::AppendOnly | UnionMode::Structural => {
                    if is_binary {
                        open.push(entry);
                        continue;
                    }
                    let merged = git_command(&scratch)
                        .args([
                            "merge-file",
                            "--diff3",
                            "-p",
                            "-L",
                            "landed (HEAD)",
                            "-L",
                            "base",
                            "-L",
                            "yours",
                            "ours",
                            "base",
                            "theirs",
                        ])
                        .output()?;
                    match merged.status.code() {
                        Some(0) => {
                            write_resolved(worker, &entry.path, &merged.stdout)?;
                            git(worker, &["add", "--", &entry.path])?;
                        }
                        Some(1..=127) => match String::from_utf8(merged.stdout) {
                            Ok(diff3) => {
                                let (resolved, remaining) = match mode {
                                    UnionMode::AppendOnly => resolve_diff3_append_only(&diff3),
                                    UnionMode::Structural => {
                                        let (out, rem, st) =
                                            resolve_diff3_structural(&entry.path, &diff3);
                                        total_stats.merge_from(&st);
                                        (out, rem)
                                    }
                                    UnionMode::Off | UnionMode::All => unreachable!(),
                                };
                                write_resolved(worker, &entry.path, resolved.as_bytes())?;
                                if remaining == 0 {
                                    git(worker, &["add", "--", &entry.path])?;
                                } else {
                                    open.push(entry);
                                }
                            }
                            Err(_) => open.push(entry),
                        },
                        _ => open.push(entry),
                    }
                }
            }
        }
        Ok((open, total_stats))
    })();
    let _ = fs::remove_dir_all(&scratch);
    result
}

/// Write the resolution of the conflicted file `path` into the checkout
/// `worker`. Test code or an agent may have run in that checkout, so the
/// file is reached through the checkout without following a symlink (see
/// [`crate::worker_git::TreeRoot`]). Its contents are replaced in place,
/// which keeps its mode; if it is no longer a plain file it is replaced.
fn write_resolved(worker: &Path, path: &str, contents: &[u8]) -> io::Result<()> {
    let checkout = crate::worker_git::open_tree(worker)?;
    checkout
        .overwrite(path, contents)
        .or_else(|_| checkout.write(path, contents, false))
}

/// True if a file contains standard Git conflict markers. Only a regular
/// file is read: never a symlink's target, and never a FIFO.
pub fn has_markers(path: &Path) -> bool {
    crate::worker_git::read_file_no_follow(path).is_ok_and(|content| {
        content
            .split(|byte| *byte == b'\n')
            .any(|line| line.starts_with(b"<<<<<<< ") || line.starts_with(b">>>>>>> "))
    })
}

/// Embedded POSIX `awk` implementation of `resolve_diff3_append_only` used by
/// `.swarm/land` when `--union=append-only` is active.
/// Exits 0 if all conflict blocks were pure appends (`|base| == 0`), or 1 if
/// any conflict block with `|base| > 0` remained (preserving clean diff3 markers).
pub(crate) const LAND_UNION_APPEND_ONLY_AWK: &str = r#"BEGIN { state = 0; conflicts = 0 }
state == 0 {
    if ($0 ~ /^<<<<<<<( |$)/) {
        state = 1; h = $0; ours = ""; next
    }
    print; next
}
state == 1 {
    if ($0 ~ /^\|\|\|\|\|\|\|( |$)/) {
        state = 2; bh = $0; has_base = 1; base = ""; base_n = 0; next
    }
    if ($0 == "=======") {
        state = 3; has_base = 0; sep = $0; theirs = ""; next
    }
    ours = ours $0 "\n"; next
}
state == 2 {
    if ($0 == "=======") {
        state = 3; sep = $0; theirs = ""; next
    }
    base = base $0 "\n"; base_n++; next
}
state == 3 {
    if ($0 ~ /^>>>>>>>( |$)/) {
        if (has_base && base_n == 0) {
            printf "%s%s", ours, theirs
        } else {
            conflicts++
            printf "%s\n%s", h, ours
            if (has_base) printf "%s\n%s", bh, base
            printf "%s\n%s%s\n", sep, theirs, $0
        }
        state = 0; next
    }
    theirs = theirs $0 "\n"; next
}
END {
    if (state != 0) {
        conflicts++
        printf "%s\n%s", h, ours
        if (state >= 2 && has_base) printf "%s\n%s", bh, base
        if (state == 3) printf "%s\n%s", sep, theirs
    }
    exit (conflicts > 0 ? 1 : 0)
}"#;

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::process::{Command, Stdio};

    #[test]
    fn diff3_append_only_unions_pure_inserts() {
        let diff3 = "\
base_line
<<<<<<< landed (HEAD)
peer_added_1
peer_added_2
||||||| base
=======
my_added_1
>>>>>>> yours
trailing_line
";
        let (out, remaining) = resolve_diff3_append_only(diff3);
        assert_eq!(remaining, 0);
        assert_eq!(
            out,
            "base_line\npeer_added_1\npeer_added_2\nmy_added_1\ntrailing_line\n"
        );
    }

    #[test]
    fn diff3_append_only_preserves_rewrite_conflicts() {
        let diff3 = "\
fn f() {
<<<<<<< landed (HEAD)
    return 1;
||||||| base
    return 0;
=======
    return 2;
>>>>>>> yours
}
";
        let (out, remaining) = resolve_diff3_append_only(diff3);
        assert_eq!(remaining, 1);
        assert_eq!(out, diff3);
    }

    #[test]
    fn diff3_append_only_preserves_deletion_vs_edit_conflicts() {
        let diff3 = "\
header
<<<<<<< landed (HEAD)
||||||| base
old_line
=======
edited_line
>>>>>>> yours
footer
";
        let (out, remaining) = resolve_diff3_append_only(diff3);
        assert_eq!(remaining, 1);
        assert_eq!(out, diff3);
    }

    #[test]
    fn diff3_append_only_handles_mixed_append_and_rewrite_hunks() {
        let diff3 = "\
imports
<<<<<<< landed (HEAD)
use a;
||||||| base
=======
use b;
>>>>>>> yours
fn body() {
<<<<<<< landed (HEAD)
    let x = 1;
||||||| base
    let x = 0;
=======
    let x = 2;
>>>>>>> yours
}
";
        let (out, remaining) = resolve_diff3_append_only(diff3);
        assert_eq!(remaining, 1);
        assert!(out.contains("imports\nuse a;\nuse b;\nfn body() {\n"));
        assert!(out.contains("<<<<<<< landed (HEAD)\n    let x = 1;\n||||||| base\n    let x = 0;\n=======\n    let x = 2;\n>>>>>>> yours\n"));
    }

    #[cfg(unix)]
    #[test]
    fn land_awk_helper_matches_rust_diff3_append_only() {
        for (input, expect_ok, expect_out) in [
            (
                "top\n<<<<<<< a\none\n||||||| base\n=======\ntwo\n>>>>>>> b\n",
                true,
                "top\none\ntwo\n",
            ),
            (
                "top\n<<<<<<< a\none\n||||||| base\norig\n=======\ntwo\n>>>>>>> b\n",
                false,
                "top\n<<<<<<< a\none\n||||||| base\norig\n=======\ntwo\n>>>>>>> b\n",
            ),
            (
                "top\n<<<<<<< a\n||||||| base\norig\n=======\ntwo\n>>>>>>> b\n",
                false,
                "top\n<<<<<<< a\n||||||| base\norig\n=======\ntwo\n>>>>>>> b\n",
            ),
        ] {
            let mut child = Command::new("awk")
                .arg(LAND_UNION_APPEND_ONLY_AWK)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            child
                .stdin
                .as_mut()
                .unwrap()
                .write_all(input.as_bytes())
                .unwrap();
            let output = child.wait_with_output().unwrap();
            assert_eq!(
                output.status.success(),
                expect_ok,
                "stderr: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(String::from_utf8(output.stdout).unwrap(), expect_out);
            let (rust_out, remaining) = resolve_diff3_append_only(input);
            assert_eq!(remaining == 0, expect_ok);
            assert_eq!(rust_out, expect_out);
        }
    }

    #[test]
    fn append_only_excludes_xcode_project_files() {
        for excluded in [
            "App.xcodeproj/project.pbxproj",
            "project.pbxproj",
            "App.xcworkspace/contents.xcworkspacedata",
            "App.xcodeproj/xcshareddata/xcschemes/App.xcscheme",
            "Nested/MyApp.PBXPROJ",
        ] {
            assert!(
                is_excluded_from_append_union(excluded),
                "expected {excluded} to be excluded"
            );
        }
        for allowed in [
            "Sources/Foo.swift",
            "Package.swift",
            "src/lib.rs",
            "pbxproj",
            "project.pbxproj.bak",
        ] {
            assert!(
                !is_excluded_from_append_union(allowed),
                "expected {allowed} to be allowed"
            );
        }
    }

    #[test]
    fn append_only_union_leaves_xcode_project_files_conflicted() {
        use std::path::PathBuf;
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct TempDir(PathBuf);
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }

        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "swarm-union-xcode-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&root);
        let repo = root.join("repo");
        let ws = root.join("ws");
        fs::create_dir_all(&repo).unwrap();
        fs::create_dir_all(&ws).unwrap();
        let _guard = TempDir(root);

        let run_git = |args: &[&str]| {
            let out = crate::process::git_command(&repo)
                .args(args)
                .env_remove("GIT_DIR")
                .env_remove("GIT_WORK_TREE")
                .env_remove("GIT_INDEX_FILE")
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        };
        let write_rel = |rel: &str, body: &str| {
            let full = repo.join(rel);
            fs::create_dir_all(full.parent().unwrap()).unwrap();
            fs::write(full, body).unwrap();
        };

        run_git(&["init", "-q"]);
        run_git(&["config", "user.name", "Swarm Test"]);
        run_git(&["config", "user.email", "swarm@example.com"]);

        let pbx = "App.xcodeproj/project.pbxproj";
        let xcws = "App.xcworkspace/contents.xcworkspacedata";
        let scheme = "App.xcodeproj/xcshareddata/xcschemes/App.xcscheme";
        let swift = "Sources/App.swift";

        write_rel(pbx, "/* Begin PBXBuildFile section */\n/* End */\n");
        write_rel(xcws, "<Workspace>\n</Workspace>\n");
        write_rel(scheme, "<Scheme>\n</Scheme>\n");
        write_rel(swift, "import Foundation\n");
        run_git(&["add", "-A"]);
        run_git(&["commit", "-q", "-m", "base"]);

        run_git(&["checkout", "-q", "-b", "branch-a"]);
        write_rel(
            pbx,
            "/* Begin PBXBuildFile section */\n\tAAA /* A.swift */;\n/* End */\n",
        );
        write_rel(xcws, "<Workspace>\n  <FileRef A/>\n</Workspace>\n");
        write_rel(scheme, "<Scheme>\n  <Entry A/>\n</Scheme>\n");
        write_rel(swift, "import Foundation\nlet a = 1\n");
        run_git(&["commit", "-q", "-am", "branch a"]);

        run_git(&["checkout", "-q", "HEAD~1"]);
        run_git(&["checkout", "-q", "-b", "branch-b"]);
        write_rel(
            pbx,
            "/* Begin PBXBuildFile section */\n\tBBB /* B.swift */;\n/* End */\n",
        );
        write_rel(xcws, "<Workspace>\n  <FileRef B/>\n</Workspace>\n");
        write_rel(scheme, "<Scheme>\n  <Entry B/>\n</Scheme>\n");
        write_rel(swift, "import Foundation\nlet b = 2\n");
        run_git(&["commit", "-q", "-am", "branch b"]);

        // Merge produces pure insert-insert append conflicts in all 4 files.
        let merge = crate::process::git_command(&repo)
            .args(["merge", "--no-commit", "branch-a"])
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .output()
            .unwrap();
        assert!(!merge.status.success(), "expected merge conflict");

        let entries = unmerged(&repo).unwrap();
        assert_eq!(entries.len(), 4);

        let remaining = union(&repo, &ws, entries, UnionMode::AppendOnly).unwrap();
        let remaining_paths: Vec<&str> = remaining.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(remaining_paths, vec![pbx, scheme, xcws]);

        // Normal Swift source file was cleanly append-unioned.
        let merged_swift = fs::read_to_string(repo.join(swift)).unwrap();
        assert!(merged_swift.contains("let a = 1"), "{merged_swift}");
        assert!(merged_swift.contains("let b = 2"), "{merged_swift}");
        assert!(!has_markers(&repo.join(swift)));

        // Excluded Xcode files kept their conflict markers for explicit resolution.
        assert!(has_markers(&repo.join(pbx)));
        assert!(has_markers(&repo.join(xcws)));
        assert!(has_markers(&repo.join(scheme)));
    }

    /// A conflicted file is resolved in a checkout where test code or an
    /// agent has run. Whatever was put in the file's place, the resolution is
    /// not written through a symlink.
    #[cfg(unix)]
    #[test]
    fn a_resolved_conflict_is_never_written_through_a_symlink() {
        use std::os::unix::fs::PermissionsExt;
        use std::sync::atomic::{AtomicUsize, Ordering};
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "swarm-union-links-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&root);
        let repo = root.join("repo");
        let ws = root.join("ws");
        let outside = root.join("outside");
        for dir in [&repo, &ws, &outside] {
            fs::create_dir_all(dir).unwrap();
        }
        let run_git = |args: &[&str]| {
            let out = crate::process::git_command(&repo)
                .args(["-c", "user.name=Swarm Test"])
                .args(["-c", "user.email=swarm@example.com"])
                .args(args)
                .env_remove("GIT_DIR")
                .env_remove("GIT_WORK_TREE")
                .env_remove("GIT_INDEX_FILE")
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}: {out:?}");
        };
        let files = ["src/in-place.sh", "src/linked.txt", "moved/dir.txt"];
        let write_all = |body: &str| {
            for rel in files {
                let full = repo.join(rel);
                fs::create_dir_all(full.parent().unwrap()).unwrap();
                fs::write(full, body).unwrap();
            }
        };
        run_git(&["init", "-q"]);
        write_all("base\n");
        fs::set_permissions(repo.join(files[0]), fs::Permissions::from_mode(0o755)).unwrap();
        run_git(&["add", "-A"]);
        run_git(&["commit", "-q", "-m", "base"]);
        run_git(&["checkout", "-q", "-b", "branch-a"]);
        write_all("base\nfrom a\n");
        run_git(&["commit", "-q", "-am", "a"]);
        run_git(&["checkout", "-q", "HEAD~1"]);
        run_git(&["checkout", "-q", "-b", "branch-b"]);
        write_all("base\nfrom b\n");
        run_git(&["commit", "-q", "-am", "b"]);
        let merge = crate::process::git_command(&repo)
            .args(["merge", "--no-commit", "branch-a"])
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .output()
            .unwrap();
        assert!(!merge.status.success(), "expected merge conflict");
        let entries = unmerged(&repo).unwrap();
        assert_eq!(entries.len(), 3);

        // One conflicted file becomes a link to a file outside the checkout,
        // and the directory of another a link to a directory outside it.
        fs::write(outside.join("victim.txt"), "precious\n").unwrap();
        fs::create_dir_all(outside.join("dir")).unwrap();
        fs::write(outside.join("dir/dir.txt"), "precious\n").unwrap();
        fs::remove_file(repo.join(files[1])).unwrap();
        std::os::unix::fs::symlink(outside.join("victim.txt"), repo.join(files[1])).unwrap();
        fs::remove_dir_all(repo.join("moved")).unwrap();
        std::os::unix::fs::symlink(outside.join("dir"), repo.join("moved")).unwrap();

        let (linked_dir, rest): (Vec<_>, Vec<_>) = entries
            .into_iter()
            .partition(|entry| entry.path == files[2]);
        let remaining = union(&repo, &ws, rest, UnionMode::All).unwrap();
        assert!(remaining.is_empty());
        // The untouched file was resolved in place and kept its mode.
        let resolved = fs::read_to_string(repo.join(files[0])).unwrap();
        assert!(resolved.contains("from a") && resolved.contains("from b"));
        let mode = fs::metadata(repo.join(files[0]))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o111, 0o111, "{mode:o}");
        // The link was replaced by the resolution, not written through.
        assert!(fs::symlink_metadata(repo.join(files[1])).unwrap().is_file());
        assert!(fs::read_to_string(repo.join(files[1]))
            .unwrap()
            .contains("from a"));
        assert_eq!(
            fs::read_to_string(outside.join("victim.txt")).unwrap(),
            "precious\n"
        );
        // A linked directory on the way is refused.
        assert!(union(&repo, &ws, linked_dir, UnionMode::All).is_err());
        assert_eq!(
            fs::read_to_string(outside.join("dir/dir.txt")).unwrap(),
            "precious\n"
        );
        // And a file that is a link is not read for conflict markers.
        fs::write(outside.join("marked.txt"), "<<<<<<< ours\n").unwrap();
        std::os::unix::fs::symlink(outside.join("marked.txt"), repo.join("marked.txt")).unwrap();
        assert!(has_markers(&outside.join("marked.txt")));
        assert!(!has_markers(&repo.join("marked.txt")));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn p2_structural_append_keeps_multiline_contents() {
        for (path, open, close) in [
            ("lib.rs", "r##\"", "\"##"),
            ("lib.rs", "/* /* nested */", "*/"),
            ("lib.py", "'''", "'''"),
            ("lib.swift", "\"\"\"", "\"\"\""),
            ("lib.go", "`", "`"),
            ("lib.ts", "`", "`"),
        ] {
            let left = format!("{open}\nleft\nshared\n{close}\ncommon()\n");
            let right = format!("{open}\nright\nshared\n{close}\n");
            let input = format!(
                "<<<<<<< ours\n{left}||||||| base\n=======\n{right}common()\n>>>>>>> theirs\n"
            );
            let (out, remaining, stats) = resolve_diff3_structural(path, &input);
            assert_eq!((remaining, stats.append_hunks), (0, 1));
            assert_eq!(out, format!("{left}{right}"), "{path}");
        }
    }

    #[test]
    fn p2_structural_delimiter_precedes_real_comment() {
        for (path, value, comment) in [
            ("lib.rs", "r#\"a\"//[\"#", "// ours"),
            ("lib.py", "'a#['", "# ours"),
            ("lib.ts", "`a//[`", "// ours"),
            ("items.json", "\"https://host/[\"", ""),
        ] {
            let input = format!("<<<<<<< ours\nA,\n{value} {comment}\n||||||| base\nA\n=======\nA,\nB\n>>>>>>> theirs\n");
            let (out, remaining, stats) = resolve_diff3_structural(path, &input);
            assert_eq!((remaining, stats.delimited_list_hunks), (0, 1), "{path}");
            assert_eq!(
                out,
                format!(
                    "A,\n{value},{}\nB\n",
                    if comment.is_empty() {
                        String::new()
                    } else {
                        format!(" {comment}")
                    }
                )
            );
        }
    }

    #[test]
    fn p2_structural_ignores_imports_inside_shared_comment() {
        let input =
            "/*\n<<<<<<< ours\nuse a;\n||||||| base\nuse b;\n=======\nuse c;\n>>>>>>> theirs\n*/\n";
        let (out, remaining, _) = resolve_diff3_structural("lib.rs", input);
        assert_eq!(remaining, 1);
        assert_eq!(out, input);
    }

    #[test]
    fn p2_structural_leaves_ambiguous_records_conflicted() {
        for (path, ours, base, theirs) in [
            ("lib.py", "A,\n'a#['] # ours", "A", "A,\nB"),
            ("a.ts", "import 'a'; run()", "import 'b'", "import 'c'"),
            ("a.ts", "import 'unfinished", "import 'b'", "import 'c'"),
            (
                "a.rs",
                "use a::{B, /* , */ C};",
                "use a::{B};",
                "use a::{B, D};",
            ),
            (
                "a.rs",
                "use a::{B};\nuse a::{C};",
                "use a::{B};",
                "use a::{B, D};",
            ),
            ("a.rs", "A,\nB([)]", "A", "A,\nC"),
            ("a.py", "A,\n'''first\nlast'''", "A", "A,\nC"),
        ] {
            let input = format!(
                "<<<<<<< ours\n{ours}\n||||||| base\n{base}\n=======\n{theirs}\n>>>>>>> theirs\n"
            );
            let (out, remaining, _) = resolve_diff3_structural(path, &input);
            assert_eq!(remaining, 1, "{input}");
            assert_eq!(out, input);
        }
    }

    #[test]
    fn structural_deduplicates_pure_append_imports_while_preserving_functions() {
        let diff3 = "\
<<<<<<< landed (HEAD)
use std::io;
use crate::alpha;
||||||| base
=======
use std::io;
use crate::beta;
>>>>>>> yours
";
        let (out, remaining, stats) = resolve_diff3_structural("src/lib.rs", diff3);
        assert_eq!(remaining, 0);
        assert_eq!(stats.append_hunks, 1);
        assert_eq!(stats.remaining_conflicts, 0);
        assert_eq!(out, "use std::io;\nuse crate::alpha;\nuse crate::beta;\n");

        // Multi-line functions sharing internal lines and closing braces must stay intact.
        let fn_diff3 = "\
<<<<<<< landed (HEAD)
fn alpha() -> usize {
    let x = 1;
    x
}
||||||| base
=======
fn beta() -> usize {
    let x = 1;
    x
}
>>>>>>> yours
";
        let (fn_out, fn_rem, fn_stats) = resolve_diff3_structural("src/lib.rs", fn_diff3);
        assert_eq!(fn_rem, 0);
        assert_eq!(fn_stats.append_hunks, 1);
        assert!(fn_out.contains("fn alpha() -> usize {\n    let x = 1;\n    x\n}\n"));
        assert!(fn_out.contains("fn beta() -> usize {\n    let x = 1;\n    x\n}\n"));
    }

    #[test]
    fn structural_merges_imports_three_way_respecting_deletions_and_braced_groups() {
        let diff3 = "\
<<<<<<< landed (HEAD)
use crate::alpha;
use crate::gamma;
use crate::delta;
||||||| base
use crate::alpha;
use crate::beta;
use crate::gamma;
=======
use crate::alpha;
use crate::beta;
use crate::gamma;
use crate::epsilon;
>>>>>>> yours
";
        // AppendOnly cannot resolve because |base| > 0.
        let (_, append_rem) = resolve_diff3_append_only(diff3);
        assert_eq!(append_rem, 1);

        // Structural merges 3-way: drops `beta` deleted by ours, keeps alpha+gamma,
        // and appends delta + epsilon.
        let (out, rem, stats) = resolve_diff3_structural("src/lib.rs", diff3);
        assert_eq!(rem, 0);
        assert_eq!(stats.import_hunks, 1);
        assert_eq!(
            out,
            "use crate::alpha;\nuse crate::gamma;\nuse crate::delta;\nuse crate::epsilon;\n"
        );

        // Braced Rust import expansion merges items without duplicating `Alpha`.
        let braced = "\
<<<<<<< landed (HEAD)
use crate::models::{Alpha, Beta};
||||||| base
use crate::models::{Alpha};
=======
use crate::models::{Alpha, Gamma};
>>>>>>> yours
";
        let (braced_out, braced_rem, braced_stats) = resolve_diff3_structural("src/lib.rs", braced);
        assert_eq!(braced_rem, 0);
        assert_eq!(braced_stats.import_hunks, 1);
        assert_eq!(braced_out, "use crate::models::{Alpha, Beta, Gamma};\n");

        // Go quoted imports inside an import block.
        let go_diff = "\
import (
<<<<<<< landed (HEAD)
\t\"fmt\"
\t\"os\"
||||||| base
\t\"fmt\"
=======
\t\"fmt\"
\t\"strings\"
>>>>>>> yours
)
";
        let (go_out, go_rem, go_stats) = resolve_diff3_structural("main.go", go_diff);
        assert_eq!(go_rem, 0);
        assert_eq!(go_stats.import_hunks, 1);
        assert_eq!(go_out, "import (\n\t\"fmt\"\n\t\"os\"\n\t\"strings\"\n)\n");
    }

    #[test]
    fn structural_resolves_trailing_comma_conflicts_where_append_only_fails() {
        // Rust enum trailing-comma conflict.
        let enum_diff3 = "\
enum Mode {
    Off,
<<<<<<< landed (HEAD)
    All,
    AppendOnly,
||||||| base
    All
=======
    All,
    Structural
>>>>>>> yours
}
";
        let (_, append_rem) = resolve_diff3_append_only(enum_diff3);
        assert_eq!(append_rem, 1, "AppendOnly must fail on |base| > 0");

        let (out, rem, stats) = resolve_diff3_structural("src/union.rs", enum_diff3);
        assert_eq!(rem, 0);
        assert_eq!(stats.delimited_list_hunks, 1);
        assert_eq!(
            out,
            "enum Mode {\n    Off,\n    All,\n    AppendOnly,\n    Structural\n}\n"
        );

        // JSON array trailing-comma conflict (strict JSON: no trailing comma on final item).
        let json_diff3 = "\
[
<<<<<<< landed (HEAD)
  \"alpha\",
  \"beta\"
||||||| base
  \"alpha\"
=======
  \"alpha\",
  \"gamma\"
>>>>>>> yours
]
";
        let (_, json_append_rem) = resolve_diff3_append_only(json_diff3);
        assert_eq!(json_append_rem, 1);

        let (json_out, json_rem, json_stats) = resolve_diff3_structural("items.json", json_diff3);
        assert_eq!(json_rem, 0);
        assert_eq!(json_stats.delimited_list_hunks, 1);
        assert_eq!(json_out, "[\n  \"alpha\",\n  \"beta\",\n  \"gamma\"\n]\n");

        // Identical trailing-comma extension by both workers deduplicates cleanly.
        let dup_diff3 = "\
[
<<<<<<< landed (HEAD)
  \"alpha\",
  \"beta\"
||||||| base
  \"alpha\"
=======
  \"alpha\",
  \"beta\"
>>>>>>> yours
]
";
        let (dup_out, dup_rem, dup_stats) = resolve_diff3_structural("items.json", dup_diff3);
        assert_eq!(dup_rem, 0);
        assert_eq!(dup_stats.delimited_list_hunks, 1);
        assert_eq!(dup_out, "[\n  \"alpha\",\n  \"beta\"\n]\n");
    }

    #[test]
    fn structural_toml_quoted_key_edit_conflicts_with_deletion() {
        for key in ["serde", "\"serde\"", "'serde'", "\"s\\u0065rde\""] {
            let input = format!(
                "[dependencies]\n<<<<<<< ours\n{key} = \"2\"\n||||||| base\nserde = \"1\"\n=======\n>>>>>>> theirs\n"
            );
            let (out, remaining, stats) = resolve_diff3_structural("Cargo.toml", &input);
            assert_eq!(remaining, 1, "{key}");
            assert_eq!(stats.kv_hunks, 0);
            assert_eq!(out, input);
        }
    }

    #[test]
    fn structural_toml_deletion_wins_over_key_requoting() {
        let input = "<<<<<<< ours\n||||||| base\n'foo' = 1\n=======\nfoo = 1\n>>>>>>> theirs\n";
        let (out, remaining, _) = resolve_diff3_structural("config.toml", input);
        assert_eq!(remaining, 0);
        assert_eq!(out, "");
    }

    #[test]
    fn structural_toml_preserves_value_and_table_conflicts() {
        for (ours, theirs) in [
            ("serde", "serde.version"),
            ("serde.version", "'serde'"),
            ("a.b", "a.b.c.d"),
        ] {
            let input = format!(
                "[dependencies]\n<<<<<<< ours\n{ours} = \"1\"\n||||||| base\nold = \"1\"\n=======\n{theirs} = \"2\"\n>>>>>>> theirs\n"
            );
            let (out, remaining, stats) = resolve_diff3_structural("Cargo.toml", &input);
            assert_eq!(remaining, 1);
            assert_eq!(stats.kv_hunks, 0);
            assert_eq!(out, input);
        }
    }

    #[test]
    fn structural_toml_allows_distinct_paths_and_literal_dots() {
        let input = "<<<<<<< ours\nserde = 1\nold.a = 2\n||||||| base\nold = 1\n=======\nserde_json.version = 3\nold.b = 4\n'serde.version' = 5\n>>>>>>> theirs\n";
        let (out, remaining, _) = resolve_diff3_structural("config.toml", input);
        assert_eq!(remaining, 0);
        assert_eq!(
            out,
            "serde = 1\nold.a = 2\nserde_json.version = 3\nold.b = 4\n'serde.version' = 5\n"
        );
    }

    #[test]
    fn structural_toml_distinguishes_literal_dots_from_paths() {
        let input = "<<<<<<< ours\n\"a.b\" = 2\n||||||| base\na.b = 1\n=======\n>>>>>>> theirs\n";
        let (out, remaining, _) = resolve_diff3_structural("config.toml", input);
        assert_eq!(remaining, 0);
        assert_eq!(out, "\"a.b\" = 2\n");
    }

    #[test]
    fn structural_merges_toml_and_json_kv_registries_and_rejects_same_key_conflicts() {
        let toml_diff3 = "\
[dependencies]
<<<<<<< landed (HEAD)
serde = \"1.0.200\"
tokio = \"1.38\"
||||||| base
serde = \"1.0\"
=======
serde = \"1.0\"
clap = \"4.5\"
>>>>>>> yours
";
        let (out, rem, stats) = resolve_diff3_structural("Cargo.toml", toml_diff3);
        assert_eq!(rem, 0);
        assert_eq!(stats.kv_hunks, 1);
        assert_eq!(
            out,
            "[dependencies]\nserde = \"1.0.200\"\ntokio = \"1.38\"\nclap = \"4.5\"\n"
        );

        // Same key mutated to two different values must stay conflicted.
        let toml_conflict = "\
[dependencies]
<<<<<<< landed (HEAD)
serde = \"1.0.200\"
||||||| base
serde = \"1.0\"
=======
serde = \"2.0.0\"
>>>>>>> yours
";
        let (c_out, c_rem, c_stats) = resolve_diff3_structural("Cargo.toml", toml_conflict);
        assert_eq!(c_rem, 1);
        assert_eq!(c_stats.kv_hunks, 0);
        assert_eq!(c_stats.remaining_conflicts, 1);
        assert_eq!(c_out, toml_conflict);

        // JSON object keys maintain strict trailing comma correctness.
        let json_obj = "\
{
<<<<<<< landed (HEAD)
  \"alpha\": 1,
  \"beta\": 2
||||||| base
  \"alpha\": 1
=======
  \"alpha\": 1,
  \"gamma\": 3
>>>>>>> yours
}
";
        let (j_out, j_rem, j_stats) = resolve_diff3_structural("package.json", json_obj);
        assert_eq!(j_rem, 0);
        assert_eq!(j_stats.kv_hunks, 1);
        assert_eq!(
            j_out,
            "{\n  \"alpha\": 1,\n  \"beta\": 2,\n  \"gamma\": 3\n}\n"
        );

        // JSON object add-add on same key with different values must stay conflicted!
        let json_conflict = "\
{
<<<<<<< landed (HEAD)
  \"alpha\": 1,
  \"beta\": 2
||||||| base
  \"alpha\": 1
=======
  \"alpha\": 1,
  \"beta\": 99
>>>>>>> yours
}
";
        let (jc_out, jc_rem, jc_stats) = resolve_diff3_structural("package.json", json_conflict);
        assert_eq!(jc_rem, 1);
        assert_eq!(jc_stats.remaining_conflicts, 1);
        assert_eq!(jc_out, json_conflict);
    }

    #[test]
    fn structural_reconciles_json_properties_inserted_before_unchanged_keys() {
        let input = concat!(
            "{\n<<<<<<< ours\n  \"timeout\": 10,\n",
            "||||||| base\n=======\n  \"timeout\": 30,\n",
            ">>>>>>> theirs\n  \"enabled\": true\n}\n"
        );
        let (out, remaining, stats) = resolve_diff3_structural("config.json", input);
        assert_eq!(remaining, 1);
        assert_eq!(stats.append_hunks, 0);
        assert_eq!(out, input);

        let distinct = input.replace(r#""timeout": 30"#, r#""retries": 30"#);
        let (out, remaining, stats) = resolve_diff3_structural("config.json", &distinct);
        assert_eq!(remaining, 0);
        assert_eq!(stats.kv_hunks, 1);
        assert_eq!(
            out,
            "{\n  \"timeout\": 10,\n  \"retries\": 30,\n  \"enabled\": true\n}\n"
        );
    }

    #[test]
    fn structural_compares_decoded_json_keys_and_preserves_the_selected_spelling() {
        let input = concat!(
            "{\n<<<<<<< ours\n  \"api\\/v1\": 10,\n",
            "||||||| base\n=======\n  \"api/v1\": 30,\n",
            ">>>>>>> theirs\n  \"default\": 5\n}\n"
        );
        let (out, remaining, stats) = resolve_diff3_structural("limits.json", input);
        assert_eq!(remaining, 1);
        assert_eq!(stats.resolved_hunks(), 0);
        assert_eq!(out, input);

        let same = input.replace("api/v1\": 30", "api\\u002fv1\": 10");
        let (out, remaining, stats) = resolve_diff3_structural("limits.json", &same);
        assert_eq!(remaining, 0);
        assert_eq!(stats.kv_hunks, 1);
        assert_eq!(out, "{\n  \"api\\/v1\": 10,\n  \"default\": 5\n}\n");
    }

    fn json_conflict(ours: &str, theirs: &str) -> String {
        format!(
            "{{\n<<<<<<< ours\n{ours}\n||||||| base\n\"a\": 1\n=======\n{theirs}\n>>>>>>> theirs\n}}\n"
        )
    }

    #[test]
    fn structural_preserves_json_conflicts_hidden_by_inline_members() {
        for ours in [
            r#""a": 1, "b": 2"#,
            // Both sides extend the base, so the list strategy must also decline.
            "\"a\": 1,\n\"c\": 3, \"b\": 2,",
        ] {
            let input = json_conflict(ours, "\"a\": 1,\n\"b\": 4");
            let (out, remaining, stats) = resolve_diff3_structural("package.json", &input);
            assert_eq!(remaining, 1);
            assert_eq!(stats.resolved_hunks(), 0);
            assert_eq!(out, input);
        }
    }

    #[test]
    fn structural_allows_commas_inside_json_values() {
        let input = json_conflict(
            r#""a": {"x": [1, 2], "y": "a,b"}"#,
            "\"a\": 1,\n\"b\": \"c,d\"",
        );
        let (out, remaining, stats) = resolve_diff3_structural("package.json", &input);
        assert_eq!(remaining, 0);
        assert_eq!(stats.kv_hunks, 1);
        assert_eq!(
            out,
            "{\n\"a\": {\"x\": [1, 2], \"y\": \"a,b\"},\n\"b\": \"c,d\"\n}\n"
        );
    }

    #[test]
    fn structural_preserves_genuine_rewrite_and_delete_conflicts() {
        let rewrite = "\
fn price(x: u64) -> u64 {
<<<<<<< landed (HEAD)
    x * 2
||||||| base
    x
=======
    x * 3
>>>>>>> yours
}
";
        let (out, rem, stats) = resolve_diff3_structural("src/pricing.rs", rewrite);
        assert_eq!(rem, 1);
        assert_eq!(stats.resolved_hunks(), 0);
        assert_eq!(stats.remaining_conflicts, 1);
        assert_eq!(out, rewrite);

        let delete_vs_edit = "\
fn guard() {
<<<<<<< landed (HEAD)
||||||| base
    check_limits();
=======
    check_strict_limits();
>>>>>>> yours
}
";
        let (d_out, d_rem, d_stats) = resolve_diff3_structural("src/guard.rs", delete_vs_edit);
        assert_eq!(d_rem, 1);
        assert_eq!(d_stats.remaining_conflicts, 1);
        assert_eq!(d_out, delete_vs_edit);
    }

    #[test]
    fn structural_mode_flags_and_end_to_end_git_union() {
        assert!(UnionMode::Structural.is_enabled());
        assert_eq!(UnionMode::Structural.as_land_flag(), "structural");
        assert_eq!(UnionMode::Structural.as_str(), "structural");

        use std::path::PathBuf;
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct TempDir(PathBuf);
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }

        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "swarm-union-structural-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&root);
        let repo = root.join("repo");
        let ws = root.join("ws");
        fs::create_dir_all(&repo).unwrap();
        fs::create_dir_all(&ws).unwrap();
        let _guard = TempDir(root);

        let run_git = |args: &[&str]| {
            let out = git_command(&repo).args(args).output().unwrap();
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        };
        let write_rel = |rel: &str, body: &str| {
            let full = repo.join(rel);
            fs::create_dir_all(full.parent().unwrap()).unwrap();
            fs::write(full, body).unwrap();
        };

        run_git(&["init", "-q"]);
        write_rel("src/modes.rs", "enum Mode {\n    Off,\n    All\n}\n");
        write_rel("App.xcodeproj/project.pbxproj", "/* base */\n");
        run_git(&["add", "-A"]);
        run_git(&["commit", "-q", "-m", "base"]);

        run_git(&["checkout", "-q", "-b", "branch-a"]);
        write_rel(
            "src/modes.rs",
            "enum Mode {\n    Off,\n    All,\n    AppendOnly\n}\n",
        );
        write_rel("App.xcodeproj/project.pbxproj", "/* base */\n/* A */\n");
        run_git(&["commit", "-q", "-am", "branch a"]);

        run_git(&["checkout", "-q", "HEAD~1"]);
        run_git(&["checkout", "-q", "-b", "branch-b"]);
        write_rel(
            "src/modes.rs",
            "enum Mode {\n    Off,\n    All,\n    Structural\n}\n",
        );
        write_rel("App.xcodeproj/project.pbxproj", "/* base */\n/* B */\n");
        run_git(&["commit", "-q", "-am", "branch b"]);

        let merge = git_command(&repo)
            .args(["merge", "--no-commit", "branch-a"])
            .output()
            .unwrap();
        assert!(!merge.status.success(), "expected merge conflict");

        let entries = unmerged(&repo).unwrap();
        assert_eq!(entries.len(), 2);

        let (remaining, stats) =
            union_with_stats(&repo, &ws, entries, UnionMode::Structural).unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].path, "App.xcodeproj/project.pbxproj");
        assert_eq!(stats.delimited_list_hunks, 1);
        assert_eq!(stats.remaining_conflicts, 0);

        let resolved = fs::read_to_string(repo.join("src/modes.rs")).unwrap();
        assert!(resolved.contains("AppendOnly"), "{resolved}");
        assert!(resolved.contains("Structural"), "{resolved}");
        assert!(!has_markers(&repo.join("src/modes.rs")));
    }

    #[test]
    fn structural_handles_rust_lifetimes_and_char_literals_with_trailing_comments() {
        // Trailing-comma merge on Rust enum variant containing a lifetime `&'a str`
        // and an inline `// comment` must place `,` BEFORE the comment.
        let lifetime_enum = "\
enum Token<'a> {
<<<<<<< landed (HEAD)
    Ident(&'a str), // base
    Number(&'a str) // added by ours
||||||| base
    Ident(&'a str) // base
=======
    Ident(&'a str), // base
    Slash(char) // '/' literal
>>>>>>> yours
}
";
        let (out, rem, stats) = resolve_diff3_structural("src/lexer.rs", lifetime_enum);
        assert_eq!(rem, 0);
        assert_eq!(stats.delimited_list_hunks, 1);
        assert_eq!(
            out,
            "enum Token<'a> {\n    Ident(&'a str), // base\n    Number(&'a str), // added by ours\n    Slash(char) // '/' literal\n}\n"
        );

        // Multi-line functions with lifetimes sharing inner lines must not miscount `{`/`}`.
        let lifetime_fns = "\
<<<<<<< landed (HEAD)
fn first<'a>(s: &'a str) -> &'a str {
    let sep = '/';
    let _ = sep;
    s
}
||||||| base
=======
fn second<'a>(s: &'a str) -> &'a str {
    let sep = '/';
    let _ = sep;
    s
}
>>>>>>> yours
";
        let (fn_out, fn_rem, fn_stats) = resolve_diff3_structural("src/lexer.rs", lifetime_fns);
        assert_eq!(fn_rem, 0);
        assert_eq!(fn_stats.append_hunks, 1);
        assert!(fn_out.contains(
            "fn first<'a>(s: &'a str) -> &'a str {\n    let sep = '/';\n    let _ = sep;\n    s\n}\n"
        ));
        assert!(fn_out.contains(
            "fn second<'a>(s: &'a str) -> &'a str {\n    let sep = '/';\n    let _ = sep;\n    s\n}\n"
        ));
    }
}
