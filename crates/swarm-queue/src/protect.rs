//! Protected-path integrity checks: line-deletion, semantic monotone tests,
//! delta-coverage non-erosion, and counterfactual test-grafting.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use swarm_workspace::CheckpointStore;

use crate::json::{parse_json, JsonVal};
use crate::process::{
    checked, gate_command, gate_command_with_writable, git, git_command, spawn_in_group,
    wait_limited, RunContext,
};

static TEMP_NONCE: AtomicU64 = AtomicU64::new(1);

fn next_temp_dir(prefix: &str) -> PathBuf {
    let nonce = TEMP_NONCE.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!("swarm-{prefix}-{}-{nonce}", std::process::id()))
}

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn create(prefix: &str) -> io::Result<Self> {
        use std::os::unix::fs::DirBuilderExt;
        let path = next_temp_dir(prefix);
        fs::DirBuilder::new().mode(0o700).create(&path)?;
        Ok(Self(path))
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// The lines a diff removes from one file, by content.
/// Returns `None` if Git reports the file as binary.
pub fn removed_lines(worker: &Path, range: &[&str], path: &str) -> io::Result<Option<Vec<String>>> {
    let literal = format!(":(literal){path}");
    let mut args = vec!["diff", "--unified=0", "--no-renames"];
    args.extend_from_slice(range);
    args.extend_from_slice(&["--", &literal]);
    let diff = checked(git_command(worker).args(&args), "diff protected file")?;
    let diff = String::from_utf8_lossy(&diff.stdout);
    if diff.lines().any(|line| line.starts_with("Binary files ")) {
        return Ok(None);
    }
    Ok(Some(
        diff.lines()
            .skip_while(|line| !line.starts_with("@@"))
            .filter_map(|line| line.strip_prefix('-'))
            .map(str::to_owned)
            .collect(),
    ))
}

/// True if the worker's files remove a line from a protected file that
/// exists at `tip`, other than lines the submission's own change removed.
pub fn rewrites_protected(
    worker: &Path,
    tip: &str,
    submission: &str,
    protect: Option<&str>,
) -> io::Result<bool> {
    let Some(pathspec) = protect else {
        return Ok(false);
    };
    git(worker, &["add", "--all"])?;
    let changed = checked(
        git_command(worker).args([
            "diff",
            "--cached",
            "--name-only",
            "-z",
            "--no-renames",
            tip,
            "--",
            pathspec,
        ]),
        "list protected changes",
    )?;
    for path in String::from_utf8_lossy(&changed.stdout)
        .split('\0')
        .filter(|path| !path.is_empty())
    {
        let landed = git_command(worker)
            .args(["cat-file", "-e", &format!("{tip}:{path}")])
            .output()?
            .status
            .success();
        if !landed {
            continue;
        }
        // A binary file has no lines to compare: any change counts as a rewrite.
        let Some(removed) = removed_lines(worker, &["--cached", tip], path)? else {
            return Ok(true);
        };
        let parent = format!("{submission}~1");
        let mut own = removed_lines(worker, &[&parent, submission], path)?.unwrap_or_default();
        for line in removed {
            match own.iter().position(|allowed| *allowed == line) {
                Some(found) => drop(own.swap_remove(found)),
                None => return Ok(true),
            }
        }
    }
    Ok(false)
}

/// Protection enforcement mode for `--protect`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ProtectMode {
    /// Legacy line-deletion guard (rejects removed lines in protected paths).
    #[default]
    Lines,
    /// Monotone test & assertion cardinality guard (allows expected-value/type
    /// updates while blocking deleted tests, skip/ignore, early returns, and
    /// dropped assertions).
    Semantic,
    /// Counterfactual test-grafting: runs `test_cmd` with `candidate`'s code
    /// against `tip`'s unmodified protected files (plus monotone checks).
    Strict,
    /// Language-agnostic test-identity ratcheting (Layer 1 manifest diff) plus
    /// O(diff) hollow-test assertion-balance guard (Layer 2).
    Identity,
}

impl ProtectMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Lines => "lines",
            Self::Semantic => "semantic",
            Self::Strict => "strict",
            Self::Identity => "identity",
        }
    }
}

impl fmt::Display for ProtectMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ProtectMode {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "lines" => Ok(Self::Lines),
            "semantic" => Ok(Self::Semantic),
            "strict" => Ok(Self::Strict),
            "identity" | "test-identity" => Ok(Self::Identity),
            other => Err(format!(
                "unknown protect mode '{other}' (expected lines, semantic, strict, or identity)"
            )),
        }
    }
}

/// Structured result of a protection or coverage-erosion check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProtectVerdict {
    pub allowed: bool,
    pub reasons: Vec<String>,
}

impl ProtectVerdict {
    pub fn allow() -> Self {
        Self {
            allowed: true,
            reasons: Vec::new(),
        }
    }

    pub fn reject(reasons: Vec<String>) -> Self {
        Self {
            allowed: reasons.is_empty(),
            reasons,
        }
    }

    pub fn merge(&mut self, other: ProtectVerdict) {
        if !other.allowed {
            self.allowed = false;
        }
        self.reasons.extend(other.reasons);
    }
}

/// Parsed summary of a single test function across Python, Rust, JS/TS, Go, or Swift.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TestFunction {
    pub name: String,
    pub skipped: bool,
    pub early_exit: bool,
    pub assertions: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Lang {
    Python,
    Rust,
    JsTs,
    Go,
    Swift,
    Generic,
}

fn detect_lang(path: &str) -> Lang {
    let ext = Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "py" => Lang::Python,
        "rs" => Lang::Rust,
        "js" | "jsx" | "ts" | "tsx" | "mjs" | "cjs" | "mts" | "cts" => Lang::JsTs,
        "go" => Lang::Go,
        "swift" => Lang::Swift,
        _ => Lang::Generic,
    }
}

/// Parse test functions, skip/ignore annotations, early exits, and assertion
/// counts from a Python, Rust, JS/TS, Go, or Swift source file.
pub fn parse_test_functions(path: &str, content: &str) -> Vec<TestFunction> {
    match detect_lang(path) {
        Lang::Python => parse_python_tests(content),
        Lang::Rust => parse_rust_tests(content),
        Lang::JsTs => parse_jsts_tests(content),
        Lang::Go => parse_go_tests(content),
        Lang::Swift => parse_swift_tests(content),
        Lang::Generic => {
            let py = parse_python_tests(content);
            if !py.is_empty() {
                return py;
            }
            let rs = parse_rust_tests(content);
            if !rs.is_empty() {
                return rs;
            }
            let js = parse_jsts_tests(content);
            if !js.is_empty() {
                return js;
            }
            parse_swift_tests(content)
        }
    }
}

fn leading_indent(line: &str) -> usize {
    let mut n = 0usize;
    for ch in line.chars() {
        match ch {
            ' ' => n += 1,
            '\t' => n += 4,
            _ => break,
        }
    }
    n
}

fn strip_python_inline_comment(line: &str) -> &str {
    &line[..python_code_position(line, |b| b == b'#').unwrap_or(line.len())]
}

fn python_code_position(line: &str, mut matches: impl FnMut(u8) -> bool) -> Option<usize> {
    let bytes = line.as_bytes();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    for (i, &b) in bytes.iter().enumerate() {
        if escaped {
            escaped = false;
            continue;
        }
        if b == b'\\' && (in_single || in_double) {
            escaped = true;
            continue;
        }
        if b == b'\'' && !in_double {
            in_single = !in_single;
        } else if b == b'"' && !in_single {
            in_double = !in_double;
        } else if !in_single && !in_double && matches(b) {
            return Some(i);
        }
    }
    None
}

// Only a colon outside parameters, annotations and strings starts the suite.
fn python_suite_start(line: &str, depth: &mut usize) -> Option<usize> {
    let pos = python_code_position(line, |b| {
        match b {
            b'(' | b'[' | b'{' => *depth += 1,
            b')' | b']' | b'}' => *depth = depth.saturating_sub(1),
            b'#' => return true,
            b':' => return *depth == 0,
            _ => {}
        }
        false
    })?;
    (line.as_bytes()[pos] == b':').then_some(pos + 1)
}

fn is_python_skip_decorator(trimmed: &str) -> bool {
    let lower = trimmed.to_ascii_lowercase();
    if !lower.starts_with('@') {
        return false;
    }
    lower.contains("unittest.skip")
        || lower.contains("pytest.mark.skip")
        || lower.contains("pytest.mark.xfail")
        || lower.contains(".skipif")
        || lower.contains(".skipunless")
        || lower.starts_with("@skip(")
        || lower == "@skip"
        || lower.starts_with("@skipif(")
        || lower.starts_with("@skipunless(")
}

fn has_word_prefix(s: &str, word: &str) -> bool {
    if let Some(rest) = s.strip_prefix(word) {
        rest.is_empty()
            || !rest
                .as_bytes()
                .first()
                .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
    } else {
        false
    }
}

fn is_python_assertion(code: &str) -> bool {
    let trimmed = code.trim();
    if trimmed.is_empty() {
        return false;
    }
    has_word_prefix(trimmed, "assert")
        || trimmed.contains("self.assert")
        || trimmed.contains("pytest.raises(")
        || trimmed.contains("self.fail(")
        || trimmed.contains("assert_")
}

fn is_python_runtime_skip(code: &str) -> bool {
    let trimmed = code.trim();
    trimmed.contains("self.skipTest(")
        || trimmed.contains("pytest.skip(")
        || trimmed.contains("unittest.SkipTest")
}

fn is_python_early_exit_stmt(code: &str) -> bool {
    let trimmed = code.trim();
    if has_word_prefix(trimmed, "return") || trimmed == "pass" || has_word_prefix(trimmed, "pass") {
        return true;
    }
    // Single-line `if ...: return` or `if ...: pass`
    if let Some(colon_idx) = trimmed.find(':') {
        let after = trimmed[colon_idx + 1..].trim();
        if !after.is_empty() && (has_word_prefix(after, "return") || has_word_prefix(after, "pass"))
        {
            return true;
        }
    }
    false
}

fn parse_python_tests(content: &str) -> Vec<TestFunction> {
    let lines: Vec<&str> = content.lines().collect();
    let mut tests = Vec::new();
    // Stack of (class_indent, class_name, class_skipped)
    let mut classes: Vec<(usize, String, bool)> = Vec::new();
    // Pending decorators: (indent, line)
    let mut decorators: Vec<(usize, String)> = Vec::new();

    let mut i = 0usize;
    while i < lines.len() {
        let raw = lines[i];
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            i += 1;
            continue;
        }
        let indent = leading_indent(raw);

        while classes.last().is_some_and(|(ci, _, _)| indent <= *ci) {
            classes.pop();
        }

        if trimmed.starts_with('@') {
            decorators.push((indent, trimmed.to_owned()));
            i += 1;
            continue;
        }

        if let Some(rest) = trimmed.strip_prefix("class ") {
            let class_name = rest
                .split(['(', ':'])
                .next()
                .unwrap_or("")
                .trim()
                .to_owned();
            let class_skipped = decorators
                .iter()
                .any(|(di, d)| *di == indent && is_python_skip_decorator(d));
            decorators.clear();
            if !class_name.is_empty() {
                classes.push((indent, class_name, class_skipped));
            }
            i += 1;
            continue;
        }

        let def_rest = trimmed
            .strip_prefix("def ")
            .or_else(|| trimmed.strip_prefix("async def "));

        if let Some(rest) = def_rest {
            let fn_name = rest.split('(').next().unwrap_or("").trim();
            let matching_decorators: Vec<&str> = decorators
                .iter()
                .filter(|(di, _)| *di == indent)
                .map(|(_, d)| d.as_str())
                .collect();
            let dec_skipped = matching_decorators
                .iter()
                .any(|d| is_python_skip_decorator(d));
            decorators.clear();

            if fn_name.starts_with("test_") {
                let class_skipped = classes.iter().any(|(_, _, sk)| *sk);
                let qualified_name = if let Some((_, cname, _)) = classes.last() {
                    format!("{cname}.{fn_name}")
                } else {
                    fn_name.to_owned()
                };

                let mut skipped = dec_skipped || class_skipped;
                let mut assertions = 0usize;
                let mut early_exit_indices: Vec<usize> = Vec::new();
                let mut assertion_indices: Vec<usize> = Vec::new();

                let mut depth = 0;
                let mut j = i;
                let mut inline_body = None;
                while j < lines.len() {
                    if let Some(start) = python_suite_start(lines[j], &mut depth) {
                        inline_body = Some(&lines[j][start..]);
                        break;
                    }
                    j += 1;
                }
                let mut body_base_indent: Option<usize> = None;
                let mut nested_def_indent: Option<usize> = None;
                let mut in_docstring: Option<&'static str> = None;
                let mut stmt_idx = 0usize;

                while j < lines.len() {
                    let (body_raw, body_indent) = match inline_body.take() {
                        Some(body) => (body, indent + 1),
                        None => (lines[j], leading_indent(lines[j])),
                    };
                    let body_trimmed = body_raw.trim();
                    if body_trimmed.is_empty() {
                        j += 1;
                        continue;
                    }
                    if body_indent <= indent && in_docstring.is_none() {
                        break;
                    }

                    if let Some(delim) = in_docstring {
                        if body_trimmed.contains(delim) {
                            in_docstring = None;
                        }
                        j += 1;
                        continue;
                    }

                    if body_trimmed.starts_with('#') {
                        j += 1;
                        continue;
                    }

                    // Handle triple-quoted docstrings.
                    let mut is_docstring_line = false;
                    for delim in ["\"\"\"", "'''"] {
                        if let Some(after) = body_trimmed.strip_prefix(delim) {
                            if !after.contains(delim) {
                                in_docstring = Some(delim);
                            }
                            is_docstring_line = true;
                            break;
                        }
                    }
                    if is_docstring_line {
                        j += 1;
                        continue;
                    }

                    if body_base_indent.is_none() {
                        body_base_indent = Some(body_indent);
                    }

                    if let Some(ni) = nested_def_indent {
                        if body_indent <= ni {
                            nested_def_indent = None;
                        } else {
                            j += 1;
                            continue;
                        }
                    }

                    let code = strip_python_inline_comment(body_raw).trim();
                    if code.starts_with("def ")
                        || code.starts_with("async def ")
                        || code.starts_with("class ")
                    {
                        nested_def_indent = Some(body_indent);
                        j += 1;
                        continue;
                    }

                    if is_python_runtime_skip(code) {
                        skipped = true;
                    }
                    if is_python_assertion(code) {
                        assertions += 1;
                        assertion_indices.push(stmt_idx);
                    } else if is_python_early_exit_stmt(code)
                        && body_base_indent.is_some_and(|bi| body_indent >= bi)
                    {
                        early_exit_indices.push(stmt_idx);
                    }

                    stmt_idx += 1;
                    j += 1;
                }

                // An early exit is any `return`/`pass` appearing before the final
                // assertion, or in a test body with zero assertions.
                let last_assertion = assertion_indices.last().copied();
                let early_exit = early_exit_indices.iter().any(|&ei| match last_assertion {
                    Some(la) => ei < la,
                    None => true,
                });

                tests.push(TestFunction {
                    name: qualified_name,
                    skipped,
                    early_exit,
                    assertions,
                });
                i = j;
                continue;
            }
        } else {
            decorators.clear();
        }
        i += 1;
    }

    tests
}

