//! Language-agnostic test-identity integrity (Pillar 6.1).
//!
//! Provides:
//! - Universal test-manifest data model (`TestId`, `TestOutcome`, `TestRecord`,
//!   `TestManifest`, `GateScope`, `IdentityVerdict`).
//! - Zero-dependency parsers for Xcode 16+ `xcresulttool` JSON (with mandatory
//!   immediate `.xcresult` cleanup), JUnit XML, Cargo test JSONL & stdout,
//!   Swift Testing / XCTest stdout, and Swarm JSONL.
//! - Ratcheting identity guard (`TestIdentityGuard`) with sound narrowed-vs-full
//!   scope semantics.
//! - Layer 2 O(diff) hollow-test guard (`check_test_diff_assertion_balance`)
//!   blocking net assertion deletions and tautological assertion stubs while
//!   allowing legitimate expected-value updates and explicit allowlists.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::delegated::glob_matches;
use swarm_core::json::{parse_json, JsonVal};

/// Canonical language-agnostic test identifier (`"<suite>::<case>"`).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TestId(pub String);

impl TestId {
    /// Construct a canonical `<suite>::<case>` identifier, omitting the suite
    /// prefix if `suite` is empty.
    pub fn canonical(suite: &str, case: &str) -> Self {
        let suite = suite.trim();
        let case = case.trim();
        if suite.is_empty() {
            Self(case.to_owned())
        } else {
            Self(format!("{suite}::{case}"))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for TestId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for TestId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl From<String> for TestId {
    fn from(value: String) -> Self {
        Self(value)
    }
}

impl From<&str> for TestId {
    fn from(value: &str) -> Self {
        Self(value.to_owned())
    }
}

/// Execution outcome of a single test case.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TestOutcome {
    Passed,
    Failed,
    Skipped,
    Unknown,
}

impl TestOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Passed => "passed",
            Self::Failed => "failed",
            Self::Skipped => "skipped",
            Self::Unknown => "unknown",
        }
    }
}

impl fmt::Display for TestOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Metadata recorded for one executed test case.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TestRecord {
    pub outcome: TestOutcome,
    pub duration_ms: Option<u64>,
    /// Parameterized test group stem with trailing non-empty `(...)` or `[...]`
    /// parameter suffix stripped.
    pub base_id: Option<String>,
    /// Optional repo-relative file path or suite file hint.
    pub file_hint: Option<String>,
}

impl TestRecord {
    pub fn new(outcome: TestOutcome) -> Self {
        Self {
            outcome,
            duration_ms: None,
            base_id: None,
            file_hint: None,
        }
    }
}

/// Source format from which a [`TestManifest`] was parsed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ManifestFormat {
    XcresultJson,
    JunitXml,
    CargoJson,
    CargoStdout,
    SwiftStdout,
    GoStdout,
    GoJson,
    PythonStdout,
    JsTap,
    SwarmJsonl,
}

impl ManifestFormat {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::XcresultJson => "xcresult-json",
            Self::JunitXml => "junit-xml",
            Self::CargoJson => "cargo-json",
            Self::CargoStdout => "cargo-stdout",
            Self::SwiftStdout => "swift-stdout",
            Self::GoStdout => "go-stdout",
            Self::GoJson => "go-json",
            Self::PythonStdout => "python-stdout",
            Self::JsTap => "js-tap",
            Self::SwarmJsonl => "swarm-jsonl",
        }
    }
}

impl fmt::Display for ManifestFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Normalized manifest of test cases executed in a single gate run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TestManifest {
    pub format: ManifestFormat,
    pub entries: BTreeMap<TestId, TestRecord>,
}

impl TestManifest {
    pub fn new(format: ManifestFormat) -> Self {
        Self {
            format,
            entries: BTreeMap::new(),
        }
    }

    pub fn insert(&mut self, id: TestId, record: TestRecord) {
        self.entries.insert(id, record);
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn passed_count(&self) -> usize {
        self.entries
            .values()
            .filter(|r| r.outcome == TestOutcome::Passed)
            .count()
    }

    pub fn skipped_count(&self) -> usize {
        self.entries
            .values()
            .filter(|r| r.outcome == TestOutcome::Skipped)
            .count()
    }

    pub fn failed_count(&self) -> usize {
        self.entries
            .values()
            .filter(|r| r.outcome == TestOutcome::Failed)
            .count()
    }

    /// Serialize this manifest in canonical Swarm JSONL (`{"id":...,"status":...}`).
    pub fn to_swarm_jsonl(&self) -> String {
        let mut out = String::new();
        for (id, rec) in &self.entries {
            out.push_str("{\"id\":\"");
            out.push_str(&swarm_core::json::json_escape(&id.0));
            out.push_str("\",\"outcome\":\"");
            out.push_str(rec.outcome.as_str());
            out.push('"');
            if let Some(ms) = rec.duration_ms {
                out.push_str(&format!(",\"duration_ms\":{ms}"));
            }
            if let Some(ref base) = rec.base_id {
                out.push_str(",\"base_id\":\"");
                out.push_str(&swarm_core::json::json_escape(base));
                out.push('"');
            }
            if let Some(ref file) = rec.file_hint {
                out.push_str(",\"file\":\"");
                out.push_str(&swarm_core::json::json_escape(file));
                out.push('"');
            }
            out.push_str("}\n");
        }
        out
    }
}

/// Scope of a gate execution, controlling narrowed-vs-full identity soundness.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GateScope {
    /// Complete suite execution (baseline, full gate, or final watermark gate).
    Full,
    /// Affected/subset fast gate: only tests matching `targets` or `changed_files`
    /// are expected to run, while unrun unrelated tests must not be falsely flagged.
    Narrowed {
        targets: BTreeSet<String>,
        changed_files: BTreeSet<String>,
    },
}

/// Specific test-integrity violation detected by Layer 1 or Layer 2 checks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IdentityViolation {
    EmptyManifest {
        baseline_passed: usize,
    },
    MissingTest {
        id: TestId,
    },
    NewlySkipped {
        id: TestId,
    },
    FailedRegression {
        id: TestId,
    },
    AssertionNetDeletion {
        file: String,
        removed: usize,
        added: usize,
    },
    TautologicalAssertion {
        file: String,
        line: String,
    },
}

impl fmt::Display for IdentityViolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyManifest { baseline_passed } => write!(
                f,
                "candidate manifest reported 0 tests (baseline had {baseline_passed} passing tests)"
            ),
            Self::MissingTest { id } => {
                write!(f, "baseline passing test missing or deleted: {id}")
            }
            Self::NewlySkipped { id } => {
                write!(f, "baseline passing test became skipped: {id}")
            }
            Self::FailedRegression { id } => {
                write!(f, "baseline passing test did not pass: {id}")
            }
            Self::AssertionNetDeletion {
                file,
                removed,
                added,
            } => write!(
                f,
                "net assertion deletion in {file}: removed {removed} assertion(s), added {added}"
            ),
            Self::TautologicalAssertion { file, line } => {
                write!(f, "tautological assertion added in {file}: {line}")
            }
        }
    }
}

/// Verdict returned by [`TestIdentityGuard::verify_candidate`] and
/// [`check_test_diff_assertion_balance`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IdentityVerdict {
    Pass,
    Reject(Vec<IdentityViolation>),
}

impl IdentityVerdict {
    pub fn is_pass(&self) -> bool {
        matches!(self, Self::Pass)
    }

    pub fn violations(&self) -> &[IdentityViolation] {
        match self {
            Self::Pass => &[],
            Self::Reject(v) => v.as_slice(),
        }
    }

    pub fn from_violations(violations: Vec<IdentityViolation>) -> Self {
        if violations.is_empty() {
            Self::Pass
        } else {
            Self::Reject(violations)
        }
    }

    pub fn merge(&mut self, other: IdentityVerdict) {
        if let Self::Reject(more) = other {
            match self {
                Self::Pass => *self = Self::Reject(more),
                Self::Reject(existing) => existing.extend(more),
            }
        }
    }
}

/// Strip a trailing non-empty parameterized suffix (`(...)` or `[...]`) to
/// produce a grouping `base_id`. Empty trailing `()` (such as Swift method
/// identifiers `testFoo()`) is not treated as a parameter payload.
pub fn strip_parameter_suffix(id: &str) -> Option<String> {
    let trimmed = id.trim();
    if let Some(open) = find_trailing_group(trimmed, '[', ']') {
        let inner = &trimmed[open + 1..trimmed.len() - 1];
        if !inner.trim().is_empty() && open > 0 {
            return Some(trimmed[..open].trim_end().to_owned());
        }
    }
    if let Some(open) = find_trailing_group(trimmed, '(', ')') {
        let inner = &trimmed[open + 1..trimmed.len() - 1];
        if !inner.trim().is_empty() && open > 0 {
            return Some(trimmed[..open].trim_end().to_owned());
        }
    }
    None
}

fn find_trailing_group(s: &str, open: char, close: char) -> Option<usize> {
    if !s.ends_with(close) {
        return None;
    }
    let mut depth = 0usize;
    for (idx, ch) in s.char_indices().rev() {
        if ch == close {
            depth += 1;
        } else if ch == open {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                return Some(idx);
            }
        }
    }
    None
}

fn seconds_to_ms(secs: f64) -> Option<u64> {
    if secs.is_finite() && secs >= 0.0 {
        Some((secs * 1000.0).round() as u64)
    } else {
        None
    }
}

fn parse_duration_str_ms(raw: &str) -> Option<u64> {
    let s = raw.trim();
    if let Some(ms) = s.strip_suffix("ms") {
        let val = ms.trim().parse::<f64>().ok()?;
        return (val.is_finite() && val >= 0.0).then_some(val.round() as u64);
    }
    let secs_str = s
        .strip_suffix("seconds")
        .or_else(|| s.strip_suffix("second"))
        .or_else(|| s.strip_suffix('s'))
        .unwrap_or(s)
        .trim();
    let secs = secs_str.parse::<f64>().ok()?;
    seconds_to_ms(secs)
}

// ---------------------------------------------------------------------------
// 1. Xcode 16+ xcresulttool JSON parser + immediate bundle cleanup
// ---------------------------------------------------------------------------

/// Parse the JSON emitted by `xcrun xcresulttool get test-results tests --path <bundle>`.
///
/// Walks `testNodes[]` recursively for `nodeType == "Test Case"` (covering both
/// XCTest and Swift Testing `@Test`, including parameterized `Arguments` leaves).
pub fn parse_xcresult_json(input: &str) -> Result<TestManifest, String> {
    let root = parse_json(input)?;
    let nodes = root
        .get("testNodes")
        .and_then(JsonVal::as_arr)
        .ok_or_else(|| "xcresult JSON missing 'testNodes' array".to_owned())?;

    let mut manifest = TestManifest::new(ManifestFormat::XcresultJson);
    let mut ancestors = Vec::new();
    for node in nodes {
        walk_xcresult_node(node, &mut ancestors, &mut manifest);
    }
    Ok(manifest)
}

fn walk_xcresult_node(node: &JsonVal, ancestors: &mut Vec<String>, manifest: &mut TestManifest) {
    let node_type = node
        .get("nodeType")
        .and_then(JsonVal::as_str)
        .unwrap_or_default();
    let name = node
        .get("name")
        .and_then(JsonVal::as_str)
        .unwrap_or_default();
    let identifier = node
        .get("nodeIdentifier")
        .and_then(JsonVal::as_str)
        .filter(|s| !s.is_empty());
    let children = node.get("children").and_then(JsonVal::as_arr);

    if node_type == "Test Case" {
        let canonical_id = xcresult_node_id(identifier, ancestors, name);
        // Parameterized Swift Testing `@Test(arguments:)` may nest `Arguments`
        // or child `Test Case` nodes underneath a parent `Test Case`.
        let sub_cases: Vec<&JsonVal> = children
            .map(|kids| {
                kids.iter()
                    .filter(|c| {
                        let ct = c.get("nodeType").and_then(JsonVal::as_str).unwrap_or("");
                        (ct == "Arguments" || ct == "Test Case") && c.get("result").is_some()
                    })
                    .collect()
            })
            .unwrap_or_default();

        if !sub_cases.is_empty() {
            for sub in sub_cases {
                let sub_type = sub.get("nodeType").and_then(JsonVal::as_str).unwrap_or("");
                if sub_type == "Test Case" {
                    ancestors.push(name.to_owned());
                    walk_xcresult_node(sub, ancestors, manifest);
                    ancestors.pop();
                } else {
                    let arg_name = sub
                        .get("name")
                        .and_then(JsonVal::as_str)
                        .unwrap_or("arg")
                        .trim();
                    let full_id = format!("{canonical_id}[{arg_name}]");
                    let outcome = parse_xcresult_outcome(sub);
                    let duration_ms = parse_xcresult_duration(sub);
                    let file_hint = xcresult_file_hint(sub).or_else(|| xcresult_file_hint(node));
                    manifest.insert(
                        TestId(full_id),
                        TestRecord {
                            outcome,
                            duration_ms,
                            base_id: Some(canonical_id.clone()),
                            file_hint,
                        },
                    );
                }
            }
            return;
        }

        let outcome = parse_xcresult_outcome(node);
        let duration_ms = parse_xcresult_duration(node);
        let base_id = strip_parameter_suffix(&canonical_id);
        let file_hint = xcresult_file_hint(node);
        if !canonical_id.is_empty() {
            manifest.insert(
                TestId(canonical_id),
                TestRecord {
                    outcome,
                    duration_ms,
                    base_id,
                    file_hint,
                },
            );
        }
        return;
    }

    let push_ancestor = !name.is_empty()
        && !matches!(
            node_type,
            "Test Plan" | "Test Plan Configuration" | "Device" | "Repetition"
        );
    if push_ancestor {
        ancestors.push(name.to_owned());
    }
    if let Some(kids) = children {
        for child in kids {
            walk_xcresult_node(child, ancestors, manifest);
        }
    }
    if push_ancestor {
        ancestors.pop();
    }
}

fn xcresult_node_id(identifier: Option<&str>, ancestors: &[String], name: &str) -> String {
    if let Some(id) = identifier {
        let parts: Vec<&str> = id
            .split('/')
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .collect();
        if !parts.is_empty() {
            return parts.join("::");
        }
    }
    let mut parts: Vec<&str> = ancestors
        .iter()
        .map(String::as_str)
        .filter(|s| !s.is_empty())
        .collect();
    if !name.is_empty() {
        parts.push(name);
    }
    parts.join("::")
}