/// Strip `//` and `/* ... */` comments from Rust/JS/TS source while keeping
/// string literals intact (replacing comments with spaces to preserve tokens).
fn strip_c_style_comments(src: &str) -> String {
    let bytes = src.as_bytes();
    let mut out = String::with_capacity(src.len());
    let mut i = 0usize;
    let mut quote = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(delimiter) = quote {
            let ch = src[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
            if ch == '\\' && i < bytes.len() {
                let escaped = src[i..].chars().next().unwrap();
                out.push(escaped);
                i += escaped.len_utf8();
            } else if ch == delimiter {
                quote = None;
            }
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            let mut depth = 1usize;
            while i < bytes.len() && depth > 0 {
                if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
                    depth += 1;
                    i += 2;
                } else if bytes[i] == b'*' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                    depth -= 1;
                    i += 2;
                } else {
                    if bytes[i] == b'\n' {
                        out.push('\n');
                    }
                    i += 1;
                }
            }
            out.push(' ');
            continue;
        }
        if matches!(b, b'"' | b'`') {
            quote = Some(b as char);
        }
        // Only treat `'` as single-quoted string if it looks like a char literal
        // or JS string, avoiding Rust lifetime tokens like `'a` or `&'static`.
        if b == b'\'' {
            let is_char_lit = (i + 2 < bytes.len() && bytes[i + 2] == b'\'')
                || (i + 3 < bytes.len() && bytes[i + 1] == b'\\' && bytes[i + 3] == b'\'');
            let is_rust_lifetime = i + 1 < bytes.len()
                && (bytes[i + 1].is_ascii_alphabetic() || bytes[i + 1] == b'_')
                && !is_char_lit;
            if !is_rust_lifetime {
                quote = Some(b as char);
            }
            out.push('\'');
            i += 1;
            continue;
        }
        // Preserve valid UTF-8 characters.
        let ch = src[i..].chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn find_matching_delim(src: &str, open_idx: usize, open: u8, close: u8) -> Option<usize> {
    let bytes = src.as_bytes();
    let mut depth = 0usize;
    let mut i = open_idx;
    let mut in_double = false;
    let mut in_backtick = false;
    while i < bytes.len() {
        let b = bytes[i];
        if in_double {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == b'"' {
                in_double = false;
            }
            i += 1;
            continue;
        }
        if in_backtick {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == b'`' {
                in_backtick = false;
            }
            i += 1;
            continue;
        }
        if b == b'"' {
            in_double = true;
            i += 1;
            continue;
        }
        if b == b'`' {
            in_backtick = true;
            i += 1;
            continue;
        }
        if b == open {
            depth += 1;
        } else if b == close {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn count_and_locate_tokens(body: &str, patterns: &[&str]) -> Vec<usize> {
    let bytes = body.as_bytes();
    let mut positions = Vec::new();
    let mut in_double = false;
    let mut in_backtick = false;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if in_double {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == b'"' {
                in_double = false;
            }
            i += 1;
            continue;
        }
        if in_backtick {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == b'`' {
                in_backtick = false;
            }
            i += 1;
            continue;
        }
        if b == b'"' {
            in_double = true;
            i += 1;
            continue;
        }
        if b == b'`' {
            in_backtick = true;
            i += 1;
            continue;
        }
        let prev_is_ident = i > 0 && is_ident_byte(bytes[i - 1]);
        if !prev_is_ident {
            if let Some(pat) = patterns
                .iter()
                .find(|pat| bytes[i..].starts_with(pat.as_bytes()))
            {
                positions.push(i);
                i += pat.len();
                continue;
            }
        }
        i += 1;
    }
    positions
}

fn locate_top_level_returns(body: &str) -> Vec<usize> {
    let bytes = body.as_bytes();
    let mut positions = Vec::new();
    let mut in_double = false;
    let mut in_backtick = false;
    let mut brace_depth = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if in_double {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == b'"' {
                in_double = false;
            }
            i += 1;
            continue;
        }
        if in_backtick {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == b'`' {
                in_backtick = false;
            }
            i += 1;
            continue;
        }
        if b == b'"' {
            in_double = true;
            i += 1;
            continue;
        }
        if b == b'`' {
            in_backtick = true;
            i += 1;
            continue;
        }
        if b == b'{' {
            brace_depth += 1;
            i += 1;
            continue;
        }
        if b == b'}' {
            brace_depth = brace_depth.saturating_sub(1);
            i += 1;
            continue;
        }
        // Only count `return` at the test function's own block depth (0 inside body,
        // or inside a direct `if { return; }` at depth 1), ignoring nested `fn`s.
        let prev_is_ident = i > 0 && is_ident_byte(bytes[i - 1]);
        if !prev_is_ident && bytes[i..].starts_with(b"fn ") {
            // Skip nested `fn foo(...) { ... }` completely.
            if let Some(rel_open) = body[i..].find('{') {
                if let Some(rel_close) = find_matching_delim(body, i + rel_open, b'{', b'}') {
                    i = rel_close + 1;
                    continue;
                }
            }
        }
        if brace_depth <= 1 && !prev_is_ident && bytes[i..].starts_with(b"return") {
            let after_idx = i + "return".len();
            let next_is_ident = after_idx < bytes.len() && is_ident_byte(bytes[after_idx]);
            if !next_is_ident {
                positions.push(i);
                i = after_idx;
                continue;
            }
        }
        i += 1;
    }
    positions
}

fn is_rust_test_attr(attr: &str) -> bool {
    let compact: String = attr.chars().filter(|c| !c.is_whitespace()).collect();
    compact == "#[test]"
        || compact.ends_with("::test]")
        || compact.contains("::test(")
        || compact.starts_with("#[rstest")
        || compact.starts_with("#[test_case")
        || (compact.starts_with("#[cfg_attr(") && compact.contains(",test)]"))
}

fn is_rust_ignore_attr(attr: &str) -> bool {
    let compact: String = attr.chars().filter(|c| !c.is_whitespace()).collect();
    compact == "#[ignore]"
        || compact.starts_with("#[ignore=")
        || compact.starts_with("#[ignore(")
        || compact == "#[cfg(any())]"
}

fn is_rust_should_panic_attr(attr: &str) -> bool {
    let compact: String = attr.chars().filter(|c| !c.is_whitespace()).collect();
    compact == "#[should_panic]" || compact.starts_with("#[should_panic(")
}

fn parse_rust_tests(content: &str) -> Vec<TestFunction> {
    let clean = crate::syntax::mask_non_code(content, "tests.rs");
    // Track inline modules separately from other braced items. Test bodies
    // are consumed in one step and leave the enclosing depth unchanged.
    let mut modules = Vec::<(usize, &str)>::new();
    let mut depth = 0usize;
    let bytes = clean.as_bytes();
    let mut tests = Vec::new();
    let mut attrs: Vec<String> = Vec::new();
    let mut i = 0usize;

    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }

        // Collect `#[...]` attributes (skip inner attributes `#![...]`).
        if bytes[i] == b'#' && i + 1 < bytes.len() && bytes[i + 1] == b'[' {
            if let Some(end) = find_matching_delim(&clean, i + 1, b'[', b']') {
                attrs.push(clean[i..=end].to_owned());
                i = end + 1;
                continue;
            }
        }

        // Check for function item after optional qualifiers (`pub(...)`, `async`, `unsafe`, `const`).
        if !attrs.is_empty() && attrs.iter().any(|a| is_rust_test_attr(a)) {
            let mut cursor = i;
            let mut found_fn = false;
            for _ in 0..8 {
                while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
                    cursor += 1;
                }
                if clean[cursor..].starts_with("pub") {
                    let after = cursor + 3;
                    if after < bytes.len() && !is_ident_byte(bytes[after]) {
                        cursor = after;
                        while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
                            cursor += 1;
                        }
                        if cursor < bytes.len() && bytes[cursor] == b'(' {
                            if let Some(end_p) = find_matching_delim(&clean, cursor, b'(', b')') {
                                cursor = end_p + 1;
                            }
                        }
                        continue;
                    }
                }
                let mut advanced = false;
                for kw in ["async", "unsafe", "const"] {
                    if clean[cursor..].starts_with(kw) {
                        let after = cursor + kw.len();
                        if after < bytes.len() && !is_ident_byte(bytes[after]) {
                            cursor = after;
                            advanced = true;
                            break;
                        }
                    }
                }
                if advanced {
                    continue;
                }
                if clean[cursor..].starts_with("fn")
                    && cursor + 2 < bytes.len()
                    && !is_ident_byte(bytes[cursor + 2])
                {
                    cursor += 2;
                    found_fn = true;
                }
                break;
            }

            if found_fn {
                while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
                    cursor += 1;
                }
                let name_start = cursor;
                while cursor < bytes.len() && is_ident_byte(bytes[cursor]) {
                    cursor += 1;
                }
                let fn_name = clean[name_start..cursor].to_owned();
                if let Some(rel_open) = clean[cursor..].find('{') {
                    let open_idx = cursor + rel_open;
                    if let Some(close_idx) = find_matching_delim(&clean, open_idx, b'{', b'}') {
                        let body = &clean[open_idx + 1..close_idx];
                        let skipped = attrs.iter().any(|a| is_rust_ignore_attr(a));
                        let should_panic = attrs.iter().any(|a| is_rust_should_panic_attr(a));
                        let mut assert_positions = count_and_locate_tokens(
                            body,
                            &[
                                "assert!",
                                "assert_eq!",
                                "assert_ne!",
                                "assert_matches!",
                                "debug_assert!",
                                "debug_assert_eq!",
                                "debug_assert_ne!",
                            ],
                        );
                        assert_positions.sort_unstable();
                        let return_positions = locate_top_level_returns(body);
                        let last_assert = assert_positions.last().copied();
                        let early_exit = return_positions.iter().any(|&rp| match last_assert {
                            Some(la) => rp < la,
                            None => !should_panic,
                        });
                        let assertions = assert_positions.len() + usize::from(should_panic);
                        if !fn_name.is_empty() {
                            tests.push(TestFunction {
                                name: modules
                                    .iter()
                                    .map(|(_, name)| *name)
                                    .chain(std::iter::once(fn_name.as_str()))
                                    .collect::<Vec<_>>()
                                    .join("::"),
                                skipped,
                                early_exit,
                                assertions,
                            });
                        }
                        attrs.clear();
                        i = close_idx + 1;
                        continue;
                    }
                }
            }
        }

        // Advance past non-attribute token; clear stale attributes when hitting
        // statement/item boundaries or non-attribute tokens.
        if !attrs.is_empty() {
            attrs.clear();
        }
        if is_ident_byte(bytes[i]) {
            let start = i;
            while i < bytes.len() && is_ident_byte(bytes[i]) {
                i += 1;
            }
            if &clean[start..i] == "mod" {
                let tail = clean[i..].trim_start();
                let end = tail
                    .find(|c: char| !c.is_alphanumeric() && c != '_' && c != '#')
                    .unwrap_or(tail.len());
                if end > 0 && tail[end..].trim_start().starts_with('{') {
                    modules.push((depth + 1, &tail[..end]));
                }
            }
            continue;
        }
        match bytes[i] {
            b'{' => depth += 1,
            b'}' => {
                if modules.last().is_some_and(|&(level, _)| level == depth) {
                    modules.pop();
                }
                depth = depth.saturating_sub(1);
            }
            _ => {}
        }
        i += 1;
    }

    tests
}

fn extract_js_string_arg(s: &str) -> Option<(String, usize)> {
    let trimmed = s.trim_start();
    let ws = s.len() - trimmed.len();
    let quote = trimmed.as_bytes().first().copied()?;
    if !matches!(quote, b'"' | b'\'' | b'`') {
        return None;
    }
    let bytes = trimmed.as_bytes();
    let mut i = 1usize;
    let mut out = String::new();
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            i += 1;
        } else if bytes[i] == quote {
            return Some((out, ws + i + 1));
        }
        let ch = trimmed[i..].chars().next()?;
        out.push(ch);
        i += ch.len_utf8();
    }
    None
}

fn js_callback_body(args: &str) -> &str {
    let mut rest = args;
    // Skip parameter lists, including destructuring and nested default callbacks.
    loop {
        let Some(i) = rest.find(['(', '{', '=']) else {
            return args;
        };
        match rest.as_bytes()[i] {
            b'(' => {
                let Some(end) = find_matching_delim(rest, i, b'(', b')') else {
                    return args;
                };
                rest = &rest[end + 1..];
            }
            b'=' if rest[i..].starts_with("=>") => {
                rest = rest[i + 2..].trim_start();
                break;
            }
            b'{' => {
                rest = &rest[i..];
                break;
            }
            _ => rest = &rest[i + 1..],
        }
    }
    // Only an immediate brace starts an arrow block. Later braces can be
    // object literals anywhere in the assertion expression.
    if rest.starts_with('{') {
        find_matching_delim(rest, 0, b'{', b'}').map_or(args, |end| &rest[1..end])
    } else {
        rest
    }
}

fn parse_jsts_tests(content: &str) -> Vec<TestFunction> {
    let clean = strip_c_style_comments(content);
    let bytes = clean.as_bytes();
    let mut tests = Vec::new();
    // Keep enclosing suites in source order. Dynamic titles still propagate skips.
    let mut suites: Vec<(usize, Option<String>, bool)> = Vec::new();

    let prefixes: &[(&str, bool)] = &[
        ("test.skip(", true),
        ("it.skip(", true),
        ("test.todo(", true),
        ("it.todo(", true),
        ("xtest(", true),
        ("xit(", true),
        ("test.only(", false),
        ("it.only(", false),
        ("test(", false),
        ("it(", false),
    ];

    let mut i = 0usize;
    while i < bytes.len() {
        while suites.last().is_some_and(|(end, _, _)| i >= *end) {
            suites.pop();
        }
        let prev_is_ident = i > 0 && (is_ident_byte(bytes[i - 1]) || bytes[i - 1] == b'.');
        if !prev_is_ident {
            for (prefix, skipped) in [
                ("describe(", false),
                ("describe.only(", false),
                ("describe.skip(", true),
                ("xdescribe(", true),
            ] {
                if bytes[i..].starts_with(prefix.as_bytes()) {
                    let open = i + prefix.len() - 1;
                    if let Some(end) = find_matching_delim(&clean, open, b'(', b')') {
                        let title = extract_js_string_arg(&clean[open + 1..end]).map(|(s, _)| s);
                        suites.push((end, title, skipped));
                    }
                    break;
                }
            }
            let mut matched = None;
            for &(prefix, is_skip) in prefixes {
                if bytes[i..].starts_with(prefix.as_bytes()) {
                    matched = Some((prefix, is_skip));
                    break;
                }
            }
            if let Some((prefix, is_skip)) = matched {
                let open_p = i + prefix.len() - 1;
                if let Some(close_p) = find_matching_delim(&clean, open_p, b'(', b')') {
                    let args = &clean[open_p + 1..close_p];
                    if let Some((name, after_name)) = extract_js_string_arg(args) {
                        let body = js_callback_body(&args[after_name..]);
                        let name = suites
                            .iter()
                            .filter_map(|(_, title, _)| title.as_deref())
                            .chain([name.as_str()])
                            .collect::<Vec<_>>()
                            .join("::");
                        let in_skipped_describe = suites.iter().any(|(_, _, skipped)| *skipped);
                        let runtime_skip = body.contains(".skip(") || body.contains("this.skip()");
                        let skipped = is_skip || in_skipped_describe || runtime_skip;
                        let mut assert_positions =
                            count_and_locate_tokens(body, &["expect(", "assert(", "assert."]);
                        assert_positions.sort_unstable();
                        let return_positions = locate_top_level_returns(body);
                        let last_assert = assert_positions.last().copied();
                        let early_exit = return_positions.iter().any(|&rp| match last_assert {
                            Some(la) => rp < la,
                            None => true,
                        });
                        tests.push(TestFunction {
                            name,
                            skipped,
                            early_exit,
                            assertions: assert_positions.len(),
                        });
                        i = close_p + 1;
                        continue;
                    }
                }
            }
        }
        i += 1;
    }

    tests
}

/// Replace Go comments and the contents of string and rune literals with
/// placeholders, so braces and keywords inside them cannot confuse the scanner.
fn blank_go_literals(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let mut chars = src.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '/' if chars.peek() == Some(&'/') => while chars.next_if(|n| *n != '\n').is_some() {},
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                let mut prev = ' ';
                for n in chars.by_ref() {
                    if prev == '*' && n == '/' {
                        break;
                    }
                    prev = n;
                }
                out.push(' ');
            }
            '"' | '\'' | '`' => {
                while let Some(n) = chars.next() {
                    if n == c {
                        break;
                    }
                    // Raw (backtick) strings have no escapes.
                    if n == '\\' && c != '`' {
                        chars.next();
                    }
                }
                out.push_str(" _ ");
            }
            other => out.push(other),
        }
    }
    out
}

/// Parameter name in a `name *testing.T` signature fragment.
fn go_testing_param(signature: &str) -> Option<&str> {
    let (before, _) = signature.split_once("*testing.T")?;
    before
        .trim_end()
        .rsplit(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .next()
        .filter(|name| !name.is_empty())
}

fn parse_go_tests(content: &str) -> Vec<TestFunction> {
    let clean = blank_go_literals(content);
    let mut tests = Vec::new();
    let mut offset = 0usize;

    for line in clean.split_inclusive('\n') {
        let start = offset;
        offset += line.len();
        let Some(rest) = line.strip_prefix("func Test") else {
            continue;
        };
        let Some((suffix, _)) = rest.split_once('(') else {
            continue;
        };
        let suffix = suffix.trim();
        // `go test` ignores `Testfoo`: the next character must not be lowercase.
        if suffix.starts_with(|c: char| c.is_lowercase()) {
            continue;
        }
        let Some(open_p) = clean[start..].find('(').map(|i| start + i) else {
            continue;
        };
        let Some(close_p) = find_matching_delim(&clean, open_p, b'(', b')') else {
            continue;
        };
        let Some(param) = go_testing_param(&clean[open_p + 1..close_p]) else {
            continue;
        };
        let Some(open_b) = clean[close_p..].find('{').map(|i| close_p + i) else {
            continue;
        };
        let Some(close_b) = find_matching_delim(&clean, open_b, b'{', b'}') else {
            continue;
        };
        let body = &clean[open_b + 1..close_b];

        // Subtests and closures may bind `*testing.T` under another name.
        let mut receivers = BTreeSet::from([param]);
        let mut closures = Vec::new();
        for pos in count_and_locate_tokens(body, &["func(", "func ("]) {
            let Some(open) = body[pos..].find('{').map(|i| pos + i) else {
                continue;
            };
            receivers.extend(go_testing_param(&body[pos..open]));
            if let Some(close) = find_matching_delim(body, open, b'{', b'}') {
                closures.push((open, close));
            }
        }
        let calls = |methods: &[&str]| -> Vec<String> {
            receivers
                .iter()
                .flat_map(|r| methods.iter().map(move |m| format!("{r}.{m}(")))
                .collect()
        };
        let skips = calls(&["Skip", "SkipNow", "Skipf"]);
        let skips: Vec<&str> = skips.iter().map(String::as_str).collect();
        let mut asserts = calls(&["Error", "Errorf", "Fatal", "Fatalf", "Fail", "FailNow"]);
        asserts.extend(["assert.".to_owned(), "require.".to_owned()]);
        let asserts: Vec<&str> = asserts.iter().map(String::as_str).collect();

        let assert_positions = count_and_locate_tokens(body, &asserts);
        let last_assert = assert_positions.last().copied();
        let early_exit = locate_top_level_returns(body)
            .into_iter()
            .filter(|rp| !closures.iter().any(|&(s, e)| *rp > s && *rp < e))
            .any(|rp| last_assert.is_none_or(|la| rp < la));

        tests.push(TestFunction {
            name: format!("Test{suffix}"),
            skipped: !count_and_locate_tokens(body, &skips).is_empty(),
            early_exit,
            assertions: assert_positions.len(),
        });
    }

    tests
}

fn swift_attr_is(attr: &str, name: &str) -> bool {
    let Some(rest) = attr.strip_prefix('@').and_then(|s| s.strip_prefix(name)) else {
        return false;
    };
    rest.is_empty() || !rest.as_bytes().first().is_some_and(|b| is_ident_byte(*b))
}

fn swift_attr_is_disabled(attr: &str) -> bool {
    let compact: String = attr.chars().filter(|c| !c.is_whitespace()).collect();
    compact.contains(".disabled(")
        || compact.contains(".disabled)")
        || compact.contains(".disabled,")
}

fn is_xctest_method_name(name: &str) -> bool {
    let Some(suffix) = name.strip_prefix("test") else {
        return false;
    };
    suffix.is_empty()
        || suffix
            .as_bytes()
            .first()
            .is_some_and(|b| b.is_ascii_uppercase() || *b == b'_')
}

/// Parse Swift Testing (`@Test func ...`) and XCTest (`func test...()`)
/// functions, `.disabled` / `XCTSkip` markers, early returns, and Swift
/// assertions (`#expect`, `#require`, `XCTAssert*`, `XCTFail`, `XCTUnwrap`,
/// `Issue.record`).
fn parse_swift_tests(content: &str) -> Vec<TestFunction> {
    let clean = strip_c_style_comments(content);
    let bytes = clean.as_bytes();
    let mut tests = Vec::new();
    let mut skipped_suites: Vec<(usize, usize)> = Vec::new();

    // First pass: find `@Suite(.disabled...)` enclosing ranges.
    let mut scan = 0usize;
    while scan < bytes.len() {
        if bytes[scan] == b'"' {
            scan += 1;
            while scan < bytes.len() {
                if bytes[scan] == b'\\' {
                    scan += 2;
                    continue;
                }
                if bytes[scan] == b'"' {
                    scan += 1;
                    break;
                }
                scan += 1;
            }
            continue;
        }
        if bytes[scan] == b'@' && clean[scan..].starts_with("@Suite") {
            let after = scan + 6;
            if after < bytes.len() && !is_ident_byte(bytes[after]) {
                let mut attr_end = after;
                while attr_end < bytes.len() && bytes[attr_end].is_ascii_whitespace() {
                    attr_end += 1;
                }
                if attr_end < bytes.len() && bytes[attr_end] == b'(' {
                    if let Some(close_p) = find_matching_delim(&clean, attr_end, b'(', b')') {
                        let attr_text = &clean[scan..=close_p];
                        if swift_attr_is_disabled(attr_text) {
                            if let Some(rel_open) = clean[close_p + 1..].find('{') {
                                let open_b = close_p + 1 + rel_open;
                                if let Some(close_b) =
                                    find_matching_delim(&clean, open_b, b'{', b'}')
                                {
                                    skipped_suites.push((open_b, close_b));
                                }
                            }
                        }
                        scan = close_p + 1;
                        continue;
                    }
                }
            }
        }
        scan += 1;
    }

    let mut attrs: Vec<String> = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }

        // Collect `@Attr` / `@Attr(...)` attributes attached to the upcoming declaration.
        if bytes[i] == b'@' {
            let mut end = i + 1;
            while end < bytes.len() && (is_ident_byte(bytes[end]) || bytes[end] == b'.') {
                end += 1;
            }
            if end > i + 1 {
                let mut peek = end;
                while peek < bytes.len() && bytes[peek].is_ascii_whitespace() {
                    peek += 1;
                }
                if peek < bytes.len() && bytes[peek] == b'(' {
                    if let Some(close_p) = find_matching_delim(&clean, peek, b'(', b')') {
                        attrs.push(clean[i..=close_p].to_owned());
                        i = close_p + 1;
                        continue;
                    }
                }
                attrs.push(clean[i..end].to_owned());
                i = end;
                continue;
            }
        }

        // Check for a `func` declaration after optional Swift modifiers.
        let mut cursor = i;
        let mut found_func = false;
        for _ in 0..10 {
            while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
                cursor += 1;
            }
            if cursor >= bytes.len() {
                break;
            }
            if bytes[cursor] == b'@' {
                let mut end = cursor + 1;
                while end < bytes.len() && (is_ident_byte(bytes[end]) || bytes[end] == b'.') {
                    end += 1;
                }
                if end > cursor + 1 {
                    let mut peek = end;
                    while peek < bytes.len() && bytes[peek].is_ascii_whitespace() {
                        peek += 1;
                    }
                    if peek < bytes.len() && bytes[peek] == b'(' {
                        if let Some(close_p) = find_matching_delim(&clean, peek, b'(', b')') {
                            attrs.push(clean[cursor..=close_p].to_owned());
                            cursor = close_p + 1;
                            continue;
                        }
                    }
                    attrs.push(clean[cursor..end].to_owned());
                    cursor = end;
                    continue;
                }
            }
            let mut advanced = false;
            for kw in [
                "public",
                "private",
                "fileprivate",
                "internal",
                "package",
                "open",
                "final",
                "override",
                "static",
                "class",
                "nonisolated",
                "mutating",
                "async",
            ] {
                if clean[cursor..].starts_with(kw) {
                    let after = cursor + kw.len();
                    if after < bytes.len() && !is_ident_byte(bytes[after]) {
                        cursor = after;
                        advanced = true;
                        break;
                    }
                }
            }
            if advanced {
                continue;
            }
            if clean[cursor..].starts_with("func")
                && cursor + 4 < bytes.len()
                && !is_ident_byte(bytes[cursor + 4])
            {
                cursor += 4;
                found_func = true;
            }
            break;
        }

        if found_func {
            while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
                cursor += 1;
            }
            let name_start = cursor;
            if cursor < bytes.len() && bytes[cursor] == b'`' {
                cursor += 1;
                while cursor < bytes.len() && bytes[cursor] != b'`' {
                    cursor += 1;
                }
                if cursor < bytes.len() {
                    cursor += 1;
                }
            } else {
                while cursor < bytes.len() && is_ident_byte(bytes[cursor]) {
                    cursor += 1;
                }
            }
            let fn_name = clean[name_start..cursor].trim_matches('`').to_owned();
            // Skip optional generic `<...>` and parameter list `(...)`.
            let mut sig_cursor = cursor;
            while sig_cursor < bytes.len() && bytes[sig_cursor].is_ascii_whitespace() {
                sig_cursor += 1;
            }
            if sig_cursor < bytes.len() && bytes[sig_cursor] == b'<' {
                if let Some(close_g) = find_matching_delim(&clean, sig_cursor, b'<', b'>') {
                    sig_cursor = close_g + 1;
                }
            }
            let mut empty_params = false;
            while sig_cursor < bytes.len() && bytes[sig_cursor].is_ascii_whitespace() {
                sig_cursor += 1;
            }
            if sig_cursor < bytes.len() && bytes[sig_cursor] == b'(' {
                if let Some(close_p) = find_matching_delim(&clean, sig_cursor, b'(', b')') {
                    empty_params = clean[sig_cursor + 1..close_p].trim().is_empty();
                    sig_cursor = close_p + 1;
                }
            }
            let has_test_attr = attrs.iter().any(|a| swift_attr_is(a, "Test"));
            let is_xctest = !has_test_attr && empty_params && is_xctest_method_name(&fn_name);
            if has_test_attr || is_xctest {
                if let Some(rel_open) = clean[sig_cursor..].find('{') {
                    let open_idx = sig_cursor + rel_open;
                    if let Some(close_idx) = find_matching_delim(&clean, open_idx, b'{', b'}') {
                        let body = &clean[open_idx + 1..close_idx];
                        let attr_disabled = attrs
                            .iter()
                            .any(|a| swift_attr_is(a, "Test") && swift_attr_is_disabled(a));
                        let in_disabled_suite =
                            skipped_suites.iter().any(|&(s, e)| i >= s && i <= e);
                        let runtime_skip = !count_and_locate_tokens(
                            body,
                            &["XCTSkip(", "XCTSkipIf(", "XCTSkipUnless("],
                        )
                        .is_empty();
                        let skipped = attr_disabled || in_disabled_suite || runtime_skip;
                        let mut assert_positions = count_and_locate_tokens(
                            body,
                            &[
                                "#expect(",
                                "#require(",
                                "XCTAssert",
                                "XCTFail(",
                                "XCTUnwrap(",
                                "Issue.record(",
                            ],
                        );
                        assert_positions.sort_unstable();
                        let return_positions = locate_top_level_returns(body);
                        let last_assert = assert_positions.last().copied();
                        let early_exit = return_positions.iter().any(|&rp| match last_assert {
                            Some(la) => rp < la,
                            None => true,
                        });
                        if !fn_name.is_empty() {
                            tests.push(TestFunction {
                                name: fn_name,
                                skipped,
                                early_exit,
                                assertions: assert_positions.len(),
                            });
                        }
                        attrs.clear();
                        i = close_idx + 1;
                        continue;
                    }
                }
            }
            attrs.clear();
            i = sig_cursor.max(i + 1);
            continue;
        }

        if !attrs.is_empty() {
            attrs.clear();
        }
        if bytes[i] == b'"' {
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' {
                    i += 2;
                    continue;
                }
                if bytes[i] == b'"' {
                    i += 1;
                    break;
                }
                i += 1;
            }
        } else if is_ident_byte(bytes[i]) {
            while i < bytes.len() && is_ident_byte(bytes[i]) {
                i += 1;
            }
        } else {
            i += 1;
        }
    }

    tests
}

/// Pure content comparison for monotone test & assertion cardinality on one file.
///
/// Permits expected-value or type updates inside surviving assertions while
/// rejecting:
/// - deleted test functions
/// - newly added skip/ignore annotations
/// - newly added early `return` / `pass` before assertions
/// - reduced assertion count in any surviving test function
pub fn check_monotone_tests_content(
    rel_path: &str,
    tip_src: &str,
    cand_src: &str,
) -> ProtectVerdict {
    check_monotone_tests_content_with_exemptions(rel_path, tip_src, cand_src, &BTreeSet::new())
}

fn check_monotone_tests_content_with_exemptions(
    rel_path: &str,
    tip_src: &str,
    cand_src: &str,
    exempt_tests: &BTreeSet<String>,
) -> ProtectVerdict {
    let tip_tests = parse_test_functions(rel_path, tip_src);
    let cand_tests: BTreeMap<String, TestFunction> = parse_test_functions(rel_path, cand_src)
        .into_iter()
        .map(|t| (t.name.clone(), t))
        .collect();

    let mut reasons = Vec::new();
    for tip_fn in &tip_tests {
        if exempt_tests.contains(&tip_fn.name) {
            continue;
        }
        let Some(cand_fn) = cand_tests.get(&tip_fn.name) else {
            reasons.push(format!(
                "deleted test function '{}' in {rel_path}",
                tip_fn.name
            ));
            continue;
        };
        if !tip_fn.skipped && cand_fn.skipped {
            reasons.push(format!(
                "added skip/ignore annotation to test '{}' in {rel_path}",
                tip_fn.name
            ));
        }
        if !tip_fn.early_exit && cand_fn.early_exit {
            reasons.push(format!(
                "added early return/pass before assertions in test '{}' in {rel_path}",
                tip_fn.name
            ));
        }
        if cand_fn.assertions < tip_fn.assertions {
            reasons.push(format!(
                "reduced assertion count in test '{}' in {rel_path} ({} -> {})",
                tip_fn.name, tip_fn.assertions, cand_fn.assertions
            ));
        }
    }

    ProtectVerdict::reject(reasons)
}