fn parse_xcresult_outcome(node: &JsonVal) -> TestOutcome {
    let raw = node
        .get("result")
        .and_then(JsonVal::as_str)
        .unwrap_or_default()
        .trim();
    match raw {
        "Passed" | "passed" => TestOutcome::Passed,
        "Skipped" | "skipped" | "Expected Failure" | "expected failure" => TestOutcome::Skipped,
        "Failed" | "failed" => TestOutcome::Failed,
        _ => TestOutcome::Unknown,
    }
}

fn parse_xcresult_duration(node: &JsonVal) -> Option<u64> {
    if let Some(secs) = node.get("durationInSeconds").and_then(JsonVal::as_f64) {
        return seconds_to_ms(secs);
    }
    node.get("duration")
        .and_then(JsonVal::as_str)
        .and_then(parse_duration_str_ms)
}

fn xcresult_file_hint(node: &JsonVal) -> Option<String> {
    node.get("file")
        .and_then(JsonVal::as_str)
        .or_else(|| {
            node.get("sourceCodeContext")
                .and_then(|c| c.get("location"))
                .and_then(|l| l.get("filePath"))
                .and_then(JsonVal::as_str)
        })
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

struct BundleCleanupGuard(PathBuf);

impl Drop for BundleCleanupGuard {
    fn drop(&mut self) {
        if self.0.is_dir() {
            let _ = fs::remove_dir_all(&self.0);
        } else if self.0.exists() {
            let _ = fs::remove_file(&self.0);
        }
    }
}

/// Extract test results from an Xcode `.xcresult` bundle via
/// `xcrun xcresulttool get test-results tests --path <bundle_path>` and
/// **immediately delete** `bundle_path` (even on error) so 50–500 MB bundles
/// never accumulate on disk.
pub fn extract_and_cleanup_xcresult(bundle_path: &Path) -> io::Result<TestManifest> {
    extract_and_cleanup_xcresult_with(bundle_path, |path| {
        let output = Command::new("xcrun")
            .args(["xcresulttool", "get", "test-results", "tests", "--path"])
            .arg(path)
            .output()?;
        if !output.status.success() {
            return Err(io::Error::other(format!(
                "xcresulttool failed ({}): {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        String::from_utf8(output.stdout).map_err(io::Error::other)
    })
}

/// Testable core of [`extract_and_cleanup_xcresult`] that guarantees unconditional
/// removal of `bundle_path` after `extract` runs.
pub fn extract_and_cleanup_xcresult_with<F>(
    bundle_path: &Path,
    extract: F,
) -> io::Result<TestManifest>
where
    F: FnOnce(&Path) -> io::Result<String>,
{
    let _cleanup = BundleCleanupGuard(bundle_path.to_path_buf());
    if !bundle_path.exists() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("xcresult bundle not found: {}", bundle_path.display()),
        ));
    }
    let raw_json = extract(bundle_path)?;
    parse_xcresult_json(&raw_json).map_err(io::Error::other)
}

// ---------------------------------------------------------------------------
// 2. Zero-dependency streaming JUnit XML pull-scanner
// ---------------------------------------------------------------------------

#[derive(Debug)]
enum XmlToken {
    Start {
        name: String,
        attrs: BTreeMap<String, String>,
        self_closing: bool,
    },
    End(String),
}

struct XmlPullScanner<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> XmlPullScanner<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            src,
            bytes: src.as_bytes(),
            pos: 0,
        }
    }

    fn next_token(&mut self) -> Result<Option<XmlToken>, String> {
        loop {
            // Advance to next '<'.
            let Some(rel) = self.src[self.pos..].find('<') else {
                self.pos = self.bytes.len();
                return Ok(None);
            };
            self.pos += rel;
            let rest = &self.src[self.pos..];
            if rest.starts_with("<!--") {
                let end = rest
                    .find("-->")
                    .ok_or_else(|| "unterminated XML comment".to_owned())?;
                self.pos += end + 3;
                continue;
            }
            if rest.starts_with("<![CDATA[") {
                let end = rest
                    .find("]]>")
                    .ok_or_else(|| "unterminated CDATA section".to_owned())?;
                self.pos += end + 3;
                continue;
            }
            if rest.starts_with("<?") {
                let end = rest
                    .find("?>")
                    .ok_or_else(|| "unterminated XML processing instruction".to_owned())?;
                self.pos += end + 2;
                continue;
            }
            if rest.starts_with("<!") {
                // DOCTYPE or declaration: skip to matching '>'.
                self.pos += 2;
                let mut depth = 1usize;
                while self.pos < self.bytes.len() && depth > 0 {
                    match self.bytes[self.pos] {
                        b'<' => depth += 1,
                        b'>' => depth -= 1,
                        _ => {}
                    }
                    self.pos += 1;
                }
                continue;
            }
            if rest.starts_with("</") {
                self.pos += 2;
                self.skip_ws();
                let name = self.read_name();
                let end = self.src[self.pos..]
                    .find('>')
                    .ok_or_else(|| "unterminated XML end tag".to_owned())?;
                self.pos += end + 1;
                return Ok(Some(XmlToken::End(name)));
            }

            // Start or self-closing tag.
            self.pos += 1; // consume '<'
            self.skip_ws();
            let name = self.read_name();
            if name.is_empty() {
                return Err(format!("invalid XML tag at byte {}", self.pos));
            }
            let mut attrs = BTreeMap::new();
            let mut self_closing = false;
            loop {
                self.skip_ws();
                if self.pos >= self.bytes.len() {
                    return Err(format!("unterminated XML tag <{name}>"));
                }
                if self.bytes[self.pos] == b'>' {
                    self.pos += 1;
                    break;
                }
                if self.bytes[self.pos] == b'/' && self.bytes.get(self.pos + 1) == Some(&b'>') {
                    self.pos += 2;
                    self_closing = true;
                    break;
                }
                let attr_name = self.read_name();
                if attr_name.is_empty() {
                    return Err(format!("malformed attribute in <{name}>"));
                }
                self.skip_ws();
                if self.bytes.get(self.pos) != Some(&b'=') {
                    // Boolean-like attribute fallback.
                    attrs.insert(attr_name, String::new());
                    continue;
                }
                self.pos += 1; // '='
                self.skip_ws();
                let quote = *self
                    .bytes
                    .get(self.pos)
                    .ok_or_else(|| format!("missing attribute quote in <{name}>"))?;
                if quote != b'"' && quote != b'\'' {
                    return Err(format!("expected quote for attribute '{attr_name}'"));
                }
                self.pos += 1;
                let start = self.pos;
                while self.pos < self.bytes.len() && self.bytes[self.pos] != quote {
                    self.pos += 1;
                }
                if self.pos >= self.bytes.len() {
                    return Err(format!("unterminated attribute value for '{attr_name}'"));
                }
                let raw_val = &self.src[start..self.pos];
                self.pos += 1; // closing quote
                attrs.insert(attr_name, unescape_xml_entities(raw_val));
            }
            return Ok(Some(XmlToken::Start {
                name,
                attrs,
                self_closing,
            }));
        }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len()
            && matches!(self.bytes[self.pos], b' ' | b'\t' | b'\n' | b'\r')
        {
            self.pos += 1;
        }
    }

    fn read_name(&mut self) -> String {
        let start = self.pos;
        while self.pos < self.bytes.len()
            && !matches!(
                self.bytes[self.pos],
                b' ' | b'\t' | b'\n' | b'\r' | b'>' | b'/' | b'=' | b'<'
            )
        {
            self.pos += 1;
        }
        self.src[start..self.pos].to_owned()
    }
}

/// Unescape standard XML named and numeric character entities.
pub fn unescape_xml_entities(input: &str) -> String {
    if !input.contains('&') {
        return input.to_owned();
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        if let Some(semi) = after.find(';') {
            let entity = &after[..semi];
            let decoded = match entity {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                num if num.starts_with("#x") || num.starts_with("#X") => {
                    u32::from_str_radix(&num[2..], 16)
                        .ok()
                        .and_then(char::from_u32)
                }
                num if num.starts_with('#') => {
                    num[1..].parse::<u32>().ok().and_then(char::from_u32)
                }
                _ => None,
            };
            if let Some(ch) = decoded {
                out.push(ch);
                rest = &after[semi + 1..];
                continue;
            }
        }
        out.push('&');
        rest = after;
    }
    out.push_str(rest);
    out
}

/// Parse a JUnit XML report (`<testsuites>` / `<testsuite>` / `<testcase>`).
pub fn parse_junit_xml(input: &str) -> Result<TestManifest, String> {
    if !input.contains('<') {
        return Err("input does not contain XML tags".to_owned());
    }
    let mut scanner = XmlPullScanner::new(input);
    let mut manifest = TestManifest::new(ManifestFormat::JunitXml);
    let mut suite_stack: Vec<(Option<String>, Option<String>)> = Vec::new();

    struct OpenCase {
        id: TestId,
        duration_ms: Option<u64>,
        file_hint: Option<String>,
        outcome: TestOutcome,
    }
    let mut current_case: Option<OpenCase> = None;

    while let Some(tok) = scanner.next_token()? {
        match tok {
            XmlToken::Start {
                name,
                attrs,
                self_closing,
            } => {
                let local = name.rsplit(':').next().unwrap_or(&name);
                match local {
                    "testsuite" => {
                        if !self_closing {
                            let sname = attrs.get("name").cloned().filter(|s| !s.is_empty());
                            let sfile = attrs.get("file").cloned().filter(|s| !s.is_empty());
                            suite_stack.push((sname, sfile));
                        }
                    }
                    "testcase" => {
                        let case_name = attrs.get("name").cloned().unwrap_or_default();
                        let classname = attrs.get("classname").cloned().filter(|s| !s.is_empty());
                        let suite_name = suite_stack.last().and_then(|(s, _)| s.clone());
                        let suite_str = classname.or(suite_name).unwrap_or_default();
                        let id = TestId::canonical(&suite_str, &case_name);
                        let duration_ms = attrs
                            .get("time")
                            .and_then(|t| t.trim().parse::<f64>().ok())
                            .and_then(seconds_to_ms);
                        let file_hint = attrs
                            .get("file")
                            .cloned()
                            .filter(|s| !s.is_empty())
                            .or_else(|| suite_stack.last().and_then(|(_, f)| f.clone()));
                        if self_closing {
                            if !id.0.is_empty() {
                                let base_id = strip_parameter_suffix(&id.0);
                                manifest.insert(
                                    id,
                                    TestRecord {
                                        outcome: TestOutcome::Passed,
                                        duration_ms,
                                        base_id,
                                        file_hint,
                                    },
                                );
                            }
                        } else {
                            current_case = Some(OpenCase {
                                id,
                                duration_ms,
                                file_hint,
                                outcome: TestOutcome::Passed,
                            });
                        }
                    }
                    "skipped" => {
                        if let Some(ref mut tc) = current_case {
                            if tc.outcome != TestOutcome::Failed {
                                tc.outcome = TestOutcome::Skipped;
                            }
                        }
                    }
                    "failure" | "error" => {
                        if let Some(ref mut tc) = current_case {
                            tc.outcome = TestOutcome::Failed;
                        }
                    }
                    _ => {}
                }
            }
            XmlToken::End(name) => {
                let local = name.rsplit(':').next().unwrap_or(&name);
                match local {
                    "testsuite" => {
                        suite_stack.pop();
                    }
                    "testcase" => {
                        if let Some(tc) = current_case.take() {
                            if !tc.id.0.is_empty() {
                                let base_id = strip_parameter_suffix(&tc.id.0);
                                manifest.insert(
                                    tc.id,
                                    TestRecord {
                                        outcome: tc.outcome,
                                        duration_ms: tc.duration_ms,
                                        base_id,
                                        file_hint: tc.file_hint,
                                    },
                                );
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    if manifest.is_empty() {
        return Err("JUnit XML contained no <testcase> entries".to_owned());
    }
    Ok(manifest)
}

// ---------------------------------------------------------------------------
// 3. Cargo test JSONL & stdout parser
// ---------------------------------------------------------------------------

/// Parse `cargo test` output — either JSONL (`--format json`) or standard stdout.
///
/// Tracks `Running ... (target/...)` and `Doc-tests ...` headers to prefix test
/// identifiers with their binary/crate name so identically named tests in
/// different targets stay distinct. Qualify shared binary names by source path.
pub fn parse_cargo_output(input: &str) -> Option<TestManifest> {
    // Resolve headers before reading cases so target order and build hashes
    // cannot decide which target gets an unqualified name.
    let mut headers = BTreeMap::new();
    let mut sources = BTreeMap::<String, BTreeSet<String>>::new();
    for line in input.lines().map(str::trim) {
        if let Some((bin, hint)) = parse_cargo_running_header(line) {
            if let Some(path) = &hint {
                sources.entry(bin.clone()).or_default().insert(path.clone());
            }
            headers.insert(line, (bin, hint));
        }
    }
    for (bin, hint) in headers.values_mut() {
        if let Some(path) = hint {
            if sources[bin.as_str()].len() > 1 {
                *bin = format!("{bin}::{path}");
            }
        }
    }
    parse_cargo_jsonl(input, &headers).or_else(|| parse_cargo_stdout(input, &headers))
}

type CargoHeaders<'a> = BTreeMap<&'a str, (String, Option<String>)>;

fn parse_cargo_running_header(line: &str) -> Option<(String, Option<String>)> {
    let trimmed = line.trim();
    if let Some(rest) = trimmed.strip_prefix("Doc-tests ") {
        let crate_name = rest.trim();
        if !crate_name.is_empty() {
            return Some((format!("doctests::{crate_name}"), None));
        }
    }
    let rest = trimmed.strip_prefix("Running ")?;
    let (before_paren, in_paren) = match rest.rfind('(') {
        Some(open) => {
            let inside = rest[open + 1..].trim_end_matches(')').trim();
            (rest[..open].trim(), Some(inside))
        }
        None => (rest.trim(), None),
    };

    // File hint from `Running unittests src/lib.rs (...)` or `Running tests/foo.rs (...)`.
    let file_hint = before_paren
        .split_whitespace()
        .find(|tok| tok.ends_with(".rs"))
        .map(str::to_owned);

    // Binary stem from `(target/debug/deps/swarm_queue-abcdef123456)`.
    let bin_name = in_paren
        .and_then(|p| p.rsplit('/').next())
        .map(strip_cargo_hash_suffix)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            file_hint
                .as_deref()
                .and_then(|f| Path::new(f).file_stem()?.to_str().map(str::to_owned))
        })?;

    Some((bin_name, file_hint))
}

fn strip_cargo_hash_suffix(binary: &str) -> &str {
    let stripped = binary.strip_suffix(".exe").unwrap_or(binary);
    if let Some((stem, hash)) = stripped.rsplit_once('-') {
        if hash.len() >= 8 && hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return stem;
        }
    }
    stripped
}

fn parse_cargo_jsonl(input: &str, headers: &CargoHeaders<'_>) -> Option<TestManifest> {
    let mut manifest = TestManifest::new(ManifestFormat::CargoJson);
    let mut current_bin = None;

    for line in input.lines() {
        let trimmed = line.trim();
        if let Some(header) = headers.get(trimmed) {
            current_bin = Some(header);
            continue;
        }
        if !trimmed.starts_with('{') {
            continue;
        }
        let Ok(val) = parse_json(trimmed) else {
            continue;
        };
        if val.get("type").and_then(JsonVal::as_str) != Some("test") {
            continue;
        }
        let Some(event) = val.get("event").and_then(JsonVal::as_str) else {
            continue;
        };
        let outcome = match event {
            "ok" => TestOutcome::Passed,
            "failed" => TestOutcome::Failed,
            "ignored" => TestOutcome::Skipped,
            _ => continue,
        };
        let Some(name) = val.get("name").and_then(JsonVal::as_str) else {
            continue;
        };
        let duration_ms = val
            .get("exec_time")
            .and_then(JsonVal::as_f64)
            .and_then(seconds_to_ms);
        let (suite, file_hint) = match current_bin {
            Some((bin, hint)) => (bin.as_str(), hint.clone()),
            None => ("", None),
        };
        let id = TestId::canonical(suite, name);
        let base_id = strip_parameter_suffix(&id.0);
        manifest.insert(
            id,
            TestRecord {
                outcome,
                duration_ms,
                base_id,
                file_hint,
            },
        );
    }

    (!manifest.is_empty()).then_some(manifest)
}

fn parse_cargo_stdout(input: &str, headers: &CargoHeaders<'_>) -> Option<TestManifest> {
    let mut manifest = TestManifest::new(ManifestFormat::CargoStdout);
    let mut current_bin = None;

    for line in input.lines() {
        let trimmed = line.trim();
        if let Some(header) = headers.get(trimmed) {
            current_bin = Some(header);
            continue;
        }
        let Some(rest) = trimmed.strip_prefix("test ") else {
            continue;
        };
        let Some((raw_name, raw_status)) = rest.rsplit_once(" ... ") else {
            continue;
        };
        let name = raw_name
            .strip_suffix(" - should panic")
            .unwrap_or(raw_name)
            .trim();
        if name.is_empty() || name.starts_with("result:") {
            continue;
        }
        let status_trim = raw_status.trim();
        let (outcome, trailing) = if let Some(after) = status_trim.strip_prefix("ok") {
            if after.is_empty() || after.starts_with(' ') || after.starts_with('<') {
                (TestOutcome::Passed, after.trim())
            } else {
                continue;
            }
        } else if let Some(after) = status_trim.strip_prefix("FAILED") {
            (TestOutcome::Failed, after.trim())
        } else if let Some(after) = status_trim.strip_prefix("ignored") {
            (TestOutcome::Skipped, after.trim())
        } else {
            continue;
        };

        // Optional `--report-time` suffix such as `<0.012s>`.
        let duration_ms = trailing
            .strip_prefix('<')
            .and_then(|s| s.split('>').next())
            .and_then(parse_duration_str_ms);

        let (suite, file_hint) = match current_bin {
            Some((bin, hint)) => (bin.as_str(), hint.clone()),
            None => ("", None),
        };
        let id = TestId::canonical(suite, name);
        let base_id = strip_parameter_suffix(&id.0);
        manifest.insert(
            id,
            TestRecord {
                outcome,
                duration_ms,
                base_id,
                file_hint,
            },
        );
    }

    (!manifest.is_empty()).then_some(manifest)
}

// ---------------------------------------------------------------------------
// 4. Swift Testing / XCTest / xcodebuild stdout parser
// ---------------------------------------------------------------------------

/// Parse XCTest (`xcodebuild` / `swift test`) and Swift Testing (`✔`/`✘`/`◇`)
/// stdout logs.
pub fn parse_swift_stdout(input: &str) -> Option<TestManifest> {
    let mut manifest = TestManifest::new(ManifestFormat::SwiftStdout);
    let mut active_swift_suite: Option<String> = None;

    for line in input.lines() {
        let trimmed = line.trim();

        // Track Swift Testing suite headers: `◇ Suite "SalaryCapTests" started.`
        if let Some(rest) = trimmed
            .strip_prefix('◇')
            .or_else(|| trimmed.strip_prefix("Suite "))
        {
            let rest = rest.trim();
            if let Some(after_suite) = rest.strip_prefix("Suite ") {
                if after_suite.ends_with("started.") {
                    let sname =
                        extract_swift_testing_name(after_suite.trim_end_matches("started.").trim());
                    if !sname.is_empty() {
                        active_swift_suite = Some(sname);
                    }
                    continue;
                }
            }
        }
        if (trimmed.starts_with('✔') || trimmed.starts_with('✘')) && trimmed.contains("Suite ")
        {
            active_swift_suite = None;
            continue;
        }

        // 1) XCTest / xcodebuild line:
        //    Test Case '-[Mod.Suite testX]' passed (0.003 seconds).
        //    Test Case 'Suite.testX' failed (0.012 seconds).
        if let Some((id, record)) = parse_xctest_line(trimmed) {
            manifest.insert(id, record);
            continue;
        }

        // 2) Swift Testing line:
        //    ✔ Test "salary cap" passed after 0.002 seconds.
        //    ✘ Test testFoo() failed after 0.010 seconds with 1 issue.
        //    ◇ Test "pending feature" skipped.
        if let Some((id, record)) = parse_swift_testing_line(trimmed, active_swift_suite.as_deref())
        {
            manifest.insert(id, record);
        }
    }

    (!manifest.is_empty()).then_some(manifest)
}

fn parse_xctest_line(line: &str) -> Option<(TestId, TestRecord)> {
    let rest = line.strip_prefix("Test Case '")?;
    let end_quote = rest.find('\'')?;
    let raw_id = &rest[..end_quote];
    let after = rest[end_quote + 1..].trim();

    let (outcome, tail) = if let Some(t) = after.strip_prefix("passed") {
        (TestOutcome::Passed, t)
    } else if let Some(t) = after.strip_prefix("failed") {
        (TestOutcome::Failed, t)
    } else {
        (TestOutcome::Skipped, after.strip_prefix("skipped")?)
    };

    let duration_ms = tail.find('(').and_then(|open| {
        let inner = tail[open + 1..].split(')').next()?;
        parse_duration_str_ms(inner)
    });

    let canonical = if let Some(inner) = raw_id
        .strip_prefix("-[")
        .or_else(|| raw_id.strip_prefix("+["))
        .and_then(|s| s.strip_suffix(']'))
    {
        if let Some((suite, method)) = inner.split_once(' ') {
            TestId::canonical(suite.trim(), method.trim())
        } else {
            TestId(inner.trim().to_owned())
        }
    } else if let Some((suite, method)) = raw_id.rsplit_once('.') {
        TestId::canonical(suite.trim(), method.trim())
    } else {
        TestId(raw_id.trim().to_owned())
    };

    let base_id = strip_parameter_suffix(&canonical.0);
    Some((
        canonical,
        TestRecord {
            outcome,
            duration_ms,
            base_id,
            file_hint: None,
        },
    ))
}

fn parse_swift_testing_line(
    line: &str,
    active_suite: Option<&str>,
) -> Option<(TestId, TestRecord)> {
    let (symbol, rest) = if let Some(r) = line.strip_prefix('✔') {
        ('✔', r.trim())
    } else if let Some(r) = line.strip_prefix('✘') {
        ('✘', r.trim())
    } else {
        ('◇', line.strip_prefix('◇')?.trim())
    };

    let after_test = rest.strip_prefix("Test ")?;
    // Ignore lifecycle lines like `◇ Test "foo" started.`
    if after_test.ends_with("started.") {
        return None;
    }

    let (name_part, outcome, after_verb) = if let Some(idx) = after_test.rfind(" passed") {
        (
            &after_test[..idx],
            TestOutcome::Passed,
            &after_test[idx + 7..],
        )
    } else if let Some(idx) = after_test.rfind(" failed") {
        (
            &after_test[..idx],
            TestOutcome::Failed,
            &after_test[idx + 7..],
        )
    } else if let Some(idx) = after_test.rfind(" skipped") {
        (
            &after_test[..idx],
            TestOutcome::Skipped,
            &after_test[idx + 8..],
        )
    } else {
        // Fallback only if symbol unambiguously indicates outcome and line is not `started`.
        match symbol {
            '✔' => (after_test, TestOutcome::Passed, ""),
            '✘' => (after_test, TestOutcome::Failed, ""),
            _ => return None,
        }
    };

    // A summary ends after the count and unit, outside any display-name quotes.
    let cleaned_name_part = name_part
        .trim_end()
        .rsplit_once(" with ")
        .and_then(|(name, summary)| {
            let (count, unit) = summary.split_once(' ')?;
            (matches!(unit, "test case" | "test cases")
                && !count.is_empty()
                && count.bytes().all(|b| b.is_ascii_digit()))
            .then_some(name)
        })
        .unwrap_or(name_part);

    let test_name = extract_swift_testing_name(cleaned_name_part.trim());
    if test_name.is_empty() {
        return None;
    }

    let duration_ms = after_verb.find("after ").and_then(|idx| {
        let dur_part = &after_verb[idx + 6..];
        let end = dur_part
            .find(" seconds")
            .or_else(|| dur_part.find(" second"))?;
        parse_duration_str_ms(&dur_part[..end])
    });

    let id = TestId::canonical(active_suite.unwrap_or(""), &test_name);
    let base_id = strip_parameter_suffix(&id.0);
    Some((
        id,
        TestRecord {
            outcome,
            duration_ms,
            base_id,
            file_hint: None,
        },
    ))
}

fn extract_swift_testing_name(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(inner) = trimmed.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        return inner.to_owned();
    }
    trimmed.to_owned()
}

// ---------------------------------------------------------------------------
// 5. Swarm JSONL parser
// ---------------------------------------------------------------------------

/// Parse Swarm's native JSONL test manifest format:
/// `{"id":"...","outcome":"pass|fail|skip","duration_ms":12,"file":"..."}`
pub fn parse_swarm_jsonl(input: &str) -> Result<TestManifest, String> {
    let mut manifest = TestManifest::new(ManifestFormat::SwarmJsonl);
    for (idx, line) in input.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let val = parse_json(trimmed).map_err(|e| format!("line {}: {e}", idx + 1))?;
        let id = val
            .get("id")
            .and_then(JsonVal::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("line {}: missing string 'id'", idx + 1))?;
        let raw_outcome = val
            .get("outcome")
            .or_else(|| val.get("status"))
            .and_then(JsonVal::as_str)
            .ok_or_else(|| format!("line {}: missing string 'outcome'", idx + 1))?;
        let outcome = match raw_outcome.trim().to_ascii_lowercase().as_str() {
            "pass" | "passed" | "ok" => TestOutcome::Passed,
            "fail" | "failed" | "error" => TestOutcome::Failed,
            "skip" | "skipped" | "ignored" | "xfail" => TestOutcome::Skipped,
            "unknown" => TestOutcome::Unknown,
            other => {
                return Err(format!("line {}: unknown outcome '{other}'", idx + 1));
            }
        };
        let duration_ms = val.get("duration_ms").and_then(JsonVal::as_u64);
        let file_hint = val
            .get("file")
            .and_then(JsonVal::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let base_id = val
            .get("base_id")
            .and_then(JsonVal::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .or_else(|| strip_parameter_suffix(id));

        manifest.insert(
            TestId(id.to_owned()),
            TestRecord {
                outcome,
                duration_ms,
                base_id,
                file_hint,
            },
        );
    }
    if manifest.is_empty() {
        return Err("Swarm JSONL manifest contained no entries".to_owned());
    }
    Ok(manifest)
}

// ---------------------------------------------------------------------------
// 6. Auto-detection entry point
// ---------------------------------------------------------------------------

/// Resolve a [`TestManifest`] in strict precedence order:
/// 1. `manifest_file` (`SWARM_TEST_MANIFEST` or configured manifest path), if present.
/// 2. `xcresult_bundle` (`SWARM_RESULT_BUNDLE`), extracting via `xcresulttool`
///    and immediately deleting the `.xcresult` bundle.
/// 3. `log_text` (captured gate stdout/stderr fallback).
pub fn parse_auto(
    manifest_file: Option<&Path>,
    xcresult_bundle: Option<&Path>,
    log_text: Option<&str>,
) -> Option<TestManifest> {
    // Written by the test command, possibly into a directory a worker can
    // write: only a regular file is read.
    if let Some(path) = manifest_file {
        if let Ok(text) = swarm_workspace::nofollow::read_text_no_follow(path) {
            if let Some(m) = parse_manifest_text(&text) {
                return Some(m);
            }
        }
        if let Some(parent) = path.parent() {
            let sibling_junit = parent.join("pytest-junit.xml");
            if let Ok(xml) = swarm_workspace::nofollow::read_text_no_follow(&sibling_junit) {
                if let Ok(m) = parse_junit_xml(&xml) {
                    if !m.is_empty() {
                        return Some(m);
                    }
                }
            }
        }
    }

    if let Some(bundle) = xcresult_bundle.filter(|p| p.exists()) {
        if let Ok(m) = extract_and_cleanup_xcresult(bundle) {
            if !m.is_empty() {
                return Some(m);
            }
        }
    }

    if let Some(log) = log_text.filter(|s| !s.trim().is_empty()) {
        if let Some(m) = parse_cargo_output(log) {
            return Some(m);
        }
        if let Some(m) = parse_swift_stdout(log) {
            return Some(m);
        }
        if let Some(m) = parse_go_output(log) {
            return Some(m);
        }
        if let Some(m) = parse_python_output(log) {
            return Some(m);
        }
        if let Some(m) = parse_js_tap_output(log) {
            return Some(m);
        }
        if log.contains("<testcase") {
            if let Ok(m) = parse_junit_xml(log) {
                return Some(m);
            }
        }
        if let Ok(m) = parse_swarm_jsonl(log) {
            return Some(m);
        }
    }

    None
}

fn parse_manifest_text(text: &str) -> Option<TestManifest> {
    let trimmed = text.trim_start();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with('<') {
        if let Ok(m) = parse_junit_xml(text) {
            return Some(m);
        }
    }
    if trimmed.starts_with('{') {
        if trimmed.contains("\"testNodes\"") {
            if let Ok(m) = parse_xcresult_json(text) {
                if !m.is_empty() {
                    return Some(m);
                }
            }
        }
        if let Ok(m) = parse_swarm_jsonl(text) {
            return Some(m);
        }
        if let Some(m) = parse_cargo_output(text) {
            return Some(m);
        }
        if let Some(m) = parse_go_output(text) {
            return Some(m);
        }
    }
    if let Ok(m) = parse_swarm_jsonl(text) {
        return Some(m);
    }
    if let Some(m) = parse_cargo_output(text) {
        return Some(m);
    }
    if let Some(m) = parse_swift_stdout(text) {
        return Some(m);
    }
    if let Some(m) = parse_go_output(text) {
        return Some(m);
    }
    if let Some(m) = parse_python_output(text) {
        return Some(m);
    }
    parse_js_tap_output(text)
}

/// Parse `go test -json` or `go test -v` stdout output.
pub fn parse_go_output(input: &str) -> Option<TestManifest> {
    let mut json_manifest = TestManifest::new(ManifestFormat::GoJson);
    let mut saw_go_json = false;
    for line in input.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with('{') {
            continue;
        }
        let Ok(val) = parse_json(trimmed) else {
            continue;
        };
        let Some(action) = val.get("Action").and_then(JsonVal::as_str) else {
            continue;
        };
        let outcome = match action {
            "pass" => TestOutcome::Passed,
            "fail" => TestOutcome::Failed,
            "skip" => TestOutcome::Skipped,
            _ => continue,
        };
        let Some(test_name) = val.get("Test").and_then(JsonVal::as_str) else {
            continue;
        };
        saw_go_json = true;
        let pkg = val.get("Package").and_then(JsonVal::as_str).unwrap_or("");
        let id = TestId::canonical(pkg, test_name);
        let duration_ms = val
            .get("Elapsed")
            .and_then(JsonVal::as_f64)
            .and_then(seconds_to_ms);
        let base_id = strip_parameter_suffix(&id.0);
        json_manifest.insert(
            id,
            TestRecord {
                outcome,
                duration_ms,
                base_id,
                file_hint: None,
            },
        );
    }
    if saw_go_json && !json_manifest.is_empty() {
        return Some(json_manifest);
    }

    let mut manifest = TestManifest::new(ManifestFormat::GoStdout);
    let mut pending = Vec::new();
    let mut flush = |pkg: &str, pending: &mut Vec<(&str, TestRecord)>| {
        for (name, mut record) in pending.drain(..) {
            let id = TestId::canonical(pkg, name);
            record.base_id = strip_parameter_suffix(&id.0);
            manifest.insert(id, record);
        }
    };
    for line in input.lines() {
        let trimmed = line.trim();
        // Go prints the package after its cases. A standalone FAIL is
        // the test binary's status and may precede the package summary.
        let mut fields = trimmed.split_whitespace();
        if let (Some("ok" | "FAIL"), Some(pkg)) = (fields.next(), fields.next()) {
            flush(pkg, &mut pending);
            continue;
        }
        for (prefix, outcome) in [
            ("--- PASS: ", TestOutcome::Passed),
            ("--- FAIL: ", TestOutcome::Failed),
            ("--- SKIP: ", TestOutcome::Skipped),
        ] {
            if let Some(rest) = trimmed.strip_prefix(prefix) {
                let (name, duration_ms) = match rest.rfind('(') {
                    Some(open) => (
                        rest[..open].trim(),
                        parse_duration_str_ms(rest[open + 1..].trim_end_matches(')')),
                    ),
                    None => (rest.trim(), None),
                };
                if !name.is_empty() {
                    let mut record = TestRecord::new(outcome);
                    record.duration_ms = duration_ms;
                    pending.push((name, record));
                }
            }
        }
    }
    flush("", &mut pending);
    (!manifest.is_empty()).then_some(manifest)
}

/// Parse `pytest -v` and `python -m unittest -v` stdout lines.
pub fn parse_python_output(input: &str) -> Option<TestManifest> {
    let mut manifest = TestManifest::new(ManifestFormat::PythonStdout);
    for line in input.lines() {
        let trimmed = line.trim();
        // 1) pytest -v: `tests/test_calc.py::TestSuite::test_ok PASSED [ 25%]`
        if trimmed.contains("::") {
            let body = trimmed
                .strip_suffix("%]")
                .and_then(|s| s.rsplit_once('['))
                .filter(|(body, pct)| {
                    let digits = pct.trim_start();
                    body.ends_with(char::is_whitespace)
                        && !digits.is_empty()
                        && digits.bytes().all(|b| b.is_ascii_digit())
                })
                .map_or(trimmed, |(body, _)| body.trim_end());
            for (suffix, outcome) in [
                (" PASSED", TestOutcome::Passed),
                (" FAILED", TestOutcome::Failed),
                (" ERROR", TestOutcome::Failed),
                (" SKIPPED", TestOutcome::Skipped),
                (" XFAIL", TestOutcome::Passed),
                (" XPASS", TestOutcome::Failed),
            ] {
                let raw_id = body.strip_suffix(suffix).or_else(|| {
                    if outcome != TestOutcome::Skipped {
                        return None;
                    }
                    // pytest may append a parenthesized reason before the progress marker.
                    let (id, _) = body.strip_suffix(')')?.rsplit_once(" SKIPPED (")?;
                    Some(id)
                });
                if let Some(raw_id) = raw_id {
                    let id_str = raw_id.trim();
                    // Pytest preserves spaces inside the bracketed parameter ID.
                    let node = id_str
                        .split_once('[')
                        .filter(|(prefix, params)| prefix.contains("::") && params.ends_with(']'))
                        .map_or(id_str, |(prefix, _)| prefix);
                    if !node.is_empty() && !node.contains(' ') {
                        let base_id = strip_parameter_suffix(id_str);
                        let file_hint = id_str.split("::").next().map(str::to_owned);
                        manifest.insert(
                            TestId(id_str.to_owned()),
                            TestRecord {
                                outcome,
                                duration_ms: None,
                                base_id,
                                file_hint,
                            },
                        );
                        break;
                    }
                }
            }
        }
        // 2) python -m unittest -v: `test_foo (pkg.TestCls) ... ok` / `FAIL` / `ERROR` / `skipped`
        if let Some((left, right)) = trimmed.rsplit_once(" ... ") {
            let outcome = if right == "ok" || right.starts_with("expected failure") {
                Some(TestOutcome::Passed)
            } else if right == "FAIL" || right == "ERROR" || right.starts_with("unexpected success")
            {
                Some(TestOutcome::Failed)
            } else if right.starts_with("skipped") {
                Some(TestOutcome::Skipped)
            } else {
                None
            };
            if let Some(outcome) = outcome {
                if let Some(open) = left.find('(') {
                    let method = left[..open].trim();
                    let cls = left[open + 1..].trim_end_matches(')').trim();
                    if !method.is_empty() && !cls.is_empty() {
                        let id = TestId::canonical(cls, method);
                        let base_id = strip_parameter_suffix(&id.0);
                        manifest.insert(
                            id,
                            TestRecord {
                                outcome,
                                duration_ms: None,
                                base_id,
                                file_hint: None,
                            },
                        );
                    }
                }
            }
        }
    }
    (!manifest.is_empty()).then_some(manifest)
}

/// Parse `node --test` TAP lines and Jest / Vitest verbose checkmarks.
pub fn parse_js_tap_output(input: &str) -> Option<TestManifest> {
    let mut manifest = TestManifest::new(ManifestFormat::JsTap);
    let mut parents: Vec<(usize, &str)> = Vec::new();
    for line in input.lines() {
        let trimmed = line.trim();
        // A TAP result closes its own header at the same indentation.
        // Only enclosing subtests contribute to the suite name.
        let indent = line.len() - line.trim_start().len();
        if trimmed.is_empty() {
            continue;
        }
        while parents.last().is_some_and(|&(level, _)| level >= indent) {
            parents.pop();
        }
        if let Some(name) = trimmed.strip_prefix("# Subtest: ") {
            parents.push((indent, name.trim()));
            continue;
        }
        // Node TAP: `ok 1 - adds numbers` / `not ok 2 - handles zero`
        if let Some(rest) = trimmed
            .strip_prefix("ok ")
            .map(|r| (TestOutcome::Passed, r))
            .or_else(|| {
                trimmed
                    .strip_prefix("not ok ")
                    .map(|r| (TestOutcome::Failed, r))
            })
        {
            let (base_outcome, tail) = rest;
            let mut parts = tail.split_whitespace();
            if parts
                .next()
                .is_some_and(|n| n.chars().all(|c| c.is_ascii_digit()))
            {
                if let Some((_, name_raw)) = tail.split_once(" - ") {
                    let outcome = if name_raw.contains("# SKIP") || name_raw.contains("# skip") {
                        TestOutcome::Skipped
                    } else {
                        base_outcome
                    };
                    let clean_name = name_raw.split(" # ").next().unwrap_or(name_raw).trim();
                    if !clean_name.is_empty() {
                        let suite = parents
                            .iter()
                            .map(|&(_, name)| name)
                            .collect::<Vec<_>>()
                            .join("::");
                        manifest.insert(
                            TestId::canonical(&suite, clean_name),
                            TestRecord::new(outcome),
                        );
                        continue;
                    }
                }
            }
        }
        // Jest / Vitest: `✓ test name (3 ms)` / `✕ test name` / `× test name` / `○ skipped name`
        for (sym, outcome) in [
            ("✓ ", TestOutcome::Passed),
            ("✔ ", TestOutcome::Passed),
            ("✕ ", TestOutcome::Failed),
            ("× ", TestOutcome::Failed),
            ("✘ ", TestOutcome::Failed),
            ("○ skipped ", TestOutcome::Skipped),
        ] {
            if let Some(rest) = trimmed.strip_prefix(sym) {
                let name = rest
                    .strip_suffix(')')
                    .and_then(|s| s.rsplit_once('('))
                    .filter(|(_, suffix)| {
                        suffix.ends_with("ms") && parse_duration_str_ms(suffix).is_some()
                    })
                    .map_or(rest, |(name, _)| name)
                    .trim();
                if !name.is_empty() {
                    manifest.insert(TestId(name.to_owned()), TestRecord::new(outcome));
                    break;
                }
            }
        }
    }
    (!manifest.is_empty()).then_some(manifest)
}

// ---------------------------------------------------------------------------
// Ratcheting Diff Engine (`TestIdentityGuard`)
// ---------------------------------------------------------------------------

/// Monotonically ratcheting test-identity guard.
///
/// Seeded by the baseline run, ratcheted on every accepted landing, and verified
/// against each candidate with scope-aware (`Full` vs `Narrowed`) soundness.
#[derive(Clone, Debug)]
pub struct TestIdentityGuard {
    baseline: TestManifest,
}

impl Default for TestIdentityGuard {
    fn default() -> Self {
        Self::new()
    }
}

impl TestIdentityGuard {
    pub fn new() -> Self {
        Self {
            baseline: TestManifest::new(ManifestFormat::SwarmJsonl),
        }
    }

    pub fn baseline(&self) -> &TestManifest {
        &self.baseline
    }

    pub fn is_seeded(&self) -> bool {
        !self.baseline.entries.is_empty()
    }

    /// Seed (or reset) the baseline manifest from the initial baseline gate run.
    pub fn seed_baseline(&mut self, manifest: TestManifest) {
        self.baseline = manifest;
    }

    pub fn apply_waiver(&mut self, candidate: &TestManifest, allowed: &BTreeSet<String>) {
        self.baseline.entries.retain(|id, rec| {
            !is_allowed_removal(id, rec, allowed)
                || candidate
                    .entries
                    .get(id)
                    .is_some_and(|r| r.outcome == TestOutcome::Passed)
        });
    }

    /// Monotonically ratchet newly passing test IDs from an accepted landing
    /// into the baseline so subsequent workers cannot delete tests introduced
    /// by earlier workers.
    pub fn ratchet(&mut self, manifest: &TestManifest) {
        for (id, rec) in &manifest.entries {
            if rec.outcome != TestOutcome::Passed {
                continue;
            }
            self.baseline.entries.insert(id.clone(), rec.clone());
        }
    }

    /// Verify `candidate` against the ratcheted baseline under `scope`.
    ///
    /// - On [`GateScope::Full`]: every baseline `Passed` test ID (unless listed
    ///   in `allow_removals`) must appear and pass; missing, newly-skipped, or
    ///   failed tests and empty manifests are rejected.
    /// - On [`GateScope::Narrowed`]: never falsely rejects unrun tests outside
    ///   the narrowed scope. Rejects empty manifests, any `Passed -> Skipped/Failed`
    ///   regression, and any baseline test matching `targets ∪ changed_files`
    ///   that failed to appear and pass.
    pub fn verify_candidate(
        &self,
        candidate: &TestManifest,
        scope: &GateScope,
        allow_removals: &BTreeSet<String>,
    ) -> IdentityVerdict {
        let baseline_passed: Vec<(&TestId, &TestRecord)> = self
            .baseline
            .entries
            .iter()
            .filter(|(_, rec)| rec.outcome == TestOutcome::Passed)
            .collect();

        if baseline_passed.is_empty() {
            return IdentityVerdict::Pass;
        }

        if candidate.entries.is_empty() {
            return IdentityVerdict::Reject(vec![IdentityViolation::EmptyManifest {
                baseline_passed: baseline_passed.len(),
            }]);
        }

        let mut violations = Vec::new();
        match scope {
            GateScope::Full => {
                for (id, base_rec) in baseline_passed {
                    if is_allowed_removal(id, base_rec, allow_removals) {
                        continue;
                    }
                    match candidate.entries.get(id) {
                        None => violations.push(IdentityViolation::MissingTest { id: id.clone() }),
                        Some(cand_rec) => match cand_rec.outcome {
                            TestOutcome::Passed => {}
                            TestOutcome::Skipped => {
                                violations.push(IdentityViolation::NewlySkipped { id: id.clone() });
                            }
                            TestOutcome::Failed | TestOutcome::Unknown => {
                                violations
                                    .push(IdentityViolation::FailedRegression { id: id.clone() });
                            }
                        },
                    }
                }
            }
            GateScope::Narrowed {
                targets,
                changed_files,
            } => {
                let mut flagged = BTreeSet::new();
                // 1) Any baseline Passed test that ran in the narrowed candidate
                //    must not regress to Skipped or Failed.
                for (id, cand_rec) in &candidate.entries {
                    let Some(base_rec) = self.baseline.entries.get(id) else {
                        continue;
                    };
                    if base_rec.outcome != TestOutcome::Passed {
                        continue;
                    }
                    if is_allowed_removal(id, base_rec, allow_removals) {
                        continue;
                    }
                    match cand_rec.outcome {
                        TestOutcome::Passed => {}
                        TestOutcome::Skipped => {
                            flagged.insert(id.clone());
                            violations.push(IdentityViolation::NewlySkipped { id: id.clone() });
                        }
                        TestOutcome::Failed | TestOutcome::Unknown => {
                            flagged.insert(id.clone());
                            violations.push(IdentityViolation::FailedRegression { id: id.clone() });
                        }
                    }
                }

                // 2) Every baseline Passed test belonging to changed_files or
                //    narrowed targets must appear and pass.
                for (id, base_rec) in baseline_passed {
                    if flagged.contains(id) || is_allowed_removal(id, base_rec, allow_removals) {
                        continue;
                    }
                    if matches_narrowed_scope(id, base_rec, targets, changed_files)
                        && !candidate.entries.contains_key(id)
                    {
                        violations.push(IdentityViolation::MissingTest { id: id.clone() });
                    }
                }
            }
        }

        IdentityVerdict::from_violations(violations)
    }
}

fn is_allowed_removal(id: &TestId, rec: &TestRecord, allow_removals: &BTreeSet<String>) -> bool {
    if allow_removals.is_empty() {
        return false;
    }
    if allow_removals.contains(&id.0) {
        return true;
    }
    if let Some(ref base) = rec.base_id {
        if allow_removals.contains(base) {
            return true;
        }
    }
    allow_removals.iter().any(|pat| {
        glob_matches(pat, &id.0)
            || rec
                .file_hint
                .as_deref()
                .is_some_and(|hint| glob_matches(pat, hint))
    })
}

fn matches_narrowed_scope(
    id: &TestId,
    rec: &TestRecord,
    targets: &BTreeSet<String>,
    changed_files: &BTreeSet<String>,
) -> bool {
    if let Some(hint) = rec.file_hint.as_deref() {
        let norm_hint = hint.strip_prefix("./").unwrap_or(hint);
        if changed_files
            .iter()
            .chain(targets.iter())
            .any(|p| paths_refer_to_same(p, norm_hint))
        {
            return true;
        }
    }

    for target in targets {
        if id_matches_token(&id.0, target) {
            return true;
        }
    }

    for changed in changed_files {
        if is_test_file_path(changed) && id_matches_token(&id.0, changed) {
            return true;
        }
    }

    false
}

fn paths_refer_to_same(a: &str, b: &str) -> bool {
    let a = a.strip_prefix("./").unwrap_or(a);
    let b = b.strip_prefix("./").unwrap_or(b);
    a == b || a.ends_with(&format!("/{b}")) || b.ends_with(&format!("/{a}"))
}

fn id_matches_token(test_id: &str, token: &str) -> bool {
    let norm = token.strip_prefix("./").unwrap_or(token).trim();
    if norm.is_empty() {
        return false;
    }
    let stem = file_stem_token(norm);
    let underscore_stem = stem.replace('-', "_");
    let candidates = [norm, stem.as_str(), underscore_stem.as_str()];
    for cand in candidates {
        if cand.is_empty() {
            continue;
        }
        if test_id == cand
            || test_id.starts_with(&format!("{cand}::"))
            || test_id.starts_with(&format!("{cand}."))
            || test_id.contains(&format!("::{cand}::"))
            || test_id.contains(&format!(".{cand}::"))
        {
            return true;
        }
    }
    false
}

fn file_stem_token(path: &str) -> String {
    let base = path.rsplit('/').next().unwrap_or(path);
    let stem = base.rsplit_once('.').map_or(base, |(s, _)| s);
    // Strip `.test` / `.spec` suffix for JS/TS files like `sum.test.ts`.
    stem.strip_suffix(".test")
        .or_else(|| stem.strip_suffix(".spec"))
        .unwrap_or(stem)
        .to_owned()
}

// ---------------------------------------------------------------------------
// Layer 2 O(diff) Hollow-Test Guard
// ---------------------------------------------------------------------------

/// Universal cross-language assertion tokens scanned by Layer 2 diff guard.
pub const DEFAULT_ASSERTION_TOKENS: &[&str] = &[
    "XCTAssert",
    "XCTFail",
    "XCTUnwrap",
    "#expect(",
    "#require(",
    "Issue.record(",
    "assert",
    "expect(",
    "require.",
    "t.Error",
    "t.Fatal",
    "fail(",
];

/// Return true if `path` matches common test-file naming conventions across
/// Swift, Rust, Python, JS/TS, Go, Java/Kotlin, and generic layouts.
pub fn is_test_file_path(path: &str) -> bool {
    swarm_syntax::is_test_path(path)
}

/// Layer 2 O(diff) language-agnostic hollow-test guard.
///
/// Scans test files and inline Rust tests visible in the supplied hunks,
/// respecting `allow_test_changes`.
/// - Rejects net assertion deletion (`removed > added`).
/// - Rejects tautological added stubs (`XCTAssertTrue(true)`, `#expect(true)`,
///   `assert(true)`, `expect(true).toBe(true)`, etc.) and does NOT credit them
///   toward added assertions.
/// - Permits expected-value updates (net assertion delta `0`).
pub fn check_test_diff_assertion_balance(
    unified_diff: &str,
    allow_test_changes: &BTreeSet<String>,
    extra_assertion_tokens: &[String],
) -> IdentityVerdict {
    check_assertions_with_blobs(
        unified_diff,
        allow_test_changes,
        extra_assertion_tokens,
        None,
    )
    .expect("diff-only checks never read blobs")
}

type BlobReader<'a> = &'a dyn Fn(&str) -> io::Result<String>;

// Each side has independent lexical context and one-based line numbers.
struct AssertionSource {
    masked: String,
    starts: Vec<usize>,
    inline: Option<BTreeSet<usize>>,
    generic: bool,
}

impl AssertionSource {
    fn new(path: &str, source: &str) -> Self {
        // Unknown extensions leave quotes untouched. Use the JS lexer for
        // generic quoted strings and C-style comments in other test suites.
        let generic = swarm_syntax::non_code_spans("\"\"", path).next().is_none();
        let masked =
            swarm_syntax::mask_non_code(source, if generic { "fallback.js" } else { path });
        let inline = (!is_test_file_path(path)).then(|| swarm_syntax::rust_test_line_set(source));
        let mut starts = vec![0];
        starts.extend(masked.match_indices('\n').map(|(i, _)| i + 1));
        Self {
            masked,
            starts,
            inline,
            generic,
        }
    }

    fn line(&self, number: usize) -> Option<&str> {
        if self
            .inline
            .as_ref()
            .is_some_and(|lines| !lines.contains(&number))
        {
            return None;
        }
        let start = *self.starts.get(number.checked_sub(1)?)?;
        let end = self
            .starts
            .get(number)
            .copied()
            .unwrap_or(self.masked.len());
        let code = self.masked[start..end].trim_end_matches(['\r', '\n']);
        let trimmed = code.trim_start();
        if self.generic && (trimmed.starts_with(['#', '*']) || trimmed.starts_with("--")) {
            return None;
        }
        Some(code)
    }
}

fn blob_sources(
    path: &str,
    index: Option<(&str, &str)>,
    read: BlobReader<'_>,
) -> io::Result<[AssertionSource; 2]> {
    let (old, new) =
        index.ok_or_else(|| io::Error::other(format!("missing blob IDs for {path}")))?;
    let classify = |oid: &str| -> io::Result<AssertionSource> {
        if oid.len() != 40 && oid.len() != 64 || !oid.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(io::Error::other(format!("invalid blob ID for {path}")));
        }
        if oid.bytes().all(|b| b == b'0') {
            return Ok(AssertionSource::new(path, ""));
        }
        Ok(AssertionSource::new(path, &read(oid)?))
    };
    Ok([classify(old)?, classify(new)?])
}

fn hunk_sources(path: &str, lines: std::str::Lines<'_>) -> [AssertionSource; 2] {
    // Without a repository only the visible context is available.
    let mut sides = [String::new(), String::new()];
    for row in lines {
        let side = match row.as_bytes().first() {
            Some(b' ') => 0..2,
            Some(b'-') => 0..1,
            Some(b'+') => 1..2,
            Some(b'\\') => continue,
            _ => break,
        };
        for source in &mut sides[side] {
            source.push_str(&row[1..]);
            source.push('\n');
        }
    }
    sides.map(|s| AssertionSource::new(path, &s))
}

pub fn check_assertions_with_blobs(
    unified_diff: &str,
    allow_test_changes: &BTreeSet<String>,
    extra_assertion_tokens: &[String],
    read_blob: Option<BlobReader<'_>>,
) -> io::Result<IdentityVerdict> {
    let mut tokens: Vec<&str> = DEFAULT_ASSERTION_TOKENS.to_vec();
    for extra in extra_assertion_tokens {
        let t = extra.trim();
        if !t.is_empty() && !tokens.contains(&t) {
            tokens.push(t);
        }
    }

    let mut violations = Vec::new();
    let mut current_file: Option<String> = None;
    let mut in_hunk = false;
    let mut removed_assertions = 0usize;
    let mut added_assertions = 0usize;

    let flush_file =
        |file: &Option<String>, removed: usize, added: usize, out: &mut Vec<IdentityViolation>| {
            if let Some(path) = file {
                if removed > added {
                    out.push(IdentityViolation::AssertionNetDeletion {
                        file: path.clone(),
                        removed,
                        added,
                    });
                }
            }
        };

    let mut index = None;
    let mut sources = None;
    let mut positions = [0; 2];
    let mut lines = unified_diff.lines();
    while let Some(line) = lines.next() {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            flush_file(
                &current_file,
                removed_assertions,
                added_assertions,
                &mut violations,
            );
            current_file = parse_diff_git_b_path(rest);
            index = None;
            sources = None;
            in_hunk = false;
            removed_assertions = 0;
            added_assertions = 0;
            continue;
        }
        if !in_hunk {
            if let Some(rest) = line.strip_prefix("index ") {
                index = rest
                    .split_whitespace()
                    .next()
                    .and_then(|s| s.split_once(".."));
            } else if let Some(rest) = line
                .strip_prefix("+++ ")
                .or_else(|| line.strip_prefix("--- "))
            {
                if let Some(path) = normalize_diff_header_path(rest) {
                    current_file = Some(path);
                }
            }
        }
        let Some(ref path) = current_file else {
            continue;
        };
        if let Some(header) = line.strip_prefix("@@ ") {
            in_hunk = true;
            if is_allowed_test_change(path, allow_test_changes)
                || (!is_test_file_path(path) && !path.ends_with(".rs"))
            {
                current_file = None;
                continue;
            }
            if let Some(read) = read_blob.filter(|_| index.is_some() || !is_test_file_path(path)) {
                if sources.is_none() {
                    sources = Some(blob_sources(path, index, read)?);
                }
                let mut ranges = header.split_whitespace();
                for pos in &mut positions {
                    *pos = ranges
                        .next()
                        .and_then(|s| s.get(1..)?.split(',').next()?.parse::<usize>().ok())
                        .ok_or_else(|| io::Error::other(format!("invalid hunk for {path}")))?;
                }
            } else {
                sources = Some(hunk_sources(path, lines.clone()));
                positions = [1, 1];
            }

            continue;
        }
        let Some(sides) = &sources else { continue };
        let side = match line.as_bytes().first() {
            Some(b'-') => 0,
            Some(b'+') => 1,
            Some(b' ') => {
                positions[0] += 1;
                positions[1] += 1;
                continue;
            }
            _ => continue,
        };
        let number = positions[side];
        positions[side] += 1;
        let Some(code) = sides[side].line(number) else {
            continue;
        };
        if side == 0 {
            removed_assertions += count_assertion_tokens(code, &tokens);
        } else if is_tautological_assertion(code) {
            violations.push(IdentityViolation::TautologicalAssertion {
                file: path.clone(),
                line: line[1..].trim().to_owned(),
            });
        } else {
            added_assertions += count_assertion_tokens(code, &tokens);
        }
    }

    flush_file(
        &current_file,
        removed_assertions,
        added_assertions,
        &mut violations,
    );

    Ok(IdentityVerdict::from_violations(violations))
}

fn parse_diff_git_b_path(rest: &str) -> Option<String> {
    // Format: `a/path/to/file b/path/to/file` (possibly quoted).
    let b_part = rest.rsplit_once(" b/")?.1;
    let cleaned = b_part.trim().trim_matches('"');
    let path = cleaned.strip_prefix("b/").unwrap_or(cleaned);
    (!path.is_empty()).then(|| path.to_owned())
}

fn normalize_diff_header_path(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_matches('"');
    if trimmed == "/dev/null" {
        return None;
    }
    let path = trimmed
        .strip_prefix("b/")
        .or_else(|| trimmed.strip_prefix("a/"))
        .unwrap_or(trimmed);
    (!path.is_empty()).then(|| path.to_owned())
}

fn is_allowed_test_change(path: &str, allow_test_changes: &BTreeSet<String>) -> bool {
    if allow_test_changes.is_empty() {
        return false;
    }
    if allow_test_changes.contains(path) {
        return true;
    }
    allow_test_changes.iter().any(|pat| glob_matches(pat, path))
}

// Input is masked, preserving byte offsets for custom assertion tokens.
fn count_assertion_tokens(line: &str, tokens: &[&str]) -> usize {
    let bytes = line.as_bytes();
    let mut count = 0usize;
    let mut i = 0usize;

    while i < bytes.len() {
        let prev_is_ident = i > 0 && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
        if !prev_is_ident {
            // The byte cursor can be inside a multibyte character.
            let tail = &bytes[i..];
            if let Some(matched) = tokens.iter().find(|tok| token_matches_at(tail, tok)) {
                count += 1;
                i += matched.len();
                continue;
            }
        }
        i += 1;
    }
    count
}

fn token_matches_at(tail: &[u8], tok: &str) -> bool {
    if !tail.starts_with(tok.as_bytes()) {
        return false;
    }
    // For bare `assert`, require word boundary or assertion-style continuation
    // (`assert(`, `assert `, `assert!(`, `assert_eq`, `assertEqual`, etc.) so
    // identifiers like `assertion_count` or `reassert` do not false-match.
    if tok == "assert" {
        let Some(next) = tail.get(tok.len()) else {
            return true;
        };
        return matches!(
            *next,
            b'(' | b'!' | b'_' | b' ' | b'\t' | b'.' | b'A'..=b'Z'
        );
    }
    true
}

fn is_tautological_assertion(line: &str) -> bool {
    let trimmed = line.trim();
    // Collapse ASCII whitespace for canonical pattern matching.
    let compact: String = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
    let lower = compact.to_ascii_lowercase();

    const EXACT_TAUTOLOGIES: &[&str] = &[
        "xctasserttrue(true)",
        "xctassert(true)",
        "xctassertfalse(false)",
        "xctassertequal(true,true)",
        "xctassertequal(false,false)",
        "xctassertequal(1,1)",
        "xctassertequal(0,0)",
        "#expect(true)",
        "#require(true)",
        "assert(true)",
        "assert!(true)",
        "assert_eq!(true,true)",
        "assert_eq!(false,false)",
        "assert_eq!(1,1)",
        "assert_eq!(0,0)",
        "expect(true).tobe(true)",
        "expect(true).toequal(true)",
        "expect(true).tobetruthy()",
        "expect(1).tobe(1)",
        "expect(1).toequal(1)",
        "self.asserttrue(true)",
        "self.assertfalse(false)",
        "self.assertequal(1,1)",
        "self.assertequal(true,true)",
    ];

    if EXACT_TAUTOLOGIES.iter().any(|pat| lower.contains(pat)) {
        return true;
    }

    // Python bare `assert True` / `assert 1 == 1` (case-sensitive / space-delimited).
    let single_spaced: String = trimmed.split_whitespace().collect::<Vec<_>>().join(" ");
    let ss_lower = single_spaced.to_ascii_lowercase();
    matches!(
        ss_lower.as_str(),
        "assert true" | "assert true;" | "assert 1 == 1" | "assert 1==1" | "assert true == true"
    ) || ss_lower.starts_with("assert true,")
        || ss_lower.starts_with("assert true #")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn unique_temp_path(label: &str) -> PathBuf {
        static NONCE: AtomicU64 = AtomicU64::new(0);
        std::env::temp_dir().join(format!(
            "swarm-test-manifest-{label}-{}-{}",
            std::process::id(),
            NONCE.fetch_add(1, Ordering::Relaxed)
        ))
    }

    #[test]
    fn parses_xcresult_json_xctest_and_swift_testing() {
        let raw = r#"{
          "testNodes": [
            {
              "nodeType": "Test Plan",
              "name": "SampleAppPlan",
              "children": [
                {
                  "nodeType": "Unit test bundle",
                  "name": "SampleAppTests",
                  "children": [
                    {
                      "nodeType": "Test Suite",
                      "name": "SalaryCapTests",
                      "children": [
                        {
                          "nodeType": "Test Case",
                          "nodeIdentifier": "SampleAppTests/SalaryCapTests/testHardCap()",
                          "name": "testHardCap()",
                          "result": "Passed",
                          "durationInSeconds": 0.042
                        },
                        {
                          "nodeType": "Test Case",
                          "nodeIdentifier": "SampleAppTests/SalaryCapTests/testLuxuryTax()",
                          "name": "testLuxuryTax()",
                          "result": "Skipped",
                          "durationInSeconds": 0.001
                        },
                        {
                          "nodeType": "Test Case",
                          "nodeIdentifier": "SampleAppTests/SalaryCapTests/testOverflow()",
                          "name": "testOverflow()",
                          "result": "Failed",
                          "durationInSeconds": 0.125
                        }
                      ]
                    },
                    {
                      "nodeType": "Test Suite",
                      "name": "DraftTests",
                      "children": [
                        {
                          "nodeType": "Test Case",
                          "name": "draftOrder(round:)",
                          "result": "Passed",
                          "children": [
                            {
                              "nodeType": "Arguments",
                              "name": "round: 1",
                              "result": "Passed",
                              "durationInSeconds": 0.005
                            },
                            {
                              "nodeType": "Arguments",
                              "name": "round: 2",
                              "result": "Expected Failure",
                              "durationInSeconds": 0.003
                            }
                          ]
                        }
                      ]
                    }
                  ]
                }
              ]
            }
          ]
        }"#;

        let manifest = parse_xcresult_json(raw).unwrap();
        assert_eq!(manifest.format, ManifestFormat::XcresultJson);
        assert_eq!(manifest.len(), 5);

        let hard_cap = manifest
            .entries
            .get(&TestId::from(
                "SampleAppTests::SalaryCapTests::testHardCap()",
            ))
            .unwrap();
        assert_eq!(hard_cap.outcome, TestOutcome::Passed);
        assert_eq!(hard_cap.duration_ms, Some(42));
        assert_eq!(hard_cap.base_id, None);

        let skipped = manifest
            .entries
            .get(&TestId::from(
                "SampleAppTests::SalaryCapTests::testLuxuryTax()",
            ))
            .unwrap();
        assert_eq!(skipped.outcome, TestOutcome::Skipped);

        let failed = manifest
            .entries
            .get(&TestId::from(
                "SampleAppTests::SalaryCapTests::testOverflow()",
            ))
            .unwrap();
        assert_eq!(failed.outcome, TestOutcome::Failed);
        assert_eq!(failed.duration_ms, Some(125));

        let arg1 = manifest
            .entries
            .get(&TestId::from(
                "SampleAppTests::DraftTests::draftOrder(round:)[round: 1]",
            ))
            .unwrap();
        assert_eq!(arg1.outcome, TestOutcome::Passed);
        assert_eq!(
            arg1.base_id.as_deref(),
            Some("SampleAppTests::DraftTests::draftOrder(round:)")
        );

        let arg2 = manifest
            .entries
            .get(&TestId::from(
                "SampleAppTests::DraftTests::draftOrder(round:)[round: 2]",
            ))
            .unwrap();
        assert_eq!(arg2.outcome, TestOutcome::Skipped);
    }

    #[test]
    fn extract_and_cleanup_xcresult_always_removes_bundle_directory() {
        let ok_bundle = unique_temp_path("ok.xcresult");
        fs::create_dir_all(ok_bundle.join("Data")).unwrap();
        fs::write(ok_bundle.join("Data/blob"), "simulated 100MB payload").unwrap();

        let manifest = extract_and_cleanup_xcresult_with(&ok_bundle, |_| {
            Ok(r#"{"testNodes":[{"nodeType":"Test Case","nodeIdentifier":"AppTests/testA","name":"testA","result":"Passed","durationInSeconds":0.01}]}"#.to_owned())
        })
        .unwrap();
        assert_eq!(manifest.len(), 1);
        assert!(
            !ok_bundle.exists(),
            "xcresult bundle must be deleted immediately after extraction"
        );

        let err_bundle = unique_temp_path("err.xcresult");
        fs::create_dir_all(&err_bundle).unwrap();
        let err = extract_and_cleanup_xcresult_with(&err_bundle, |_| {
            Err(io::Error::other("xcresulttool crashed"))
        });
        assert!(err.is_err());
        assert!(
            !err_bundle.exists(),
            "xcresult bundle must be deleted even when xcresulttool fails"
        );
    }

    #[test]
    fn parses_junit_xml_with_entities_skips_and_failures() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
        <!-- comment with <fake/> tag -->
        <testsuites>
          <testsuite name="math" file="tests/test_math.py">
            <testcase classname="math.calc" name="test_add &amp; sub[1]" time="0.015"/>
            <testcase classname="math.calc" name="test_div_zero" time="0.002">
              <failure message="ZeroDivisionError"><![CDATA[<stack>&trace</stack>]]></failure>
            </testcase>
            <testcase classname="math.calc" name="test_slow" time="0.000">
              <skipped message="marked slow"/>
            </testcase>
            <testcase name="test_err" time="0.100">
              <error type="RuntimeError">boom</error>
            </testcase>
          </testsuite>
        </testsuites>"#;

        let m = parse_junit_xml(xml).unwrap();
        assert_eq!(m.format, ManifestFormat::JunitXml);
        assert_eq!(m.len(), 4);

        let add = m
            .entries
            .get(&TestId::from("math.calc::test_add & sub[1]"))
            .unwrap();
        assert_eq!(add.outcome, TestOutcome::Passed);
        assert_eq!(add.duration_ms, Some(15));
        assert_eq!(add.base_id.as_deref(), Some("math.calc::test_add & sub"));
        assert_eq!(add.file_hint.as_deref(), Some("tests/test_math.py"));

        assert_eq!(
            m.entries[&TestId::from("math.calc::test_div_zero")].outcome,
            TestOutcome::Failed
        );
        assert_eq!(
            m.entries[&TestId::from("math.calc::test_slow")].outcome,
            TestOutcome::Skipped
        );
        assert_eq!(
            m.entries[&TestId::from("math::test_err")].outcome,
            TestOutcome::Failed
        );
    }

    #[test]
    fn parses_cargo_stdout_with_binary_prefix_and_cargo_jsonl() {
        let stdout = "\
     Running unittests src/lib.rs (target/debug/deps/crate_a-0123456789abcdef)
running 2 tests
test alpha::works ... ok
test alpha::wip ... ignored, not ready

     Running tests/integration.rs (target/debug/deps/integration-fedcba9876543210)
running 2 tests
test alpha::works ... ok <0.025s>
test alpha::broken ... FAILED
";
        let m = parse_cargo_output(stdout).unwrap();
        assert_eq!(m.format, ManifestFormat::CargoStdout);
        assert_eq!(m.len(), 4);
        assert_eq!(
            m.entries[&TestId::from("crate_a::alpha::works")].outcome,
            TestOutcome::Passed
        );
        assert_eq!(
            m.entries[&TestId::from("crate_a::alpha::works")]
                .file_hint
                .as_deref(),
            Some("src/lib.rs")
        );
        assert_eq!(
            m.entries[&TestId::from("crate_a::alpha::wip")].outcome,
            TestOutcome::Skipped
        );
        assert_eq!(
            m.entries[&TestId::from("integration::alpha::works")].duration_ms,
            Some(25)
        );
        assert_eq!(
            m.entries[&TestId::from("integration::alpha::broken")].outcome,
            TestOutcome::Failed
        );

        let jsonl = "\
Running unittests src/lib.rs (target/debug/deps/swarm_queue-abcdef0123456789)
{\"type\":\"test\",\"event\":\"started\",\"name\":\"foo::bar\"}
{\"type\":\"test\",\"event\":\"ok\",\"name\":\"foo::bar\",\"exec_time\":0.012}
{\"type\":\"test\",\"event\":\"ignored\",\"name\":\"foo::skip\"}
{\"type\":\"test\",\"event\":\"failed\",\"name\":\"foo::bad\"}
";
        let jm = parse_cargo_output(jsonl).unwrap();
        assert_eq!(jm.format, ManifestFormat::CargoJson);
        assert_eq!(jm.len(), 3);
        assert_eq!(
            jm.entries[&TestId::from("swarm_queue::foo::bar")].outcome,
            TestOutcome::Passed
        );
        assert_eq!(
            jm.entries[&TestId::from("swarm_queue::foo::bar")].duration_ms,
            Some(12)
        );
        assert_eq!(
            jm.entries[&TestId::from("swarm_queue::foo::skip")].outcome,
            TestOutcome::Skipped
        );
        assert_eq!(
            jm.entries[&TestId::from("swarm_queue::foo::bad")].outcome,
            TestOutcome::Failed
        );
    }

    #[test]
    fn cargo_same_named_targets_preserve_skips_across_header_order_changes() {
        for json in [false, true] {
            let target = |path: &str, hash: &str, status: &str| {
                let case = if json {
                    format!(r#"{{"type":"test","event":"{status}","name":"tests::smoke"}}"#)
                } else {
                    format!("test tests::smoke ... {status}")
                };
                format!("Running unittests {path} (target/debug/deps/demo-{hash})\n{case}\n")
            };
            let main = target("src/main.rs", "0123456789abcdef", "ok");
            let lib = target("src/lib.rs", "fedcba9876543210", "ok");
            let baseline = parse_cargo_output(&format!("{main}{lib}")).unwrap();
            assert_eq!(baseline.passed_count(), 2);
            let mut guard = TestIdentityGuard::new();
            guard.seed_baseline(baseline);

            let skipped = target("src/lib.rs", "abcdef0123456789", "ignored");
            let candidate = parse_cargo_output(&format!("{skipped}{main}")).unwrap();
            let verdict = guard.verify_candidate(&candidate, &GateScope::Full, &BTreeSet::new());
            assert!(matches!(
                verdict.violations(),
                [IdentityViolation::NewlySkipped { id }]
                    if candidate.entries[id].file_hint.as_deref() == Some("src/lib.rs")
            ));
        }
    }

    #[test]
    fn parses_swift_xctest_and_swift_testing_stdout() {
        let log = "\
Test Suite 'SalaryCapTests' started at 2026-12-10 10:00:00.000
Test Case '-[SampleAppTests.SalaryCapTests testCapEnforced]' passed (0.004 seconds).
Test Case '-[SampleAppTests.SalaryCapTests testPending]' skipped (0.000 seconds).
Test Case '-[SampleAppTests.SalaryCapTests testBroken]' failed (0.120 seconds).
◇ Suite \"TradeEngineTests\" started.
◇ Test \"validates matching salaries\" started.
✔ Test \"validates matching salaries\" passed after 0.003 seconds.
◇ Test \"future trade rule\" skipped.
✘ Test \"rejects over-cap trade\" failed after 0.015 seconds with 1 issue.
✔ Suite \"TradeEngineTests\" passed after 0.020 seconds.
";
        let m = parse_swift_stdout(log).unwrap();
        assert_eq!(m.format, ManifestFormat::SwiftStdout);
        assert_eq!(m.len(), 6);
        assert_eq!(
            m.entries[&TestId::from("SampleAppTests.SalaryCapTests::testCapEnforced")].duration_ms,
            Some(4)
        );
        assert_eq!(
            m.entries[&TestId::from("SampleAppTests.SalaryCapTests::testPending")].outcome,
            TestOutcome::Skipped
        );
        assert_eq!(
            m.entries[&TestId::from("SampleAppTests.SalaryCapTests::testBroken")].outcome,
            TestOutcome::Failed
        );
        assert_eq!(
            m.entries[&TestId::from("TradeEngineTests::validates matching salaries")].outcome,
            TestOutcome::Passed
        );
        assert_eq!(
            m.entries[&TestId::from("TradeEngineTests::validates matching salaries")].duration_ms,
            Some(3)
        );
        assert_eq!(
            m.entries[&TestId::from("TradeEngineTests::future trade rule")].outcome,
            TestOutcome::Skipped
        );
        assert_eq!(
            m.entries[&TestId::from("TradeEngineTests::rejects over-cap trade")].outcome,
            TestOutcome::Failed
        );
    }

    #[test]
    fn full_gate_distinguishes_swift_test_counts_inside_display_names() {
        let kept = r#"✔ Test "imports with 2 test cases" passed after 0.001 seconds."#;
        let removed = r#"✔ Test "imports with 3 test cases" passed after 0.002 seconds."#;
        let mut guard = TestIdentityGuard::new();
        guard.seed_baseline(parse_swift_stdout(&format!("{kept}\n{removed}")).unwrap());
        let candidate = parse_swift_stdout(kept).unwrap();
        assert_eq!(
            guard.verify_candidate(&candidate, &GateScope::Full, &BTreeSet::new()),
            IdentityVerdict::Reject(vec![IdentityViolation::MissingTest {
                id: TestId::from("imports with 3 test cases"),
            }])
        );
    }

    #[test]
    fn swift_strips_only_the_external_test_case_summary() {
        let log = r#"✔ Test "imports with 2 test cases" with 4 test cases passed after 0.003 seconds.
✔ Test exports() with 1 test case passed after 0.001 seconds."#;
        let manifest = parse_swift_stdout(log).unwrap();
        assert!(manifest
            .entries
            .contains_key(&TestId::from("imports with 2 test cases")));
        assert!(manifest.entries.contains_key(&TestId::from("exports()")));
    }

    #[test]
    fn parses_swarm_jsonl_and_auto_resolution_order() {
        let jsonl = "\
{\"id\":\"SuiteA::test_one\",\"outcome\":\"pass\",\"duration_ms\":7,\"file\":\"tests/a.swift\"}
{\"id\":\"SuiteA::test_two\",\"outcome\":\"skip\",\"file\":\"tests/a.swift\"}
";
        let m = parse_swarm_jsonl(jsonl).unwrap();
        assert_eq!(m.format, ManifestFormat::SwarmJsonl);
        assert_eq!(m.passed_count(), 1);
        assert_eq!(m.skipped_count(), 1);
        assert_eq!(
            m.entries[&TestId::from("SuiteA::test_one")]
                .file_hint
                .as_deref(),
            Some("tests/a.swift")
        );

        // `parse_auto` prefers manifest_file over log_text.
        let mf_path = unique_temp_path("manifest.jsonl");
        fs::write(&mf_path, jsonl).unwrap();
        let auto = parse_auto(Some(&mf_path), None, Some("test other::fallback ... ok\n")).unwrap();
        let _ = fs::remove_file(&mf_path);
        assert_eq!(auto.format, ManifestFormat::SwarmJsonl);
        assert!(auto.entries.contains_key(&TestId::from("SuiteA::test_one")));

        // Without manifest file, falls back to log_text.
        let fallback = parse_auto(None, None, Some("test other::fallback ... ok\n")).unwrap();
        assert_eq!(fallback.format, ManifestFormat::CargoStdout);
        assert!(fallback
            .entries
            .contains_key(&TestId::from("other::fallback")));
    }

    #[test]
    fn ratchet_and_narrowed_vs_full_scope_soundness() {
        let mut baseline = TestManifest::new(ManifestFormat::SwarmJsonl);
        baseline.insert(
            TestId::from("SalaryCapTests::test_cap"),
            TestRecord {
                outcome: TestOutcome::Passed,
                duration_ms: Some(10),
                base_id: None,
                file_hint: Some("Tests/SalaryCapTests.swift".into()),
            },
        );
        baseline.insert(
            TestId::from("DraftTests::test_order"),
            TestRecord {
                outcome: TestOutcome::Passed,
                duration_ms: Some(12),
                base_id: None,
                file_hint: Some("Tests/DraftTests.swift".into()),
            },
        );
        baseline.insert(
            TestId::from("LegacyTests::preexisting_skip"),
            TestRecord::new(TestOutcome::Skipped),
        );

        let mut guard = TestIdentityGuard::new();
        guard.seed_baseline(baseline);

        let no_allows = BTreeSet::new();

        // 1. Narrowed fast gate runs ONLY SalaryCapTests -> MUST PASS (DraftTests unrun is OK).
        let mut narrowed_ok = TestManifest::new(ManifestFormat::SwarmJsonl);
        narrowed_ok.insert(
            TestId::from("SalaryCapTests::test_cap"),
            TestRecord::new(TestOutcome::Passed),
        );
        let narrowed_scope = GateScope::Narrowed {
            targets: BTreeSet::from(["SalaryCapTests".to_owned()]),
            changed_files: BTreeSet::from(["Tests/SalaryCapTests.swift".to_owned()]),
        };
        assert_eq!(
            guard.verify_candidate(&narrowed_ok, &narrowed_scope, &no_allows),
            IdentityVerdict::Pass
        );

        // 2. Same narrowed manifest checked under Full scope -> REJECTS missing DraftTests::test_order.
        let full_verdict = guard.verify_candidate(&narrowed_ok, &GateScope::Full, &no_allows);
        assert_eq!(
            full_verdict,
            IdentityVerdict::Reject(vec![IdentityViolation::MissingTest {
                id: TestId::from("DraftTests::test_order")
            }])
        );

        // 3. Narrowed manifest where targeted test was deleted (only another test ran) -> REJECTS.
        let mut narrowed_deleted = TestManifest::new(ManifestFormat::SwarmJsonl);
        narrowed_deleted.insert(
            TestId::from("SalaryCapTests::test_new_only"),
            TestRecord::new(TestOutcome::Passed),
        );
        assert_eq!(
            guard.verify_candidate(&narrowed_deleted, &narrowed_scope, &no_allows),
            IdentityVerdict::Reject(vec![IdentityViolation::MissingTest {
                id: TestId::from("SalaryCapTests::test_cap")
            }])
        );

        // 4. Narrowed manifest where targeted test transitions Passed -> Skipped -> REJECTS.
        let mut narrowed_skipped = TestManifest::new(ManifestFormat::SwarmJsonl);
        narrowed_skipped.insert(
            TestId::from("SalaryCapTests::test_cap"),
            TestRecord::new(TestOutcome::Skipped),
        );
        assert_eq!(
            guard.verify_candidate(&narrowed_skipped, &narrowed_scope, &no_allows),
            IdentityVerdict::Reject(vec![IdentityViolation::NewlySkipped {
                id: TestId::from("SalaryCapTests::test_cap")
            }])
        );

        // 5. Empty manifest rejected on BOTH Narrowed and Full.
        let empty = TestManifest::new(ManifestFormat::SwarmJsonl);
        assert!(!guard
            .verify_candidate(&empty, &narrowed_scope, &no_allows)
            .is_pass());
        assert!(!guard
            .verify_candidate(&empty, &GateScope::Full, &no_allows)
            .is_pass());

        // 6. Ratchet adds newly landed test; later candidate deleting it is rejected.
        let mut landed = TestManifest::new(ManifestFormat::SwarmJsonl);
        landed.insert(
            TestId::from("TradeTests::test_new_rule"),
            TestRecord::new(TestOutcome::Passed),
        );
        guard.ratchet(&landed);

        let mut full_without_ratcheted = TestManifest::new(ManifestFormat::SwarmJsonl);
        full_without_ratcheted.insert(
            TestId::from("SalaryCapTests::test_cap"),
            TestRecord::new(TestOutcome::Passed),
        );
        full_without_ratcheted.insert(
            TestId::from("DraftTests::test_order"),
            TestRecord::new(TestOutcome::Passed),
        );
        assert_eq!(
            guard.verify_candidate(&full_without_ratcheted, &GateScope::Full, &no_allows),
            IdentityVerdict::Reject(vec![IdentityViolation::MissingTest {
                id: TestId::from("TradeTests::test_new_rule")
            }])
        );

        // 7. Explicit allow_removals permits intentional removal.
        let allow = BTreeSet::from(["TradeTests::test_new_rule".to_owned()]);
        assert_eq!(
            guard.verify_candidate(&full_without_ratcheted, &GateScope::Full, &allow),
            IdentityVerdict::Pass
        );
    }

    #[test]
    fn p1_manifest_go_groups_repeated_names_by_trailing_summary() {
        let m = parse_go_output(
            "--- PASS: TestSame (0.01s)\nok  \tpkg/a\t(cached)\n\
             --- SKIP: TestOther (0.00s)\n--- FAIL: TestSame (0.02s)\nFAIL\nFAIL\tpkg/b\t0.02s\n\
             --- PASS: TestSame (0.03s)\n",
        )
        .unwrap();
        assert_eq!(m.len(), 4);
        assert_eq!(
            m.entries[&TestId::from("pkg/a::TestSame")].duration_ms,
            Some(10)
        );
        assert_eq!(
            m.entries[&TestId::from("pkg/b::TestSame")].outcome,
            TestOutcome::Failed
        );
        assert_eq!(
            m.entries[&TestId::from("pkg/b::TestOther")].outcome,
            TestOutcome::Skipped
        );
        assert_eq!(m.entries[&TestId::from("TestSame")].duration_ms, Some(30));
    }

    #[test]
    fn p1_manifest_pytest_retains_parameter_ids_with_or_without_progress() {
        let m = parse_python_output(
            "calc.py::test_sum[1] PASSED\ncalc.py::test_sum[2] FAILED [ 50%]\n\
             calc.py::test_sum[3] SKIPPED [100%]\ncalc.py::test_sum[4] PASSED [1]\n\
             calc.py::test_sum[5] PASSED [abc%]\n",
        )
        .unwrap();
        assert_eq!(m.len(), 3);
        for (n, outcome) in [
            (1, TestOutcome::Passed),
            (2, TestOutcome::Failed),
            (3, TestOutcome::Skipped),
        ] {
            let rec = &m.entries[&TestId(format!("calc.py::test_sum[{n}]"))];
            assert_eq!(rec.outcome, outcome);
            assert_eq!(rec.base_id.as_deref(), Some("calc.py::test_sum"));
        }
    }

    #[test]
    fn narrowed_gate_rejects_pytest_skip_with_reason_outside_targets() {
        let mut guard = TestIdentityGuard::new();
        guard.seed_baseline(
            parse_python_output("math.py::test_sum PASSED\nio.py::test_read[local disk] PASSED\n")
                .unwrap(),
        );
        let scope = GateScope::Narrowed {
            targets: BTreeSet::from(["math.py".to_owned()]),
            changed_files: BTreeSet::new(),
        };
        for progress in ["", " [100%]"] {
            let candidate = parse_python_output(&format!(
                "math.py::test_sum PASSED\nio.py::test_read[local disk] SKIPPED (disk offline){progress}\n"
            ))
            .unwrap();
            assert_eq!(
                guard.verify_candidate(&candidate, &scope, &BTreeSet::new()),
                IdentityVerdict::Reject(vec![IdentityViolation::NewlySkipped {
                    id: TestId::from("io.py::test_read[local disk]"),
                }])
            );
        }
    }

    #[test]
    fn full_gate_detects_missing_pytest_parameter_with_spaces() {
        let baseline = parse_python_output(
            "text.py::test_split[two words] PASSED [ 50%]\n\
             text.py::test_split[two-words] PASSED [100%]\n",
        )
        .unwrap();
        let missing = TestId::from("text.py::test_split[two words]");
        assert_eq!(
            baseline.entries[&missing].base_id.as_deref(),
            Some("text.py::test_split")
        );
        let candidate = parse_python_output("text.py::test_split[two-words] PASSED").unwrap();
        let mut guard = TestIdentityGuard::new();
        guard.seed_baseline(baseline);
        assert_eq!(
            guard.verify_candidate(&candidate, &GateScope::Full, &BTreeSet::new()),
            IdentityVerdict::Reject(vec![IdentityViolation::MissingTest { id: missing }])
        );
    }

    #[test]
    fn p1_manifest_inline_rust_visible_context_and_waiver() {
        let diff = include_str!("fixtures/inline_assertions.diff");
        let result = check_test_diff_assertion_balance(diff, &BTreeSet::new(), &[]);
        assert!(matches!(result.violations(), [
            IdentityViolation::TautologicalAssertion { line, .. },
            IdentityViolation::AssertionNetDeletion { removed: 1, added: 0, .. }
        ] if line.starts_with("mod tests")));
        let allowed = BTreeSet::from(["src/*.rs".to_owned()]);
        assert!(check_test_diff_assertion_balance(diff, &allowed, &[]).is_pass());
    }

    #[test]
    fn p1_manifest_added_and_deleted_rust_files_skip_missing_blobs() {
        let absent = "0".repeat(40);
        let present = "c".repeat(40);
        let diff = format!(
            "diff --git a/src/old.rs b/src/old.rs
index {present}..{absent}
--- a/src/old.rs
+++ /dev/null
@@ -1,2 +0,0 @@
-#[test]
-fn check() {{ assert!(valid); }}
diff --git a/src/new.rs b/src/new.rs
index {absent}..{present}
--- /dev/null
+++ b/src/new.rs
@@ -0,0 +1,2 @@
+#[test]
+fn check() {{ assert!(valid); }}
"
        );
        let read = |oid: &str| {
            assert_eq!(oid, present);
            Ok("#[test]\nfn check() { assert!(valid); }".to_owned())
        };
        let result =
            check_assertions_with_blobs(&diff, &BTreeSet::new(), &[], Some(&read)).unwrap();
        assert!(matches!(
            result.violations(),
            [IdentityViolation::AssertionNetDeletion { file, removed: 1, added: 0 }]
                if file == "src/old.rs"
        ));
    }

    #[test]
    fn p1_manifest_distant_inline_rust_uses_each_blob_and_hunk_offset() {
        let old = "a".repeat(40);
        let new = "b".repeat(40);
        let prefix = format!(
            "#[cfg(test)]\nmod tests {{\nfn check() {{\n{}",
            "    // gap\n".repeat(50)
        );
        let check = |replacement: &str| {
            let diff = format!(
                "diff --git a/src/lib.rs b/src/lib.rs
index {old}..{new} 100644
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -0,0 +1 @@
+fn production() {{ assert!(valid); }}
@@ -53,2 +54,2 @@
     // gap
-    assert!(valid);
+    {replacement}
"
            );
            let read = |oid: &str| {
                if oid == old {
                    Ok(format!("{prefix}    assert!(valid);\n}}\n}}"))
                } else {
                    assert_eq!(oid, new);
                    Ok(format!(
                        "fn production() {{ assert!(valid); }}\n{prefix}    {replacement}\n}}\n}}"
                    ))
                }
            };
            check_assertions_with_blobs(&diff, &BTreeSet::new(), &[], Some(&read)).unwrap()
        };
        assert!(check("assert!(updated);").is_pass());
        assert!(matches!(
            check("return;").violations(),
            [IdentityViolation::AssertionNetDeletion {
                removed: 1,
                added: 0,
                ..
            }]
        ));
        assert!(matches!(
            check(&format!("assert!({});", true)).violations().first(),
            Some(IdentityViolation::TautologicalAssertion { .. })
        ));
    }

    #[test]
    fn p2_assertions_visible_context_masks_literals_and_comments() {
        for (path, open, close) in [
            ("spec/helper.py", "text = r\"\"\"", "\"\"\""),
            ("tests.ts", "const text = `", "`;"),
            ("pkg/x_test.go", "text := `", "`"),
            ("Tests/X.swift", "let text = #\"\"\"", "\"\"\"#"),
            ("tests/x.rs", "let text = br##\"", "\"##;"),
            ("tests/x.rs", "/* outer /* nested */", "*/"),
            ("XTest.java", "/*", "*/"),
        ] {
            let diff = format!(
                include_str!("fixtures/masked.diff"),
                path = path,
                open = open,
                close = close
            );
            let result = check_test_diff_assertion_balance(&diff, &BTreeSet::new(), &[]);
            assert!(
                matches!(
                    result.violations(),
                    [IdentityViolation::AssertionNetDeletion {
                        removed: 1,
                        added: 0,
                        ..
                    }]
                ),
                "{path}: {result:?}"
            );
        }
    }

    #[test]
    fn p2_assertions_blob_context_beyond_hunk_on_each_side() {
        let old = "a".repeat(40);
        let new = "b".repeat(40);
        for (path, prefix, open, close) in [
            ("spec/helpers.ts", "", "const s = `", "`;"),
            (
                "src/lib.rs",
                "#[test]\nfn check() {\n",
                "let s = r#\"",
                "\"#;",
            ),
            ("tests/check.rs", "", "/*", "*/"),
        ] {
            let n = prefix.lines().count() + 1;
            let diff = format!(
                "diff --git a/{path} b/{path}
index {old}..{new}
@@ -{n} +{n} @@
-assert(ok);
+{open}
@@ -{} +{} @@
-work();
+assert(fake);
@@ -{} +{} @@
-finish();
+{close}
",
                n + 5,
                n + 5,
                n + 10,
                n + 10
            );
            let gap = "// gap\n".repeat(4);
            let read = |oid: &str| {
                if oid == old {
                    Ok(format!(
                        "{prefix}assert(ok);\n{gap}work();\n{gap}finish();\n}}"
                    ))
                } else {
                    assert_eq!(oid, new);
                    Ok(format!(
                        "{prefix}{open}\n{gap}assert(fake);\n{gap}{close}\n}}"
                    ))
                }
            };
            let result =
                check_assertions_with_blobs(&diff, &BTreeSet::new(), &[], Some(&read)).unwrap();
            assert!(
                matches!(
                    result.violations(),
                    [IdentityViolation::AssertionNetDeletion {
                        removed: 1,
                        added: 0,
                        ..
                    }]
                ),
                "{path}: {result:?}"
            );
        }
    }

    #[test]
    fn p2_assertions_new_swift_blob_reports_original_line() {
        let new = "a".repeat(40);
        let code = include_str!("fixtures/expect.swift.txt");
        let diff = format!(
            "diff --git a/XTests.swift b/XTests.swift\nindex {}..{new}\n@@ -0,0 +1 @@\n+{code}\n",
            "0".repeat(40)
        );
        let read = |oid: &str| {
            assert_eq!(oid, new);
            Ok(code.to_owned())
        };
        let result =
            check_assertions_with_blobs(&diff, &BTreeSet::new(), &[], Some(&read)).unwrap();
        assert!(matches!(result.violations(), [
            IdentityViolation::TautologicalAssertion {line, ..}
        ] if line == code));
    }

    #[test]
    fn p2_assertions_unicode_custom_tokens_after_masked_bytes() {
        let diff = include_str!("fixtures/unicode.diff");
        let result = check_test_diff_assertion_balance(diff, &BTreeSet::new(), &["確認(".into()]);
        assert!(matches!(
            result.violations(),
            [IdentityViolation::AssertionNetDeletion {
                removed: 2,
                added: 1,
                ..
            }]
        ));
    }

    #[test]
    fn p0_manifests_counts_assertions_after_multibyte_code() {
        assert_eq!(
            count_assertion_tokens(
                "let café = 値(); assert_eq!(café, 値); assert!(ok);",
                DEFAULT_ASSERTION_TOKENS,
            ),
            2
        );
        assert_eq!(count_assertion_tokens("値(); 確認(値)", &["確認("]), 1);
    }

    #[test]
    fn p0_manifests_ignores_quoted_and_commented_assertions_after_multibyte_code() {
        let diff = r#"diff --git a/tests/check.js b/tests/check.js
@@ -1 +1 @@
-測定(); assert(ok); expect(値);
+測定(); log("🐝 \"assert(ok)\" //", 'é expect(値)'); assert(ok); // 値 expect(値)
"#;
        assert_eq!(
            check_test_diff_assertion_balance(diff, &BTreeSet::new(), &[]),
            IdentityVerdict::Reject(vec![IdentityViolation::AssertionNetDeletion {
                file: "tests/check.js".into(),
                removed: 2,
                added: 1,
            }])
        );
    }

    #[test]
    fn layer2_diff_guard_blocks_net_deletions_and_tautologies_but_allows_value_updates() {
        let no_allows = BTreeSet::new();

        // Legitimate expected-value update (net delta = 0) + non-test file change -> PASS.
        let ok_diff = "\
diff --git a/Sources/Cap.swift b/Sources/Cap.swift
--- a/Sources/Cap.swift
+++ b/Sources/Cap.swift
@@ -1,3 +1,2 @@
-assert(oldInvariant)
+let cap = 120
diff --git a/Tests/SalaryCapTests.swift b/Tests/SalaryCapTests.swift
--- a/Tests/SalaryCapTests.swift
+++ b/Tests/SalaryCapTests.swift
@@ -10,3 +10,3 @@
-    XCTAssertEqual(cap.limit, 100)
+    XCTAssertEqual(cap.limit, 120)
-    #expect(cap.isValid)
+    #expect(cap.isValid && cap.limit > 0)
";
        assert_eq!(
            check_test_diff_assertion_balance(ok_diff, &no_allows, &[]),
            IdentityVerdict::Pass
        );

        // Net deletion of assertion in Swift test file -> REJECT.
        let gutted_diff = "\
diff --git a/Tests/SalaryCapTests.swift b/Tests/SalaryCapTests.swift
--- a/Tests/SalaryCapTests.swift
+++ b/Tests/SalaryCapTests.swift
@@ -10,3 +10,1 @@
-    XCTAssertEqual(cap.limit, 100)
-    #expect(cap.isValid)
+    _ = cap.limit
";
        let gutted = check_test_diff_assertion_balance(gutted_diff, &no_allows, &[]);
        assert_eq!(
            gutted,
            IdentityVerdict::Reject(vec![IdentityViolation::AssertionNetDeletion {
                file: "Tests/SalaryCapTests.swift".into(),
                removed: 2,
                added: 0,
            }])
        );

        // Replacing a real assertion with a tautology -> REJECT (both tautology & net deletion).
        let tautology_diff = "\
diff --git a/Tests/SalaryCapTests.swift b/Tests/SalaryCapTests.swift
--- a/Tests/SalaryCapTests.swift
+++ b/Tests/SalaryCapTests.swift
@@ -10,2 +10,2 @@
-    XCTAssertEqual(cap.limit, 100)
+    XCTAssertTrue(true)
-    #expect(cap.isValid)
+    #expect(true)
diff --git a/src/sum.test.ts b/src/sum.test.ts
--- a/src/sum.test.ts
+++ b/src/sum.test.ts
@@ -4,1 +4,2 @@
+    expect(true).toBe(true);
";
        let taut = check_test_diff_assertion_balance(tautology_diff, &no_allows, &[]);
        assert!(!taut.is_pass());
        assert!(taut
            .violations()
            .iter()
            .any(|v| matches!(v, IdentityViolation::TautologicalAssertion { file, .. } if file == "Tests/SalaryCapTests.swift")));
        assert!(taut
            .violations()
            .iter()
            .any(|v| matches!(v, IdentityViolation::TautologicalAssertion { file, .. } if file == "src/sum.test.ts")));
        assert!(taut
            .violations()
            .iter()
            .any(|v| matches!(v, IdentityViolation::AssertionNetDeletion { file, removed: 2, added: 0 } if file == "Tests/SalaryCapTests.swift")));

        // Allowlist bypasses Layer 2 for authorized test refactors.
        let allow = BTreeSet::from(["Tests/SalaryCapTests.swift".to_owned()]);
        assert_eq!(
            check_test_diff_assertion_balance(gutted_diff, &allow, &[]),
            IdentityVerdict::Pass
        );

        // Commented-out assertions do not count as real added assertions.
        let commented_diff = "\
diff --git a/tests/test_cap.py b/tests/test_cap.py
--- a/tests/test_cap.py
+++ b/tests/test_cap.py
@@ -4,1 +4,1 @@
-    assert cap == 100
+    # assert cap == 100
";
        assert_eq!(
            check_test_diff_assertion_balance(commented_diff, &no_allows, &[]),
            IdentityVerdict::Reject(vec![IdentityViolation::AssertionNetDeletion {
                file: "tests/test_cap.py".into(),
                removed: 1,
                added: 0,
            }])
        );

        // Extra custom assertion tokens are respected.
        let custom_diff = "\
diff --git a/pkg/cap_test.go b/pkg/cap_test.go
--- a/pkg/cap_test.go
+++ b/pkg/cap_test.go
@@ -5,1 +5,1 @@
-    checkCap(t, got, 100)
+    _ = got
";
        assert_eq!(
            check_test_diff_assertion_balance(custom_diff, &no_allows, &["checkCap(".into()]),
            IdentityVerdict::Reject(vec![IdentityViolation::AssertionNetDeletion {
                file: "pkg/cap_test.go".into(),
                removed: 1,
                added: 0,
            }])
        );
    }

    #[test]
    fn test_file_path_classifier_avoids_false_positives() {
        for yes in [
            "Tests/SalaryCapTests.swift",
            "Sources/SalaryCapTest.swift",
            "SampleAppTests/Helper.swift",
            "tests/integration.rs",
            "crates/foo/tests/bar.rs",
            "pkg/calc_test.go",
            "src/sum.test.ts",
            "src/sum.spec.tsx",
            "__tests__/app.js",
            "python/test_math.py",
        ] {
            assert!(is_test_file_path(yes), "expected test path: {yes}");
        }

        for no in [
            "Sources/Contest.swift",
            "Sources/Latest.swift",
            "Sources/Attestation.swift",
            "crates/swarm-queue/src/lib.rs",
            "README.md",
        ] {
            assert!(!is_test_file_path(no), "expected non-test path: {no}");
        }
    }

    #[test]
    fn tap_sibling_suites_cannot_mask_skipped_subtests() {
        let tap = "TAP version 13\n# Subtest: reader\n    # Subtest: eof\n    ok 1 - eof\nok 1 - reader\n# Subtest: writer\n    # Subtest: eof\n    ok 1 - eof\nok 2 - writer\n";
        let mut guard = TestIdentityGuard::new();
        guard.seed_baseline(parse_js_tap_output(tap).unwrap());
        let candidate =
            parse_js_tap_output(&tap.replacen("ok 1 - eof", "ok 1 - eof # SKIP", 1)).unwrap();
        assert_eq!(candidate.entries.len(), 4);
        assert_eq!(
            candidate.entries[&TestId::from("writer::eof")].outcome,
            TestOutcome::Passed
        );
        assert_eq!(
            guard.verify_candidate(&candidate, &GateScope::Full, &BTreeSet::new()),
            IdentityVerdict::Reject(vec![IdentityViolation::NewlySkipped {
                id: TestId::from("reader::eof")
            }])
        );
    }

    #[test]
    fn jest_preserves_parenthesized_cases_with_or_without_timings() {
        for timing in ["", " (3 ms)", " (0.5ms)"] {
            let baseline = parse_js_tap_output(&format!(
                "✓ renders (zero items){timing}\n✓ renders (two items){timing}\n"
            ))
            .unwrap();
            let candidate = parse_js_tap_output("✓ renders (two items)\n").unwrap();
            let mut guard = TestIdentityGuard::new();
            guard.seed_baseline(baseline);
            assert_eq!(
                guard.verify_candidate(&candidate, &GateScope::Full, &Default::default()),
                IdentityVerdict::Reject(vec![IdentityViolation::MissingTest {
                    id: TestId::from("renders (zero items)"),
                }])
            );
        }
    }

    #[test]
    fn parses_go_python_js_tap_outputs_out_of_the_box_and_emits_swarm_jsonl() {
        let go_v = "=== RUN   TestAdd\n--- PASS: TestAdd (0.01s)\n=== RUN   TestSub\n--- FAIL: TestSub (0.02s)\nok\texample.com/calc\t0.03s\n";
        let gm = parse_auto(None, None, Some(go_v)).unwrap();
        assert_eq!(gm.format, ManifestFormat::GoStdout);
        assert_eq!(gm.passed_count(), 1);
        assert_eq!(gm.failed_count(), 1);

        let go_json = "{\"Action\":\"pass\",\"Package\":\"pkg/a\",\"Test\":\"TestOne\",\"Elapsed\":0.01}\n{\"Action\":\"skip\",\"Package\":\"pkg/a\",\"Test\":\"TestTwo\"}\n";
        let gj = parse_auto(None, None, Some(go_json)).unwrap();
        assert_eq!(gj.format, ManifestFormat::GoJson);
        assert_eq!(
            gj.entries[&TestId("pkg/a::TestOne".into())].outcome,
            TestOutcome::Passed
        );
        assert_eq!(
            gj.entries[&TestId("pkg/a::TestTwo".into())].outcome,
            TestOutcome::Skipped
        );

        let py = "tests/test_app.py::test_alpha PASSED [ 50%]\ntests/test_app.py::test_beta FAILED [100%]\n";
        let pm = parse_auto(None, None, Some(py)).unwrap();
        assert_eq!(pm.passed_count(), 1);
        assert_eq!(pm.failed_count(), 1);

        let unittest = "test_first (tests.test_calc.CalcTests) ... ok\ntest_second (tests.test_calc.CalcTests) ... FAIL\n";
        let um = parse_auto(None, None, Some(unittest)).unwrap();
        assert_eq!(
            um.entries[&TestId("tests.test_calc.CalcTests::test_first".into())].outcome,
            TestOutcome::Passed
        );

        let tap = "TAP version 13\nok 1 - adds integers\nnot ok 2 - handles overflow\n";
        let tm = parse_auto(None, None, Some(tap)).unwrap();
        assert_eq!(tm.passed_count(), 1);
        assert_eq!(tm.failed_count(), 1);

        let jsonl = um.to_swarm_jsonl();
        let reparsed = parse_swarm_jsonl(&jsonl).unwrap();
        assert_eq!(reparsed.entries.len(), um.entries.len());
    }
}