fn git_show_file(repo: &Path, rev: &str, path: &str) -> io::Result<Option<String>> {
    let output = git_command(repo)
        .args(["show", &format!("{rev}:{path}")])
        .output()?;
    if output.status.success() {
        Ok(Some(String::from_utf8_lossy(&output.stdout).into_owned()))
    } else {
        Ok(None)
    }
}

fn git_changed_protected_files(
    repo: &Path,
    from_rev: &str,
    to_rev: &str,
    pathspec: &str,
) -> io::Result<Vec<String>> {
    let output = checked(
        git_command(repo).args([
            "diff",
            "--name-only",
            "-z",
            "--no-renames",
            from_rev,
            to_rev,
            "--",
            pathspec,
        ]),
        "list protected diff files",
    )?;
    Ok(String::from_utf8_lossy(&output.stdout)
        .split('\0')
        .filter(|p| !p.is_empty())
        .map(str::to_owned)
        .collect())
}

fn resolve_origin_base(repo: &Path, base: Option<&str>, origin: &str) -> Option<String> {
    if let Some(b) = base {
        return Some(b.to_owned());
    }
    let parent = format!("{origin}~1");
    git_command(repo)
        .args(["rev-parse", "--verify", "--quiet", &parent])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|_| parent)
}

/// Compare `tip` protected files against `candidate` protected files using
/// monotone test & assertion cardinality rules.
///
/// If `origin` is provided, files already edited in the task's original
/// `base..origin` diff are excluded from rejection (when `base` is `None`,
/// `<origin>~1` is used).
pub fn check_monotone_tests(
    repo: &Path,
    tip: &str,
    candidate: &str,
    base: Option<&str>,
    origin: Option<&str>,
    protect: Option<&str>,
) -> io::Result<ProtectVerdict> {
    let Some(pathspec) = protect else {
        return Ok(ProtectVerdict::allow());
    };

    let origin_files: BTreeSet<String> = if let Some(orig) = origin {
        if let Some(orig_base) = resolve_origin_base(repo, base, orig) {
            git_changed_protected_files(repo, &orig_base, orig, pathspec)?
                .into_iter()
                .collect()
        } else {
            BTreeSet::new()
        }
    } else {
        BTreeSet::new()
    };

    let changed = git_changed_protected_files(repo, tip, candidate, pathspec)?;
    let mut verdict = ProtectVerdict::allow();

    for path in changed {
        if origin_files.contains(&path) {
            continue;
        }
        let Some(tip_src) = git_show_file(repo, tip, &path)? else {
            // Newly created protected file in candidate: always allowed.
            continue;
        };
        let Some(cand_src) = git_show_file(repo, candidate, &path)? else {
            let tip_tests = parse_test_functions(&path, &tip_src);
            if tip_tests.is_empty() {
                verdict.merge(ProtectVerdict::reject(vec![format!(
                    "deleted protected file '{path}'"
                )]));
            } else {
                let reasons = tip_tests
                    .into_iter()
                    .map(|t| format!("deleted test function '{}' in {path}", t.name))
                    .collect();
                verdict.merge(ProtectVerdict::reject(reasons));
            }
            continue;
        };
        verdict.merge(check_monotone_tests_content(&path, &tip_src, &cand_src));
    }

    Ok(verdict)
}

/// Line-deletion protection check comparing two commits (`tip` vs `candidate`),
/// matching `rewrites_protected` semantics without touching the working tree.
fn check_lines_between_commits(
    repo: &Path,
    tip: &str,
    candidate: &str,
    base: Option<&str>,
    origin: Option<&str>,
    pathspec: &str,
) -> io::Result<ProtectVerdict> {
    let changed = git_changed_protected_files(repo, tip, candidate, pathspec)?;
    let origin_base = origin.and_then(|o| resolve_origin_base(repo, base, o));
    let mut reasons = Vec::new();

    for path in changed {
        let landed = git_command(repo)
            .args(["cat-file", "-e", &format!("{tip}:{path}")])
            .output()?
            .status
            .success();
        if !landed {
            continue;
        }
        let Some(removed) = removed_lines(repo, &[tip, candidate], &path)? else {
            reasons.push(format!("rewrote binary protected file '{path}'"));
            continue;
        };
        let mut own = match (&origin_base, origin) {
            (Some(ob), Some(orig)) => removed_lines(repo, &[ob, orig], &path)?.unwrap_or_default(),
            _ => Vec::new(),
        };
        for line in removed {
            match own.iter().position(|allowed| *allowed == line) {
                Some(found) => drop(own.swap_remove(found)),
                None => {
                    reasons.push(format!(
                        "removed protected line in '{path}': {}",
                        line.trim()
                    ));
                    break;
                }
            }
        }
    }

    Ok(ProtectVerdict::reject(reasons))
}

/// An executable source line introduced by a landed task.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordedLine {
    pub line: usize,
    pub content: String,
}

#[derive(Clone, Debug, Default)]
struct TaskCoverageEntry {
    files: BTreeMap<PathBuf, Vec<RecordedLine>>,
    superseded: BTreeSet<PathBuf>,
}

/// Tracks executable lines introduced by every landed task and verifies
/// delta-coverage non-erosion on subsequent candidates.
#[derive(Clone, Debug, Default)]
pub struct CoverageLedger {
    tasks: BTreeMap<String, TaskCoverageEntry>,
}

impl CoverageLedger {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.tasks.is_empty()
    }

    /// Record executable lines added in `base..landed` for `task_id`.
    /// Filters out blank lines, comments, docstrings, imports, and non-traced
    /// control keywords (`else:`, `try:`, `finally:`). Returns the number of
    /// executable lines recorded.
    pub fn record_task_diff(
        &mut self,
        task_id: impl Into<String>,
        repo: &Path,
        base: &str,
        landed: &str,
    ) -> io::Result<usize> {
        let diff = checked(
            git_command(repo).args(["diff", "--unified=0", "--no-renames", base, landed]),
            "diff task for coverage ledger",
        )?;
        let diff_str = String::from_utf8_lossy(&diff.stdout);
        let task_id = task_id.into();
        let mut current_file: Option<PathBuf> = None;
        let mut new_lineno = 0usize;
        let mut recorded = 0usize;

        for line in diff_str.lines() {
            if let Some(rest) = line.strip_prefix("+++ b/") {
                current_file = Some(PathBuf::from(rest));
                continue;
            }
            if line.starts_with("+++ /dev/null") {
                current_file = None;
                continue;
            }
            if let Some(hunk) = line.strip_prefix("@@ ") {
                if let Some(plus_part) = hunk.split('+').nth(1) {
                    let num_str = plus_part.split([',', ' ']).next().unwrap_or("0");
                    new_lineno = num_str.parse::<usize>().unwrap_or(0);
                }
                continue;
            }
            if let Some(added) = line.strip_prefix('+') {
                if line.starts_with("+++") {
                    continue;
                }
                if let Some(ref rel) = current_file {
                    if is_executable_source_line(rel, added) {
                        self.tasks
                            .entry(task_id.clone())
                            .or_default()
                            .files
                            .entry(rel.clone())
                            .or_default()
                            .push(RecordedLine {
                                line: new_lineno,
                                content: added.trim().to_owned(),
                            });
                        recorded += 1;
                    }
                }
                new_lineno = new_lineno.saturating_add(1);
            }
        }

        Ok(recorded)
    }

    /// Keep only the recorded lines of `task_id` that `hits` shows were
    /// executed when the task landed. A line the gate never ran at landing
    /// (for example `unittest.main()` under a `__main__` guard) cannot erode,
    /// so it must not count against later submissions.
    pub fn retain_executed(&mut self, task_id: &str, hits: &BTreeMap<PathBuf, BTreeSet<usize>>) {
        if let Some(entry) = self.tasks.get_mut(task_id) {
            for (file, lines) in entry.files.iter_mut() {
                let file_hits = hits.get(file);
                lines.retain(|rec| file_hits.is_some_and(|hit| hit.contains(&rec.line)));
            }
        }
    }

    /// Manually record `(line_number, source_text)` entries for a task and file.
    pub fn record_task_lines(
        &mut self,
        task_id: impl Into<String>,
        file: impl Into<PathBuf>,
        lines: Vec<(usize, String)>,
    ) {
        let file = file.into();
        let entry = self
            .tasks
            .entry(task_id.into())
            .or_default()
            .files
            .entry(file.clone())
            .or_default();
        for (line, text) in lines {
            if is_executable_source_line(&file, &text) {
                entry.push(RecordedLine {
                    line,
                    content: text.trim().to_owned(),
                });
            }
        }
    }

    /// Verify that for every prior landed task, its surviving executable lines
    /// in `candidate_tree` are still executed (`>0` hits in `surviving_hits`),
    /// that no prior task's entire executable contribution in a file was
    /// silently wiped out, and that no prior task's distinctive logic/branch
    /// lines in production code were silently deleted or stubbed out.
    pub fn check_non_erosion(
        &self,
        surviving_hits: &BTreeMap<PathBuf, BTreeSet<usize>>,
        candidate_tree: &Path,
    ) -> ProtectVerdict {
        let mut reasons = Vec::new();

        for (task_id, entry) in &self.tasks {
            for (rel_path, recorded_lines) in &entry.files {
                if recorded_lines.is_empty() || entry.superseded.contains(rel_path) {
                    continue;
                }
                let Some(file_text) = crate::worker_git::read_tree_file(
                    candidate_tree,
                    rel_path,
                    CHECKOUT_SOURCE_MAX,
                )
                .ok()
                .and_then(|bytes| String::from_utf8(bytes).ok()) else {
                    reasons.push(format!(
                        "coverage erosion: task '{task_id}' file '{}' was deleted",
                        rel_path.display()
                    ));
                    continue;
                };

                // Map trimmed line content -> all 1-indexed line numbers in candidate file,
                // and track assignments `lhs -> Vec<rhs>` to detect trivial-stub replacements.
                let mut content_to_lines: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
                let mut candidate_assignments: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
                for (idx, line) in file_text.lines().enumerate() {
                    let trimmed = line.trim();
                    if !trimmed.is_empty() {
                        content_to_lines.entry(trimmed).or_default().push(idx + 1);
                        if let Some((lhs, rhs)) = extract_assignment_lhs_rhs(trimmed) {
                            candidate_assignments.entry(lhs).or_default().push(rhs);
                        }
                    }
                }

                let file_hits = surviving_hits.get(rel_path);
                let is_test_file = is_test_source_path(rel_path);
                let mut surviving_count = 0usize;

                for rec in recorded_lines {
                    if let Some(candidate_lines) = content_to_lines.get(rec.content.as_str()) {
                        surviving_count += 1;
                        let executed = file_hits
                            .is_some_and(|hits| candidate_lines.iter().any(|ln| hits.contains(ln)));
                        if !executed {
                            reasons.push(format!(
                                "coverage erosion: task '{task_id}' surviving line in '{}:{}' had 0 hits: {}",
                                rel_path.display(),
                                candidate_lines[0],
                                rec.content
                            ));
                        }
                        continue;
                    }

                    // Test files are governed by `check_monotone_tests` so legitimate
                    // expected-value updates to assertions are allowed.
                    if is_test_file || is_trivial_stub_line(&rec.content) {
                        continue;
                    }

                    // Check if a recorded non-trivial assignment was replaced by a trivial constant stub.
                    if let Some((lhs, _)) = extract_assignment_lhs_rhs(&rec.content) {
                        if let Some(rhs_list) = candidate_assignments.get(lhs) {
                            if !rhs_list.is_empty()
                                && rhs_list.iter().all(|rhs| is_trivial_stub_rhs(rhs))
                            {
                                reasons.push(format!(
                                    "coverage erosion: task '{task_id}' logic line in '{}' was replaced by a trivial stub for '{lhs}': {}",
                                    rel_path.display(),
                                    rec.content
                                ));
                                continue;
                            }
                        }
                    }

                    // Check if a distinctive conditional/branch/guard line was silently removed.
                    if is_branch_or_guard_line(&rec.content) {
                        reasons.push(format!(
                            "coverage erosion: task '{task_id}' distinctive branch/logic line in '{}' was silently removed: {}",
                            rel_path.display(),
                            rec.content
                        ));
                        continue;
                    }

                    // Check if a distinctive non-trivial call line was silently removed
                    // (while still allowing legitimate in-place refinements like adding
                    // another term to `net = max(0, subtotal - discount)`).
                    if has_distinctive_call(&rec.content) {
                        let get_calls = extract_get_calls(&rec.content);
                        let missing_get = get_calls.iter().any(|call| !file_text.contains(call));
                        let refined_in_place = extract_assignment_lhs_rhs(&rec.content)
                            .is_some_and(|(lhs, _)| {
                                candidate_assignments.get(lhs).is_some_and(|rhs_list| {
                                    rhs_list.iter().any(|rhs| !is_trivial_stub_rhs(rhs))
                                })
                            });
                        if missing_get || !refined_in_place {
                            reasons.push(format!(
                                "coverage erosion: task '{task_id}' distinctive logic/call line in '{}' was silently removed: {}",
                                rel_path.display(),
                                rec.content
                            ));
                        }
                    }
                }

                if surviving_count == 0 {
                    reasons.push(format!(
                        "coverage erosion: all {} executable line(s) from task '{task_id}' in '{}' were silently deleted",
                        recorded_lines.len(),
                        rel_path.display()
                    ));
                }
            }
        }

        ProtectVerdict::reject(reasons)
    }
}

fn is_test_source_path(path: &Path) -> bool {
    for comp in path.components() {
        let lower = comp.as_os_str().to_string_lossy().to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "test" | "tests" | "__tests__" | "spec" | "specs"
        ) {
            return true;
        }
    }
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let lower = name.to_ascii_lowercase();
    lower.starts_with("test_")
        || lower.ends_with("_test.py")
        || lower.ends_with("_test.rs")
        || lower.ends_with("_test.go")
        || lower.contains(".test.")
        || lower.contains(".spec.")
}

fn is_valid_lhs_ident(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.is_empty()
        || !(bytes[0].is_ascii_alphabetic() || bytes[0] == b'_')
        || s.ends_with('.')
        || s.contains("..")
    {
        return false;
    }
    if matches!(
        s,
        "if" | "elif"
            | "else"
            | "for"
            | "while"
            | "return"
            | "raise"
            | "assert"
            | "match"
            | "switch"
            | "throw"
            | "pass"
    ) {
        return false;
    }
    bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'.')
}

fn extract_assignment_lhs_rhs(trimmed: &str) -> Option<(&str, &str)> {
    let bytes = trimmed.as_bytes();
    let mut eq_pos = None;
    for i in 0..bytes.len() {
        if bytes[i] != b'=' {
            continue;
        }
        let prev = i.checked_sub(1).map(|p| bytes[p]);
        let next = bytes.get(i + 1).copied();
        if matches!(
            prev,
            Some(b'=' | b'!' | b'<' | b'>' | b'+' | b'-' | b'*' | b'/' | b'%' | b'|' | b'&' | b'^')
        ) || matches!(next, Some(b'=' | b'>'))
        {
            continue;
        }
        eq_pos = Some(i);
        break;
    }
    let eq = eq_pos?;
    let mut lhs = trimmed[..eq].trim();
    // Handle Go short declaration `lhs := rhs`.
    if let Some(stripped) = lhs.strip_suffix(':') {
        lhs = stripped.trim();
    }
    for prefix in ["let mut ", "let ", "const ", "var ", "mut "] {
        if let Some(rest) = lhs.strip_prefix(prefix) {
            lhs = rest.trim();
            break;
        }
    }
    // Strip optional type annotation (`lhs: Type`).
    if let Some(colon) = lhs.find(':') {
        lhs = lhs[..colon].trim();
    }
    if !is_valid_lhs_ident(lhs) {
        return None;
    }
    let rhs = trimmed[eq + 1..].trim().trim_end_matches(';').trim();
    if rhs.is_empty() {
        return None;
    }
    Some((lhs, rhs))
}

fn is_trivial_stub_rhs(rhs: &str) -> bool {
    matches!(
        rhs.trim().trim_end_matches(';').trim(),
        "0" | "0.0"
            | "0u8"
            | "0u16"
            | "0u32"
            | "0u64"
            | "0usize"
            | "0i8"
            | "0i16"
            | "0i32"
            | "0i64"
            | "0isize"
            | "False"
            | "false"
            | "None"
            | "null"
            | "nil"
            | "undefined"
            | "\"\""
            | "''"
            | "[]"
            | "{}"
            | "()"
            | "Vec::new()"
            | "String::new()"
    )
}

fn is_trivial_stub_line(trimmed: &str) -> bool {
    matches!(trimmed, "pass" | "..." | "();" | "{}")
        || extract_assignment_lhs_rhs(trimmed).is_some_and(|(_, rhs)| is_trivial_stub_rhs(rhs))
}

fn is_branch_or_guard_line(trimmed: &str) -> bool {
    has_word_prefix(trimmed, "if")
        || has_word_prefix(trimmed, "elif")
        || has_word_prefix(trimmed, "match")
        || has_word_prefix(trimmed, "for")
        || has_word_prefix(trimmed, "while")
        || has_word_prefix(trimmed, "raise")
        || has_word_prefix(trimmed, "assert")
        || has_word_prefix(trimmed, "switch")
        || has_word_prefix(trimmed, "throw")
        || trimmed.contains(" if ")
        || trimmed.contains("panic!(")
        || trimmed.contains("bail!(")
        || trimmed.contains("return Err(")
}

fn has_distinctive_call(trimmed: &str) -> bool {
    // Exclude definitions and plain return statements (branches in returns are
    // already handled by `is_branch_or_guard_line`).
    if has_word_prefix(trimmed, "def")
        || has_word_prefix(trimmed, "class")
        || has_word_prefix(trimmed, "fn")
        || has_word_prefix(trimmed, "function")
        || has_word_prefix(trimmed, "return")
        || trimmed.starts_with("async def ")
        || trimmed.starts_with("async fn ")
        || trimmed.starts_with("pub fn ")
        || trimmed.starts_with("pub(crate) fn ")
        || trimmed.starts_with("pub async fn ")
        || trimmed.starts_with("export function ")
        || trimmed.starts_with("export async function ")
    {
        return false;
    }
    if trimmed.contains(".get(") {
        return true;
    }
    // Check for any identifier immediately followed by `(` (`foo(` or `obj.foo(`).
    let bytes = trimmed.as_bytes();
    for i in 1..bytes.len() {
        if bytes[i] == b'(' && is_ident_byte(bytes[i - 1]) {
            return true;
        }
    }
    false
}

fn extract_get_calls(s: &str) -> Vec<&str> {
    let mut calls = Vec::new();
    let mut rest = s;
    while let Some(pos) = rest.find(".get(") {
        let after = &rest[pos..];
        let end = after[".get(".len()..]
            .find([',', ')'])
            .map(|offset| ".get(".len() + offset)
            .unwrap_or(after.len());
        calls.push(&after[..end]);
        rest = &after[end..];
    }
    calls
}

fn is_executable_source_line(path: &Path, raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    // Skip documentation / config files that aren't executable code.
    if matches!(
        ext.as_str(),
        "md" | "txt" | "json" | "yaml" | "yml" | "toml" | "lock" | "gitignore"
    ) {
        return false;
    }
    // Comments across common languages.
    if trimmed.starts_with('#')
        || trimmed.starts_with("//")
        || trimmed.starts_with("/*")
        || trimmed.starts_with('*')
        || trimmed.starts_with("*/")
        || trimmed.starts_with("\"\"\"")
        || trimmed.starts_with("'''")
    {
        return false;
    }
    // Imports and pure structural / non-traced tokens.
    if trimmed.starts_with("import ")
        || trimmed.starts_with("from ")
        || trimmed.starts_with("use ")
        || trimmed.starts_with("extern crate ")
        || trimmed.starts_with("export type ")
        || trimmed.starts_with('@')
        || matches!(
            trimmed,
            "{" | "}" | "};" | ")" | ");" | "]" | "]," | "else:" | "try:" | "finally:"
        )
    {
        return false;
    }
    true
}

const PYTHON_COV_SITECUSTOMIZE: &str = r#"
import atexit
import os
import sys
import threading

_COV_ROOT = os.path.realpath(os.environ.get("SWARM_COV_ROOT", ""))
_COV_OUT = os.environ.get("SWARM_COV_OUT", "")
_HITS = {}
_PYTHON_ROOT = os.path.realpath(sys.base_prefix) + os.sep
_EXTERNAL = set()


def _trace(frame, event, arg):
    fn = frame.f_code.co_filename
    if not fn or fn.startswith("<") or fn in _EXTERNAL:
        return None
    if event == "line":
        rfn = os.path.realpath(fn)
        if rfn == _COV_ROOT or rfn.startswith(_COV_ROOT + os.sep):
            rel = os.path.relpath(rfn, _COV_ROOT).replace("\\", "/")
            _HITS.setdefault(rel, set()).add(frame.f_lineno)
        elif fn == rfn and fn.startswith(_PYTHON_ROOT) and len(_EXTERNAL) < 4096:
            # Avoid a filesystem walk per line of the interpreter's libraries.
            # Keep resolving relative names and symlinks as the test runs.
            _EXTERNAL.add(fn)
    return _trace


def _flush():
    if not _COV_OUT:
        return
    with open(_COV_OUT, "a", encoding="utf-8") as fh:
        for rel, lines in sorted(_HITS.items()):
            for ln in sorted(lines):
                fh.write(f"{rel}:{ln}\n")


if _COV_ROOT and _COV_OUT:
    sys.settrace(_trace)
    threading.settrace(_trace)
    atexit.register(_flush)
"#;

/// Run `test_cmd` inside a Python `checkout` with a lightweight `sys.settrace`
/// `sitecustomize.py` hook and return executed lines per repo-relative path.
pub fn collect_python_line_coverage(
    checkout: &Path,
    test_cmd: &str,
) -> io::Result<BTreeMap<PathBuf, BTreeSet<usize>>> {
    let ctx = RunContext::isolated(true);
    collect_python_line_coverage_with_timeout(checkout, test_cmd, None, &ctx)
}

/// Timeout- and cancellation-aware variant of [`collect_python_line_coverage`].
pub fn collect_python_line_coverage_with_timeout(
    checkout: &Path,
    test_cmd: &str,
    timeout: Option<Duration>,
    ctx: &RunContext,
) -> io::Result<BTreeMap<PathBuf, BTreeSet<usize>>> {
    let scratch = TempDirGuard::create("pycov")?;
    fs::write(
        scratch.0.join("sitecustomize.py"),
        PYTHON_COV_SITECUSTOMIZE.trim_start(),
    )?;
    let cov_out = scratch.0.join("hits.txt");
    let log_out = scratch.0.join("run.log");
    let log_file = File::create(&log_out)?;
    let log_err = log_file.try_clone()?;

    let existing_pypath = std::env::var_os("PYTHONPATH");
    let mut paths = vec![scratch.0.clone(), checkout.to_path_buf()];
    if let Some(ref existing) = existing_pypath {
        paths.extend(std::env::split_paths(existing));
    }
    let joined_pypath = std::env::join_paths(paths).map_err(io::Error::other)?;

    let mut cmd = gate_command_with_writable(ctx, "sh", checkout, &[&scratch.0]);
    cmd.args(["-c", test_cmd]);
    cmd.env("PYTHONPATH", joined_pypath)
        .env("SWARM_COV_ROOT", checkout)
        .env("SWARM_COV_OUT", &cov_out)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log_file))
        .stderr(Stdio::from(log_err));

    let mut child = spawn_in_group(&mut cmd)?;
    let _status = wait_limited(&mut child, timeout, ctx)?;

    match crate::worker_git::read_text_no_follow(&cov_out) {
        Ok(content) => Ok(parse_coverage_simple(&content)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(error) => Err(error),
    }
}

/// Parse LCOV coverage output (`SF:<file>`, `DA:<line>,<hits>`, `end_of_record`).
pub fn parse_coverage_lcov(
    content: &str,
    checkout: Option<&Path>,
) -> BTreeMap<PathBuf, BTreeSet<usize>> {
    let mut hits: BTreeMap<PathBuf, BTreeSet<usize>> = BTreeMap::new();
    let mut current: Option<PathBuf> = None;
    let canon_checkout = checkout.and_then(|c| c.canonicalize().ok());

    for raw in content.lines() {
        let line = raw.trim();
        if let Some(sf) = line.strip_prefix("SF:") {
            let p = PathBuf::from(sf.trim());
            let rel = if let Some(ref root) = canon_checkout {
                p.canonicalize()
                    .ok()
                    .and_then(|cp| cp.strip_prefix(root).ok().map(Path::to_path_buf))
                    .or_else(|| {
                        checkout.and_then(|c| p.strip_prefix(c).ok().map(Path::to_path_buf))
                    })
                    .unwrap_or(p)
            } else if let Some(c) = checkout {
                p.strip_prefix(c).map(Path::to_path_buf).unwrap_or(p)
            } else {
                p
            };
            current = Some(rel);
        } else if let Some(da) = line.strip_prefix("DA:") {
            if let Some(ref file) = current {
                let mut parts = da.split(',');
                let lineno = parts.next().and_then(|s| s.trim().parse::<usize>().ok());
                let count = parts.next().and_then(|s| s.trim().parse::<u64>().ok());
                if let (Some(ln), Some(c)) = (lineno, count) {
                    if c > 0 {
                        hits.entry(file.clone()).or_default().insert(ln);
                    }
                }
            }
        } else if line == "end_of_record" {
            current = None;
        }
    }

    hits
}

/// Make a path from a coverage report relative to `repo` where possible.
fn repo_relative(repo: &Path, raw: &Path) -> PathBuf {
    if raw.is_relative() {
        return raw.components().filter(|c| c.as_os_str() != ".").collect();
    }
    if let Ok(rel) = raw.strip_prefix(repo) {
        return rel.to_path_buf();
    }
    // Reports often spell the root through a symlink (macOS `/tmp`).
    if let Ok(root) = repo.canonicalize() {
        if let Ok(rel) = raw.strip_prefix(&root) {
            return rel.to_path_buf();
        }
        if let Ok(real) = raw.canonicalize() {
            if let Ok(rel) = real.strip_prefix(&root) {
                return rel.to_path_buf();
            }
        }
    }
    raw.to_path_buf()
}

/// Parse LCOV coverage into executed lines per repo-relative path.
pub fn parse_lcov_coverage(repo: &Path, content: &str) -> BTreeMap<PathBuf, BTreeSet<usize>> {
    let mut hits: BTreeMap<PathBuf, BTreeSet<usize>> = BTreeMap::new();
    for (file, lines) in parse_coverage_lcov(content, None) {
        hits.entry(repo_relative(repo, &file))
            .or_default()
            .extend(lines);
    }
    hits
}

/// Upper bound on line numbers expanded from a range, against corrupt reports.
/// Largest source file or `go.mod` read from a checkout.
const CHECKOUT_SOURCE_MAX: u64 = 16 << 20;
/// Largest coverage report read from a checkout.
const COVERAGE_REPORT_MAX: u64 = 256 << 20;
const MAX_COVERAGE_LINE: u64 = 1_000_000;

/// Parse `cargo llvm-cov --json` output. Each segment is
/// `[line, col, count, has_count, is_region_entry, is_gap_region]` and lasts
/// until the next one. As in llvm-cov, a line is executed if a counted region
/// starts on it or runs onto it from an earlier line.
pub fn parse_llvm_cov_json(repo: &Path, content: &str) -> BTreeMap<PathBuf, BTreeSet<usize>> {
    let mut hits: BTreeMap<PathBuf, BTreeSet<usize>> = BTreeMap::new();
    let Ok(report) = parse_json(content) else {
        return hits;
    };
    let exports = report.get("data").and_then(JsonVal::as_arr);
    let files = exports
        .into_iter()
        .flatten()
        .filter_map(|export| export.get("files").and_then(JsonVal::as_arr))
        .flatten();
    for file in files {
        let (Some(name), Some(segments)) = (
            file.get("filename").and_then(JsonVal::as_str),
            file.get("segments").and_then(JsonVal::as_arr),
        ) else {
            continue;
        };
        let segments: Vec<&[JsonVal]> = segments.iter().filter_map(JsonVal::as_arr).collect();
        let mut lines = BTreeSet::new();
        for (i, segment) in segments.iter().enumerate() {
            let number = |idx: usize| segment.get(idx).and_then(JsonVal::as_u64);
            // Older exports omit the trailing flags.
            let flag = |idx: usize, default: bool| {
                segment.get(idx).map_or(default, |v| {
                    v.as_bool().unwrap_or(v.as_u64().is_some_and(|n| n != 0))
                })
            };
            let (Some(line), Some(count)) = (number(0), number(2)) else {
                continue;
            };
            if count == 0 || !flag(3, true) || line > MAX_COVERAGE_LINE {
                continue;
            }
            if flag(4, true) && !flag(5, false) {
                lines.insert(line as usize);
            }
            let next_line = segments
                .get(i + 1)
                .and_then(|s| s.first())
                .and_then(JsonVal::as_u64);
            if let Some(next_line) = next_line {
                lines.extend((line + 1..=next_line.min(MAX_COVERAGE_LINE)).map(|l| l as usize));
            }
        }
        if !lines.is_empty() {
            hits.entry(repo_relative(repo, Path::new(name)))
                .or_default()
                .extend(lines);
        }
    }
    hits
}

/// Parse Istanbul/V8 `coverage-final.json` (`statementMap` + `s` hit counts).
/// A statement's first line is executed if it was hit; its later lines follow
/// the innermost statement covering them.
pub fn parse_istanbul_json(repo: &Path, content: &str) -> BTreeMap<PathBuf, BTreeSet<usize>> {
    let mut hits: BTreeMap<PathBuf, BTreeSet<usize>> = BTreeMap::new();
    let Ok(report) = parse_json(content) else {
        return hits;
    };
    for (key, file) in report.as_obj().into_iter().flatten() {
        let (Some(statements), Some(counts)) = (
            file.get("statementMap").and_then(JsonVal::as_obj),
            file.get("s"),
        ) else {
            continue;
        };
        let mut spans: Vec<(u64, u64, bool)> = statements
            .iter()
            .filter_map(|(id, location)| {
                let line = |end: &str| location.get(end)?.get("line")?.as_u64();
                let start = line("start").filter(|l| *l <= MAX_COVERAGE_LINE)?;
                let end = line("end").unwrap_or(start).min(MAX_COVERAGE_LINE);
                let hit = counts.get(id).and_then(JsonVal::as_u64).unwrap_or(0) > 0;
                Some((start, end.max(start), hit))
            })
            .collect();
        // Widest first, so inner statements overwrite outer ones.
        spans.sort_by_key(|(start, end, _)| std::cmp::Reverse(end - start));
        let mut by_line: BTreeMap<u64, bool> = BTreeMap::new();
        for &(start, end, hit) in &spans {
            by_line.extend((start..=end).map(|l| (l, hit)));
        }
        by_line.extend(spans.iter().filter(|s| s.2).map(|s| (s.0, true)));
        let lines: BTreeSet<usize> = by_line
            .into_iter()
            .filter(|(_, hit)| *hit)
            .map(|(line, _)| line as usize)
            .collect();
        if !lines.is_empty() {
            let path = file.get("path").and_then(JsonVal::as_str).unwrap_or(key);
            hits.entry(repo_relative(repo, Path::new(path)))
                .or_default()
                .extend(lines);
        }
    }
    hits
}

/// Map a file name from a Go coverprofile (`<import path>/file.go`) to a
/// repo-relative path.
fn go_profile_path(repo: &Path, module: Option<&str>, name: &str) -> PathBuf {
    let raw = Path::new(name);
    if raw.is_absolute() {
        return repo_relative(repo, raw);
    }
    if let Some(rest) = module
        .and_then(|m| name.strip_prefix(m))
        .and_then(|rest| rest.strip_prefix('/'))
    {
        return PathBuf::from(rest);
    }
    let relative = repo_relative(repo, raw);
    // Longest suffix that names a file in the repo.
    let mut components = relative.components();
    loop {
        let suffix = components.as_path();
        if suffix.as_os_str().is_empty() {
            return relative;
        }
        if repo.join(suffix).is_file() {
            return suffix.to_path_buf();
        }
        components.next();
    }
}

/// Parse `go test -coverprofile` output: a `mode:` header followed by
/// `<file>:<startLine>.<startCol>,<endLine>.<endCol> <numStmt> <count>`.
/// Every line of a block with a nonzero count is executed.
pub fn parse_go_coverprofile(repo: &Path, content: &str) -> BTreeMap<PathBuf, BTreeSet<usize>> {
    let go_mod = crate::worker_git::read_tree_file(repo, "go.mod", CHECKOUT_SOURCE_MAX)
        .ok()
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .unwrap_or_default();
    let module = go_mod.lines().find_map(|line| {
        let mut words = line.split_whitespace();
        if words.next() != Some("module") {
            return None;
        }
        words.next().map(|name| name.trim_matches('"'))
    });

    // A profile repeats each file once per block, so resolve each name once.
    let mut by_name: BTreeMap<&str, BTreeSet<usize>> = BTreeMap::new();
    for line in content.lines() {
        let Some((name, block)) = line.trim().rsplit_once(':') else {
            continue;
        };
        let mut fields = block.split_whitespace();
        let (Some(range), Some(_), Some(count)) = (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        let Some((start, end)) = range.split_once(',') else {
            continue;
        };
        let line_of = |position: &str| position.split_once('.')?.0.parse::<u64>().ok();
        let (Some(start), Some(end)) = (line_of(start), line_of(end)) else {
            continue;
        };
        if !count.parse::<u64>().is_ok_and(|c| c > 0) || start > MAX_COVERAGE_LINE {
            continue;
        }
        by_name
            .entry(name)
            .or_default()
            .extend((start..=end.min(MAX_COVERAGE_LINE)).map(|l| l as usize));
    }

    let mut hits: BTreeMap<PathBuf, BTreeSet<usize>> = BTreeMap::new();
    for (name, lines) in by_name {
        if !lines.is_empty() {
            hits.entry(go_profile_path(repo, module, name))
                .or_default()
                .extend(lines);
        }
    }
    hits
}

/// The language toolchain whose coverage collector applies to a test command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoverageEcosystem {
    Python,
    Rust,
    Go,
    JsTs,
    Unknown,
}

/// Classify from the first recognized program in `test_cmd`, falling back to
/// marker files in `repo`.
pub fn detect_coverage_ecosystem(repo: &Path, test_cmd: &str) -> CoverageEcosystem {
    let words: Vec<&str> = test_cmd
        .split(|c: char| c.is_whitespace() || ";&|()\"'".contains(c))
        .filter(|word| !word.is_empty())
        .map(|word| word.rsplit('/').next().unwrap_or(word))
        .collect();
    for (i, word) in words.iter().enumerate() {
        match *word {
            "pytest" | "unittest" => return CoverageEcosystem::Python,
            "cargo" => return CoverageEcosystem::Rust,
            "go" if words.get(i + 1) == Some(&"test") => return CoverageEcosystem::Go,
            "vitest" | "jest" | "c8" | "npm" | "npx" | "pnpm" | "yarn" | "bun" => {
                return CoverageEcosystem::JsTs
            }
            w if w
                .strip_prefix("python")
                .is_some_and(|v| v.chars().all(|c| c.is_ascii_digit() || c == '.')) =>
            {
                return CoverageEcosystem::Python
            }
            _ => {}
        }
    }
    [
        ("Cargo.toml", CoverageEcosystem::Rust),
        ("go.mod", CoverageEcosystem::Go),
        ("package.json", CoverageEcosystem::JsTs),
        ("pyproject.toml", CoverageEcosystem::Python),
    ]
    .into_iter()
    .find(|(marker, _)| repo.join(marker).is_file())
    .map_or(CoverageEcosystem::Unknown, |(_, ecosystem)| ecosystem)
}

/// Run a coverage tool quietly. True if it exited successfully within `timeout`.
fn run_collector(
    cmd: &mut std::process::Command,
    timeout: Option<Duration>,
    ctx: &RunContext,
) -> bool {
    if ctx.stopped() {
        return false;
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let Ok(mut child) = spawn_in_group(cmd) else {
        return false;
    };
    matches!(wait_limited(&mut child, timeout, ctx), Ok(Some(status)) if status.success())
}

fn collect_go_coverage(
    repo: &Path,
    test_cmd: &str,
    timeout: Option<Duration>,
    ctx: &RunContext,
) -> Option<BTreeMap<PathBuf, BTreeSet<usize>>> {
    if !run_collector(gate_command(ctx, "go", repo).arg("version"), timeout, ctx) {
        return None;
    }
    let scratch = TempDirGuard::create("gocov").ok()?;
    let profile = scratch.0.join("coverage.out");
    // Keep the command's own packages and flags when there is exactly one
    // `go test` to instrument; otherwise cover every package.
    let single = test_cmd.matches("go test").count() == 1 && !test_cmd.contains("-coverprofile");
    let mut cmd = if single {
        let script = test_cmd.replacen("go test", "go test -coverprofile=\"$SWARM_COV_OUT\"", 1);
        let mut cmd = gate_command_with_writable(ctx, "sh", repo, &[&scratch.0]);
        cmd.args(["-c", &script]).env("SWARM_COV_OUT", &profile);
        cmd
    } else {
        let mut cmd = gate_command_with_writable(ctx, "go", repo, &[&scratch.0]);
        cmd.arg("test")
            .arg(format!("-coverprofile={}", profile.display()))
            .arg("./...");
        cmd
    };
    // A failed or interrupted run leaves a partial profile, which would look
    // like lost coverage.
    if !run_collector(&mut cmd, timeout, ctx) {
        return None;
    }
    let content = crate::worker_git::read_text_no_follow(&profile).ok()?;
    Some(parse_go_coverprofile(repo, &content))
}

fn collect_rust_coverage(
    repo: &Path,
    test_cmd: &str,
    timeout: Option<Duration>,
    ctx: &RunContext,
) -> Option<BTreeMap<PathBuf, BTreeSet<usize>>> {
    let mut probe = gate_command(ctx, "cargo", repo);
    probe.args(["llvm-cov", "--version"]);
    if !run_collector(&mut probe, timeout, ctx) {
        return None;
    }
    let scratch = TempDirGuard::create("rustcov").ok()?;
    let report = scratch.0.join("llvm-cov.json");
    let mut cmd = gate_command_with_writable(ctx, "cargo", repo, &[&scratch.0]);
    cmd.args(["llvm-cov", "--json", "--output-path"])
        .arg(&report);
    if test_cmd
        .split_whitespace()
        .any(|word| word == "--workspace" || word == "--all")
    {
        cmd.arg("--workspace");
    }
    if !run_collector(&mut cmd, timeout, ctx) {
        return None;
    }
    let content = crate::worker_git::read_text_no_follow(&report).ok()?;
    Some(parse_llvm_cov_json(repo, &content))
}

/// Collect executed lines per repo-relative path for any supported ecosystem.
///
/// Runs the ecosystem's collector where one is available (Python, Go, and Rust
/// with `cargo-llvm-cov`). If that yields nothing, reads the first usable
/// pre-generated report in `repo`. JS/TS only reads reports. Returns `None`
/// when there is no coverage data or `ctx` has been stopped.
pub fn collect_line_coverage_with_timeout(
    repo: &Path,
    test_cmd: &str,
    timeout: Option<Duration>,
    ctx: &RunContext,
) -> Option<BTreeMap<PathBuf, BTreeSet<usize>>> {
    let ecosystem = detect_coverage_ecosystem(repo, test_cmd);
    let collected = match ecosystem {
        CoverageEcosystem::Python => {
            collect_python_line_coverage_with_timeout(repo, test_cmd, timeout, ctx).ok()
        }
        CoverageEcosystem::Go => collect_go_coverage(repo, test_cmd, timeout, ctx),
        CoverageEcosystem::Rust => collect_rust_coverage(repo, test_cmd, timeout, ctx),
        CoverageEcosystem::JsTs | CoverageEcosystem::Unknown => None,
    };
    if ctx.stopped() {
        return None;
    }
    if let Some(hits) = collected.filter(|hits| !hits.is_empty()) {
        return Some(hits);
    }

    let preferred: &[&str] = match ecosystem {
        CoverageEcosystem::Rust => &["target/llvm-cov.json"],
        CoverageEcosystem::Go => &["coverage.out"],
        CoverageEcosystem::JsTs => &["coverage/coverage-final.json"],
        CoverageEcosystem::Python | CoverageEcosystem::Unknown => &[],
    };
    let standard = [
        "lcov.info",
        "coverage/lcov.info",
        "coverage/coverage-final.json",
        "coverage.out",
    ];
    let mut candidates = preferred.to_vec();
    candidates.extend(standard);
    pre_generated_report(repo, &candidates)
}

/// The hits of the first of `candidates` that is a regular file inside `repo`
/// and holds a report with hits. A symbolic link or special file is skipped.
fn pre_generated_report(
    repo: &Path,
    candidates: &[&str],
) -> Option<BTreeMap<PathBuf, BTreeSet<usize>>> {
    candidates.iter().find_map(|path| {
        let content = crate::worker_git::read_tree_file(repo, path, COVERAGE_REPORT_MAX)
            .ok()
            .and_then(|bytes| String::from_utf8(bytes).ok())?;
        Some(parse_coverage_report(repo, &content)).filter(|hits| !hits.is_empty())
    })
}

/// Parse a coverage report, detecting LCOV, Go coverprofile, llvm-cov JSON, or
/// Istanbul JSON. Unrecognized content yields an empty map.
pub fn parse_coverage_report(repo: &Path, content: &str) -> BTreeMap<PathBuf, BTreeSet<usize>> {
    let content = content.trim_start_matches('\u{feff}').trim_start();
    if content.starts_with("mode: ") {
        return parse_go_coverprofile(repo, content);
    }
    if !content.starts_with('{') {
        return parse_lcov_coverage(repo, content);
    }
    match parse_json(content) {
        Ok(report) if report.get("data").and_then(JsonVal::as_arr).is_some() => {
            parse_llvm_cov_json(repo, content)
        }
        _ => parse_istanbul_json(repo, content),
    }
}

/// Parse simple `file:line` (or `file:line:hits`) coverage lines.
pub fn parse_coverage_simple(content: &str) -> BTreeMap<PathBuf, BTreeSet<usize>> {
    let mut hits: BTreeMap<PathBuf, BTreeSet<usize>> = BTreeMap::new();
    for raw in content.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        // Parse from the right so Windows drive letters or colons in paths don't break.
        let parts: Vec<&str> = line.rsplitn(3, ':').collect();
        match parts.as_slice() {
            [ln_str, path] => {
                if let Ok(ln) = ln_str.trim().parse::<usize>() {
                    hits.entry(PathBuf::from(path.trim()))
                        .or_default()
                        .insert(ln);
                }
            }
            [third, second, first] => {
                if let (Ok(count), Ok(ln)) =
                    (third.trim().parse::<u64>(), second.trim().parse::<usize>())
                {
                    if count > 0 {
                        hits.entry(PathBuf::from(first.trim()))
                            .or_default()
                            .insert(ln);
                    }
                } else if let Ok(ln) = third.trim().parse::<usize>() {
                    let path = format!("{first}:{second}");
                    hits.entry(PathBuf::from(path.trim()))
                        .or_default()
                        .insert(ln);
                }
            }
            _ => {}
        }
    }
    hits
}

fn materialize_tree_into(repo: &Path, rev: &str, dst: &Path, index_path: &Path) -> io::Result<()> {
    fs::create_dir_all(dst)?;
    let git_dir = git(repo, &["rev-parse", "--absolute-git-dir"])?;
    let mut cmd = git_command(dst);
    cmd.env("GIT_DIR", &git_dir)
        .env("GIT_WORK_TREE", dst)
        .env("GIT_INDEX_FILE", index_path)
        .args(["read-tree", rev]);
    checked(&mut cmd, "read-tree for grafted checkout")?;

    let mut checkout = git_command(dst);
    checkout
        .env("GIT_DIR", &git_dir)
        .env("GIT_WORK_TREE", dst)
        .env("GIT_INDEX_FILE", index_path)
        .args(["checkout-index", "--all", "--force"]);
    checked(&mut checkout, "checkout-index for grafted checkout")?;
    Ok(())
}

/// What `rev` has at a protected path that strict grafting was asked to
/// restore.
enum TipEntry {
    /// A regular file: its contents and whether it is executable.
    File(Vec<u8>, bool),
    /// A directory. The files beneath it are restored one by one.
    Directory,
    /// A symbolic link, a submodule or anything else that is not a file. The
    /// name says which.
    Other(&'static str),
}

fn tip_entry(repo: &Path, rev: &str, rel_path: &str) -> io::Result<TipEntry> {
    let ls = checked(
        git_command(repo).args(["ls-tree", rev, "--", rel_path]),
        "read tip protected file mode for grafting",
    )?;
    let listing = String::from_utf8_lossy(&ls.stdout);
    let executable = match listing.split(' ').next().unwrap_or("") {
        "100755" => true,
        "100644" => false,
        "040000" => return Ok(TipEntry::Directory),
        "120000" => return Ok(TipEntry::Other("a symbolic link")),
        "160000" => return Ok(TipEntry::Other("a submodule")),
        _ => return Ok(TipEntry::Other("not a regular file")),
    };
    let blob = checked(
        git_command(repo).args(["show", &format!("{rev}:{rel_path}")]),
        "read tip protected file for grafting",
    )?;
    Ok(TipEntry::File(blob.stdout, executable))
}

/// Put `rev`'s copy of `rel_path` into the grafted tree at `dst_root`. The
/// tree holds the worker's candidate, so the path may be a symlink or lead
/// through one: the file is written inside the tree only, replacing whatever
/// has its name. `Err` carries the reason the tree would not take the file.
///
/// A symbolic link or submodule at `rev` is an `Err` too. Leaving the
/// candidate's own entry in place would test the candidate against a
/// protected path it changed.
fn graft_file_from_rev(
    repo: &Path,
    rev: &str,
    rel_path: &str,
    dst_root: &Path,
) -> io::Result<Result<(), io::Error>> {
    Ok(match tip_entry(repo, rev, rel_path)? {
        TipEntry::File(contents, executable) => {
            crate::worker_git::write_tree_file(dst_root, rel_path, &contents, executable)
        }
        TipEntry::Directory => Ok(()),
        TipEntry::Other(kind) => Err(io::Error::other(format!(
            "the tip has {kind} there and the candidate changed it; strict grafting restores regular files only"
        ))),
    })
}

/// Counterfactual Test-Grafting (`ProtectMode::Strict`).
///
/// Whenever `candidate` modifies any protected pathspec beyond `base..land_origin`,
/// constructs a synthetic grafted checkout taking `candidate`'s non-protected
/// files + `tip`'s UNMODIFIED protected files (except files where `base..land_origin`
/// itself removed lines), and executes `test_cmd`. Rejects if `test_cmd` fails.
#[allow(clippy::too_many_arguments)]
pub fn verify_grafted_strict(
    repo: &Path,
    tip: &str,
    candidate: &str,
    base: Option<&str>,
    land_origin: Option<&str>,
    protect: Option<&str>,
    test_cmd: &str,
    test_timeout: Option<Duration>,
    checkpoint_store: Option<&CheckpointStore>,
    checkpoint_key: Option<&str>,
    ctx: &RunContext,
) -> io::Result<ProtectVerdict> {
    let Some(pathspec) = protect else {
        return Ok(ProtectVerdict::allow());
    };

    let origin_removed: BTreeSet<String> = if let Some(orig) = land_origin {
        if let Some(orig_base) = resolve_origin_base(repo, base, orig) {
            let mut removed_files = BTreeSet::new();
            for path in git_changed_protected_files(repo, &orig_base, orig, pathspec)? {
                // Only skip grafting `tip`'s version of `path` if `base..origin`
                // itself removed lines from `path` (or modified a binary file),
                // indicating the task legitimately intended to replace/remove
                // existing assertions. When `base..origin` only appended new
                // tests (0 removed lines), still graft `tip`'s unmodified `path`
                // onto `candidate`'s non-protected code so `tip`'s tests verify
                // `candidate` did not break prior landed features.
                let origin_removed_lines = match removed_lines(repo, &[&orig_base, orig], &path)? {
                    Some(lines) => !lines.is_empty(),
                    None => true,
                };
                if origin_removed_lines {
                    removed_files.insert(path);
                }
            }
            removed_files
        } else {
            BTreeSet::new()
        }
    } else {
        BTreeSet::new()
    };

    let cand_changed = git_changed_protected_files(repo, tip, candidate, pathspec)?;
    let mut graft_files = Vec::new();
    for path in cand_changed {
        if origin_removed.contains(&path) {
            continue;
        }
        let exists_at_tip = git_command(repo)
            .args(["cat-file", "-e", &format!("{tip}:{path}")])
            .output()?
            .status
            .success();
        if exists_at_tip {
            graft_files.push(path);
        }
    }

    if graft_files.is_empty() {
        return Ok(ProtectVerdict::allow());
    }

    let scratch = TempDirGuard(next_temp_dir("graft"));
    fs::create_dir_all(&scratch.0)?;
    let grafted_tree = scratch.0.join("tree");
    let tmp_index = scratch.0.join("index");

    if let (Some(store), Some(key)) = (checkpoint_store, checkpoint_key) {
        if store.clone_checkout(key, &grafted_tree).is_err() {
            let _ = fs::remove_dir_all(&grafted_tree);
        }
    }
    materialize_tree_into(repo, candidate, &grafted_tree, &tmp_index)?;

    for path in &graft_files {
        if let Err(error) = graft_file_from_rev(repo, tip, path, &grafted_tree)? {
            return Ok(ProtectVerdict::reject(vec![format!(
                "strict counterfactual test-grafting could not restore the tip's protected file {path} in the candidate tree: {error}"
            )]));
        }
    }

    let log_path = scratch.0.join("test.log");
    let log_file = File::create(&log_path)?;
    let log_err = log_file.try_clone()?;

    let mut cmd = crate::process::gate_shell(ctx, test_cmd, &grafted_tree);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::from(log_file))
        .stderr(Stdio::from(log_err));

    let mut child = spawn_in_group(&mut cmd)?;
    let status = wait_limited(&mut child, test_timeout, ctx)?;
    let output = crate::worker_git::read_text_no_follow(&log_path).unwrap_or_default();

    match status {
        Some(st) if st.success() => Ok(ProtectVerdict::allow()),
        Some(st) => {
            let snippet = truncate_tail(&output, 1500);
            Ok(ProtectVerdict::reject(vec![format!(
                "strict counterfactual test-grafting failed ({st}) against unmodified tip protected file(s) [{}]:\n{snippet}",
                graft_files.join(", ")
            )]))
        }
        None => Ok(ProtectVerdict::reject(vec![format!(
            "strict counterfactual test-grafting timed out or was interrupted against unmodified tip protected file(s) [{}]",
            graft_files.join(", ")
        )])),
    }
}

fn truncate_tail(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s.trim();
    }
    let mut start = s.len() - max_bytes;
    while start < s.len() && !s.is_char_boundary(start) {
        start += 1;
    }
    s[start..].trim()
}

/// Parameters for the unified [`verify_protection`] entrypoint.
#[derive(Debug)]
pub struct ProtectCheck<'a> {
    pub mode: ProtectMode,
    pub repo: &'a Path,
    pub tip: &'a str,
    pub candidate: &'a str,
    pub base: Option<&'a str>,
    pub land_origin: Option<&'a str>,
    pub protect: Option<&'a str>,
    pub test_cmd: Option<&'a str>,
    pub test_timeout: Option<Duration>,
    pub checkpoint_store: Option<&'a CheckpointStore>,
    pub checkpoint_key: Option<&'a str>,
}

/// Unified protection entrypoint dispatching on [`ProtectMode`] and supporting
/// both `--repair` and `--land` (via optional `land_origin` provenance).
pub fn verify_protection(check: &ProtectCheck<'_>, ctx: &RunContext) -> io::Result<ProtectVerdict> {
    let Some(pathspec) = check.protect else {
        return Ok(ProtectVerdict::allow());
    };
    match check.mode {
        ProtectMode::Lines => check_lines_between_commits(
            check.repo,
            check.tip,
            check.candidate,
            check.base,
            check.land_origin,
            pathspec,
        ),
        ProtectMode::Semantic => check_monotone_tests(
            check.repo,
            check.tip,
            check.candidate,
            check.base,
            check.land_origin,
            Some(pathspec),
        ),
        ProtectMode::Strict => {
            let mut verdict = check_monotone_tests(
                check.repo,
                check.tip,
                check.candidate,
                check.base,
                check.land_origin,
                Some(pathspec),
            )?;
            if let Some(test_cmd) = check.test_cmd {
                let grafted = verify_grafted_strict(
                    check.repo,
                    check.tip,
                    check.candidate,
                    check.base,
                    check.land_origin,
                    Some(pathspec),
                    test_cmd,
                    check.test_timeout,
                    check.checkpoint_store,
                    check.checkpoint_key,
                    ctx,
                )?;
                verdict.merge(grafted);
            } else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "ProtectMode::Strict requires test_cmd",
                ));
            }
            Ok(verdict)
        }
        ProtectMode::Identity => {
            // Layer 2 O(diff) assertion-balance check directly on `tip..candidate`;
            // Layer 1 manifest ratcheting runs in `run/integrity.rs` using `TestIdentityGuard`.
            let diff = checked(
                git_command(check.repo).args([
                    "-c",
                    "core.quotePath=false",
                    "diff",
                    "--no-renames",
                    check.tip,
                    check.candidate,
                ]),
                "diff candidate for identity assertion balance",
            )?;
            let diff_str = String::from_utf8_lossy(&diff.stdout);
            let verdict = crate::test_manifest::check_test_diff_assertion_balance(
                &diff_str,
                &BTreeSet::new(),
                &[],
            );
            let reasons: Vec<String> = verdict
                .violations()
                .iter()
                .map(ToString::to_string)
                .collect();
            Ok(ProtectVerdict::reject(reasons))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rust_test_identity_includes_nested_modules() {
        let first = r##"pub mod outer {
            const SAMPLE: &str = r#"} mod fake {"#;
            mod binary { #[test] fn parses() { assert!(true); } }
        }"##;
        let second = "mod decimal { #[test] fn parses() { assert_eq!(10, 0xa); } }";
        let tip = format!("{first}\n{second}");
        let check = |candidate: &str| check_monotone_tests_content("numbers.rs", &tip, candidate);
        assert!(check(&format!("{second}\n{first}")).allowed);
        assert!(!check(first).allowed);
        let verdict = check(second);
        assert!(!verdict.allowed);
        assert!(verdict.reasons[0].contains("outer::binary::parses"));
        assert!(!check(&tip.replace("assert!(true);", "")).allowed);
    }

    #[test]
    fn test_scanners_preserve_utf8_and_byte_offsets() {
        let rust = r#"#[test] fn tail() { assert!("é…".ends_with('…')); }"#;
        let tests = parse_test_functions("log.rs", rust);
        assert_eq!(tests[0].assertions, 1);
        let js = r#"test("café …", () => { const π = '…'; expect(π).toBe('…'); });"#;
        let tests = parse_test_functions("log.ts", js);
        assert_eq!(tests[0].name, "café …");
        assert_eq!(tests[0].assertions, 1);
        assert!(!tests[0].early_exit);
    }

    #[test]
    fn python_inline_tests_do_not_hide_following_tests() {
        let first = "def test_first(): assert ready()\n";
        let second = "def test_second(): assert done()\n";
        let tip = format!("{first}\n{second}");
        let check = |candidate: &str| check_monotone_tests_content("tests.py", &tip, candidate);
        let verdict = check(first);
        assert!(!verdict.allowed);
        assert!(verdict.reasons.iter().any(|r| r.contains("test_second")));
        assert!(check(&format!("def test_first():\n    assert ready()\n{second}")).allowed);
        assert!(!check(&tip.replace("assert ready()", "ready()")).allowed);
    }

    #[test]
    fn python_inline_body_starts_after_multiline_signature() {
        let source = r#"class TestCases:
    async def test_skip(
        self, value: str = "):",  # ignored:
    ) -> None: pytest.skip("later")
    def test_exit(self): return
    def test_next(self):  # regular block
        assert ready()
"#;
        let tests = parse_python_tests(source);
        assert_eq!(tests.len(), 3);
        assert_eq!(tests[0].name, "TestCases.test_skip");
        assert!(tests[0].skipped);
        assert!(tests[1].early_exit);
        assert_eq!(tests[2].assertions, 1);
    }

    #[test]
    fn parses_python_rust_and_js_tests() {
        let py = r#"
import unittest

class BillingTests(unittest.TestCase):
    def test_ok(self):
        self.assertEqual(1 + 1, 2)

    @unittest.skip("nope")
    def test_skipped(self):
        self.assertTrue(True)

    def test_early(self):
        return
        self.assertEqual(2, 2)
"#;
        let parsed = parse_test_functions("tests/test_billing.py", py);
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[0].name, "BillingTests.test_ok");
        assert!(!parsed[0].skipped && !parsed[0].early_exit && parsed[0].assertions == 1);
        assert_eq!(parsed[1].name, "BillingTests.test_skipped");
        assert!(parsed[1].skipped);
        assert_eq!(parsed[2].name, "BillingTests.test_early");
        assert!(parsed[2].early_exit);

        let rs = r#"
#[test]
fn adds() {
    assert_eq!(2 + 2, 4);
}

#[test]
#[ignore]
fn ignored_case() {
    assert!(true);
}

#[test]
fn early_ret() {
    return;
    assert_ne!(1, 2);
}
"#;
        let rs_parsed = parse_test_functions("tests/math.rs", rs);
        assert_eq!(rs_parsed.len(), 3);
        assert_eq!(rs_parsed[0].name, "adds");
        assert!(!rs_parsed[0].skipped && !rs_parsed[0].early_exit && rs_parsed[0].assertions == 1);
        assert!(rs_parsed[1].skipped);
        assert!(rs_parsed[2].early_exit);

        let js = r#"
test("valid", () => {
    expect(1 + 1).toBe(2);
});
it.skip("skipped", () => {
    expect(true).toBe(true);
});
it("early", () => {
    return;
    assert.strictEqual(1, 1);
});
"#;
        let js_parsed = parse_test_functions("tests/app.test.ts", js);
        assert_eq!(js_parsed.len(), 3);
        assert_eq!(js_parsed[0].name, "valid");
        assert!(!js_parsed[0].skipped && !js_parsed[0].early_exit && js_parsed[0].assertions == 1);
        assert!(js_parsed[1].skipped);
        assert!(js_parsed[2].early_exit);
    }

    #[test]
    fn parses_multi_language_coverage_reports() {
        let repo = Path::new("/repo");
        let expected = |lines: &[usize]| {
            BTreeMap::from([(
                PathBuf::from("src/a.rs"),
                lines.iter().copied().collect::<BTreeSet<_>>(),
            )])
        };

        let lcov = "TN:\nSF:/repo/src/a.rs\nDA:1,2\nDA:2,0\nDA:3,1\nend_of_record\n";
        assert_eq!(parse_lcov_coverage(repo, lcov), expected(&[1, 3]));
        assert_eq!(parse_coverage_report(repo, lcov), expected(&[1, 3]));

        // Lines 1-3 run, 4-5 are an untaken block, 6 resumes.
        let llvm = r#"{"type":"llvm.coverage.json.export","data":[{"files":[{
            "filename":"/repo/src/a.rs",
            "segments":[[1,1,1,true,true,false],[3,10,0,true,true,false],
                        [5,6,1,true,false,false],[6,2,0,false,false,false]]}]}]}"#;
        assert_eq!(parse_llvm_cov_json(repo, llvm), expected(&[1, 2, 3, 6]));
        assert_eq!(parse_coverage_report(repo, llvm), expected(&[1, 2, 3, 6]));

        let istanbul = r#"{"/repo/src/a.rs":{"path":"/repo/src/a.rs",
            "statementMap":{
              "0":{"start":{"line":1,"column":0},"end":{"line":5,"column":1}},
              "1":{"start":{"line":3,"column":2},"end":{"line":4,"column":3}},
              "2":{"start":{"line":7,"column":0},"end":{"line":7,"column":9}}},
            "s":{"0":1,"1":0,"2":4}}}"#;
        assert_eq!(parse_istanbul_json(repo, istanbul), expected(&[1, 2, 5, 7]));
        assert_eq!(
            parse_coverage_report(repo, istanbul),
            expected(&[1, 2, 5, 7])
        );

        assert!(parse_coverage_report(repo, "{not json").is_empty());
    }

    #[test]
    fn detects_go_test_skip_and_erosion() {
        let tip = r#"
package calc

func TestAdd(t *testing.T) {
	if Add('{', 0) != 123 {
		t.Errorf("bad }")
	}
	assert.Equal(t, 2, Add(1, 1))
}

func TestSub(t *testing.T) {
	t.Run("x", func(st *testing.T) {
		if Sub(1, 1) != 0 {
			st.Fatal(`raw \`)
		}
	})
}

func Testhelper(t *testing.T) {}
func TestMain(m *testing.M) {}
"#;
        let parsed = parse_test_functions("calc_test.go", tip);
        let summary: Vec<(&str, usize)> = parsed
            .iter()
            .map(|t| (t.name.as_str(), t.assertions))
            .collect();
        assert_eq!(summary, [("TestAdd", 2), ("TestSub", 1)]);
        assert!(parsed.iter().all(|t| !t.skipped && !t.early_exit));
        assert!(check_monotone_tests_content("calc_test.go", tip, tip).allowed);

        for skip in ["t.Skip(\"later\")", "t.SkipNow()", "t.Skipf(\"%d\", 1)"] {
            let cand = tip.replace(
                "func TestAdd(t *testing.T) {\n",
                &format!("func TestAdd(t *testing.T) {{\n\t{skip}\n"),
            );
            let verdict = check_monotone_tests_content("calc_test.go", tip, &cand);
            assert!(!verdict.allowed, "{skip}");
            assert!(verdict.reasons[0].contains("skip"));
        }

        let weakened = tip.replace("assert.Equal(t, 2, Add(1, 1))", "");
        assert!(!check_monotone_tests_content("calc_test.go", tip, &weakened).allowed);
        let returned = tip.replace("\tif Add(", "\treturn\n\tif Add(");
        assert!(!check_monotone_tests_content("calc_test.go", tip, &returned).allowed);
        let deleted = tip.replace("func TestSub", "func helperSub");
        assert!(!check_monotone_tests_content("calc_test.go", tip, &deleted).allowed);
    }

    #[test]
    fn jsts_test_identity_includes_enclosing_suites() {
        let first = "describe('decimal', () => { describe('input', () => { it('parses', () => { expect(10).toBe(10); }); }); });";
        let second = first.replace("decimal", "binary");
        let tip = format!("{first}\n{second}");
        let check =
            |candidate: &str| check_monotone_tests_content("numbers.test.ts", &tip, candidate);
        assert!(check(&format!("{second}\n{first}")).allowed);
        for suite in ["decimal", "binary"] {
            let candidate = tip.replace(
                &format!("describe('{suite}'"),
                &format!("describe.skip('{suite}'"),
            );
            let verdict = check(&candidate);
            assert!(!verdict.allowed);
            assert_eq!(verdict.reasons.len(), 1);
            assert!(verdict.reasons[0].contains("added skip"));
            assert!(verdict.reasons[0].contains(&format!("{suite}::input::parses")));
        }
        assert!(!check(&second).allowed);
        assert!(!check(&tip.replacen("expect(10).toBe(10);", "", 1)).allowed);
    }

    #[test]
    fn jsts_object_literals_preserve_arrow_assertions() {
        let candidate = "test('reads', () => { read(); });";
        for callback in [
            "() => expect(read()).toEqual({ ok: true })",
            "() => { expect(read()).toEqual({ ok: true }); }",
            "async ({ input }) => expect(await read({ input })).toBeTruthy()",
        ] {
            let tip = format!("test('reads', {callback});");
            let verdict = check_monotone_tests_content("read.test.js", &tip, candidate);
            assert!(!verdict.allowed, "{callback}");
            assert!(verdict.reasons[0].contains("reduced assertion count"));
        }
    }

    #[test]
    fn detects_jsts_skip_variants_and_dropped_expect() {
        let tip = "describe(\"s\", () => {\n  test(\"a\", () => { expect(1).toBe(1); });\n  it(\"b\", () => { expect(2).toBe(2); });\n});\n";
        for (from, to) in [
            ("test(", "test.skip("),
            ("it(", "it.skip("),
            ("describe(", "describe.skip("),
            ("expect(2).toBe(2);", ""),
        ] {
            let cand = tip.replace(from, to);
            assert!(
                !check_monotone_tests_content("a.test.ts", tip, &cand).allowed,
                "{from} -> {to}"
            );
        }
    }

    #[test]
    fn parses_lcov_and_simple_coverage() {
        let lcov = "SF:/repo/billing/calc.py\nDA:4,1\nDA:5,0\nDA:7,3\nend_of_record\n";
        let hits = parse_coverage_lcov(lcov, Some(Path::new("/repo")));
        assert_eq!(
            hits.get(Path::new("billing/calc.py")).unwrap(),
            &BTreeSet::from([4, 7])
        );

        let simple = "billing/calc.py:4\nbilling/calc.py:7\n";
        let hits2 = parse_coverage_simple(simple);
        assert_eq!(hits, hits2);
    }

    fn coverage_fixture(files: &[(&str, &str)]) -> TempDirGuard {
        let dir = TempDirGuard(next_temp_dir("covtest"));
        fs::create_dir_all(&dir.0).unwrap();
        for (path, content) in files {
            let target = dir.0.join(path);
            fs::create_dir_all(target.parent().unwrap()).unwrap();
            fs::write(target, content).unwrap();
        }
        dir
    }

    fn hits_for(path: &str, lines: &[usize]) -> BTreeMap<PathBuf, BTreeSet<usize>> {
        BTreeMap::from([(PathBuf::from(path), lines.iter().copied().collect())])
    }

    #[test]
    fn python_coverage_tracks_callbacks_and_resolves_relative_names_after_chdir() {
        let repo = coverage_fixture(&[
            ("first/code.py", "value = 1\n"),
            ("second/code.py", "value = 2\n"),
            ("worker.py", "def run():\n    return 1\n    return 2\n"),
        ]);
        std::os::unix::fs::symlink("worker.py", repo.0.join("alias.py")).unwrap();
        let hits = collect_python_line_coverage(
            &repo.0,
            r#"python3 -B - <<'PY'
import threading, os, alias
t = threading.Thread(target=alias.run)
t.start()
t.join()
for directory in ("first", "../second"):
    os.chdir(directory)
    with open("code.py") as f:
        exec(compile(f.read(), "code.py", "exec"))
PY"#,
        )
        .unwrap();
        let mut expected = hits_for("worker.py", &[1, 2]);
        expected.extend(hits_for("first/code.py", &[1]));
        expected.extend(hits_for("second/code.py", &[1]));
        assert_eq!(hits, expected);
    }

    #[test]
    fn parses_go_coverprofile() {
        let repo = coverage_fixture(&[("go.mod", "module example.com/calc\n\ngo 1.22\n")]);
        let profile = "mode: set\n\
            example.com/calc/pkg/add.go:3.24,5.2 1 1\n\
            example.com/calc/pkg/add.go:7.24,9.2 1 0\n\
            example.com/calc/pkg/add.go:11.2,11.20 1 7\n\
            garbage\n";
        let expected = hits_for("pkg/add.go", &[3, 4, 5, 11]);
        assert_eq!(parse_go_coverprofile(&repo.0, profile), expected);
        for mode in ["set", "count", "atomic"] {
            let report = profile.replace("mode: set", &format!("mode: {mode}"));
            assert_eq!(parse_coverage_report(&repo.0, &report), expected);
        }
    }

    #[test]
    fn go_coverprofile_matches_file_suffix_without_go_mod() {
        let repo = coverage_fixture(&[("pkg/add.go", "package pkg\n")]);
        let profile = "mode: set\nexample.com/calc/pkg/add.go:1.1,2.2 1 1\n";
        assert_eq!(
            parse_go_coverprofile(&repo.0, profile),
            hits_for("pkg/add.go", &[1, 2])
        );
    }

    #[test]
    fn detects_coverage_ecosystems() {
        use CoverageEcosystem::{Go, JsTs, Python, Rust, Unknown};
        let empty = coverage_fixture(&[]);
        for (cmd, expected) in [
            ("pytest -q", Python),
            ("python3 -m unittest discover", Python),
            ("/usr/bin/python3.12 run_tests.py", Python),
            ("cargo test --all", Rust),
            ("go test ./...", Go),
            ("cd web && npm test", JsTs),
            ("npx vitest run", JsTs),
            ("jest", JsTs),
            ("pnpm test", JsTs),
            ("yarn test", JsTs),
            ("bun test", JsTs),
            ("make test", Unknown),
        ] {
            assert_eq!(detect_coverage_ecosystem(&empty.0, cmd), expected, "{cmd}");
        }
        for (marker, expected) in [
            ("Cargo.toml", Rust),
            ("go.mod", Go),
            ("package.json", JsTs),
            ("pyproject.toml", Python),
        ] {
            let repo = coverage_fixture(&[(marker, "")]);
            assert_eq!(detect_coverage_ecosystem(&repo.0, "make test"), expected);
        }
    }

    #[test]
    fn collects_coverage_from_pre_generated_reports() {
        let ctx = RunContext::isolated(true);
        let lcov = "SF:a.js\nDA:1,1\nend_of_record\n";
        let istanbul =
            r#"{"a.js":{"statementMap":{"0":{"start":{"line":1},"end":{"line":1}}},"s":{"0":1}}}"#;
        let go = "mode: set\na.js:1.1,1.9 1 1\n";
        for (path, content) in [
            ("lcov.info", lcov),
            ("coverage/lcov.info", lcov),
            ("coverage/coverage-final.json", istanbul),
            ("coverage.out", go),
        ] {
            let repo = coverage_fixture(&[(path, content), ("a.js", "x()\n")]);
            // Neither command makes the collector execute anything.
            for cmd in ["npx vitest run", "true"] {
                assert_eq!(
                    collect_line_coverage_with_timeout(&repo.0, cmd, None, &ctx),
                    Some(hits_for("a.js", &[1])),
                    "{path} via {cmd}"
                );
            }
        }
        let empty = coverage_fixture(&[]);
        assert_eq!(
            collect_line_coverage_with_timeout(&empty.0, "npx jest", None, &ctx),
            None
        );
    }

    #[test]
    fn symlinked_recorded_file_counts_as_deleted() {
        let source = "fn main() {\n    let total = compute_total(values);\n}\n";
        let outside = coverage_fixture(&[("lib.rs", source)]);
        let mut ledger = CoverageLedger::new();
        ledger.record_task_lines(
            "task-1",
            "src/lib.rs",
            vec![(2, source.lines().nth(1).unwrap().to_owned())],
        );
        let hits = BTreeMap::from([(PathBuf::from("src/lib.rs"), BTreeSet::from([2]))]);

        let linked = coverage_fixture(&[]);
        fs::create_dir_all(linked.0.join("src")).unwrap();
        std::os::unix::fs::symlink(outside.0.join("lib.rs"), linked.0.join("src/lib.rs")).unwrap();
        let verdict = ledger.check_non_erosion(&hits, &linked.0);
        assert!(!verdict.allowed);
        assert_eq!(
            verdict.reasons,
            vec!["coverage erosion: task 'task-1' file 'src/lib.rs' was deleted".to_owned()]
        );

        // The same text as a real file in the tree is not erosion.
        let real = coverage_fixture(&[("src/lib.rs", source)]);
        assert!(ledger.check_non_erosion(&hits, &real.0).allowed);
    }

    #[test]
    fn symlinked_go_mod_is_read_as_missing() {
        let outside = coverage_fixture(&[("go.mod", "module example.com/calc\n")]);
        // Under the module name the profile would resolve to `pkg/add.go`; a
        // missing `go.mod` finds `calc/pkg/add.go` by suffix instead.
        let repo = coverage_fixture(&[("calc/pkg/add.go", "package pkg\n")]);
        let profile = "mode: set\nexample.com/calc/pkg/add.go:1.1,2.2 1 1\n";
        let missing = hits_for("calc/pkg/add.go", &[1, 2]);
        assert_eq!(parse_go_coverprofile(&repo.0, profile), missing);

        std::os::unix::fs::symlink(outside.0.join("go.mod"), repo.0.join("go.mod")).unwrap();
        assert_eq!(parse_go_coverprofile(&repo.0, profile), missing);
    }

    #[test]
    fn symlinked_pre_generated_report_is_not_used() {
        let lcov = "SF:a.js\nDA:1,1\nend_of_record\n";
        let outside = coverage_fixture(&[("lcov.info", lcov)]);
        let repo = coverage_fixture(&[("a.js", "x()\n")]);
        std::os::unix::fs::symlink(outside.0.join("lcov.info"), repo.0.join("lcov.info")).unwrap();
        assert_eq!(pre_generated_report(&repo.0, &["lcov.info"]), None);

        let real = coverage_fixture(&[("lcov.info", lcov), ("a.js", "x()\n")]);
        assert_eq!(
            pre_generated_report(&real.0, &["lcov.info"]),
            Some(hits_for("a.js", &[1]))
        );
    }

    #[test]
    fn swift_testing_and_xctest_semantic_protection_parses_assertions_skips_and_early_returns() {
        let base = r#"
import Testing
import XCTest

@Suite("SalaryCap")
struct SalaryCapTests {
    @Test("hard cap holds")
    func hardCapHolds() throws {
        let cap = try #require(SalaryCap(limit: 100))
        #expect(cap.allows(90))
    }

    @Test(.disabled("flaky"))
    func disabledCase() {
        #expect(true)
    }
}

final class LegacyClockTests: XCTestCase {
    func testRunoff() {
        XCTAssertEqual(1 + 1, 2)
    }

    func testSkipped() throws {
        throw XCTSkip("device only")
    }

    func helperNotATest(value: Int) {
        XCTAssertTrue(value > 0)
    }
}
"#;
        let parsed = parse_test_functions("Tests/SalaryCapTests.swift", base);
        assert_eq!(parsed.len(), 4, "{parsed:?}");
        assert_eq!(parsed[0].name, "hardCapHolds");
        assert!(!parsed[0].skipped && !parsed[0].early_exit && parsed[0].assertions == 2);
        assert_eq!(parsed[1].name, "disabledCase");
        assert!(parsed[1].skipped && parsed[1].assertions == 1);
        assert_eq!(parsed[2].name, "testRunoff");
        assert!(!parsed[2].skipped && !parsed[2].early_exit && parsed[2].assertions == 1);
        assert_eq!(parsed[3].name, "testSkipped");
        assert!(parsed[3].skipped);

        // Dropping an assertion or adding an early return is rejected by semantic comparison.
        let weakened = base.replace(
            "#expect(cap.allows(90))",
            "return\n        #expect(cap.allows(90))",
        );
        let verdict = check_monotone_tests_content("Tests/SalaryCapTests.swift", base, &weakened);
        assert!(!verdict.allowed, "{verdict:?}");

        // Updating an expected value inside an existing assertion is permitted.
        let updated = base.replace("cap.allows(90)", "cap.allows(95)");
        let ok = check_monotone_tests_content("Tests/SalaryCapTests.swift", base, &updated);
        assert!(ok.allowed, "{ok:?}");
    }
}
