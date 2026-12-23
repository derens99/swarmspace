//! Zero-token structured failure compression, scope-drift detection, and loop detection.

use std::collections::{BTreeMap, HashSet};

/// One structured compiler, format, or test failure extracted from raw logs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FailureItem {
    pub kind: String,
    pub location: Option<String>,
    pub test_or_code: Option<String>,
    pub message: String,
}

/// Bounded failure summary rendered into surgical repair prompts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FailureDigest {
    pub summary: String,
    pub items: Vec<FailureItem>,
    pub truncated: bool,
}

fn decode_xml_entities(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

fn attr(s: &str, key: &str) -> Option<String> {
    let needle = format!("{key}=\"");
    let mut offset = 0;
    while let Some(rel) = s[offset..].find(&needle) {
        let start = offset + rel;
        let boundary = start == 0 || s.as_bytes()[start - 1].is_ascii_whitespace();
        let val_start = start + needle.len();
        if boundary {
            let val_end = val_start + s[val_start..].find('"')?;
            return Some(decode_xml_entities(&s[val_start..val_end]));
        }
        offset = val_start;
    }
    None
}

/// Extract `<failure>` and `<error>` entries from JUnit XML output.
pub fn parse_junit_xml(xml: &str) -> Vec<FailureItem> {
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(i) = rest.find("<testcase") {
        rest = &rest[i + 9..];
        let Some(end) = rest.find('>') else {
            break;
        };
        let head = &rest[..end];
        if head.trim_end().ends_with('/') {
            rest = &rest[end + 1..];
            continue;
        }
        let Some(close) = rest[end + 1..].find("</testcase>") else {
            break;
        };
        let body = &rest[end + 1..end + 1 + close];
        let name = attr(head, "name").unwrap_or_default();
        let test = attr(head, "classname")
            .filter(|c| !c.is_empty())
            .map(|c| format!("{c}::{name}"))
            .unwrap_or(name);
        for tag in ["failure", "error"] {
            if let Some(pos) = body.find(&format!("<{tag}")) {
                let after = &body[pos + tag.len() + 1..];
                let Some(tag_end) = after.find('>') else {
                    continue;
                };
                let tag_head = &after[..tag_end];
                let msg = attr(tag_head, "message")
                    .or_else(|| {
                        if tag_head.trim_end().ends_with('/') {
                            None
                        } else {
                            after[tag_end + 1..].find(&format!("</{tag}>")).map(|n| {
                                decode_xml_entities(after[tag_end + 1..tag_end + 1 + n].trim())
                            })
                        }
                    })
                    .unwrap_or_default();
                out.push(FailureItem {
                    kind: tag.into(),
                    location: None,
                    test_or_code: (!test.is_empty()).then(|| test.clone()),
                    message: msg,
                });
            }
        }
        rest = &rest[end + 1 + close + 11..];
    }
    out
}

/// Extract compiler error diagnostics from `cargo ... --message-format=json` lines.
pub fn parse_cargo_json_diagnostics(output: &str) -> Vec<FailureItem> {
    let mut items = Vec::new();
    for line in output.lines() {
        let Ok(json) = crate::json::parse_json(line) else {
            continue;
        };
        if json.get("reason").and_then(|x| x.as_str()) != Some("compiler-message") {
            continue;
        }
        let Some(msg) = json.get("message") else {
            continue;
        };
        if msg.get("level").and_then(|x| x.as_str()) != Some("error") {
            continue;
        }
        let loc = msg
            .get("spans")
            .and_then(|x| x.as_arr())
            .and_then(|spans| {
                spans
                    .iter()
                    .find(|s| s.get("is_primary").and_then(|x| x.as_bool()) == Some(true))
            })
            .and_then(|s| {
                Some(format!(
                    "{}:{}",
                    s.get("file_name")?.as_str()?,
                    s.get("line_start")?.as_u64()?
                ))
            });
        items.push(FailureItem {
            kind: "error".into(),
            location: loc,
            test_or_code: msg
                .get("code")
                .and_then(|x| x.get("code"))
                .and_then(|x| x.as_str())
                .map(str::to_owned),
            message: msg
                .get("message")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .into(),
        });
    }
    items
}

fn extract_colon_location(prefix: &str) -> Option<String> {
    let trimmed = prefix.trim();
    if trimmed.is_empty() || trimmed.contains(' ') {
        return None;
    }
    let parts: Vec<&str> = trimmed.split(':').collect();
    if parts.len() >= 2 && parts[1].chars().all(|c| c.is_ascii_digit()) {
        Some(format!("{}:{}", parts[0], parts[1]))
    } else {
        None
    }
}

/// Extract common compiler, formatter, and test-runner failure lines.
pub fn parse_generic_diagnostics(output: &str) -> Vec<FailureItem> {
    let mut items = Vec::new();
    let mut seen = HashSet::new();
    for raw in output.lines() {
        let s = raw.trim();
        if s.is_empty() {
            continue;
        }
        let parsed: Option<FailureItem> = if let Some(rest) = s.strip_prefix("Diff in ") {
            let loc = rest.trim_end_matches(':').trim().to_owned();
            Some(FailureItem {
                kind: "format".into(),
                location: (!loc.is_empty()).then_some(loc),
                test_or_code: None,
                message: s.to_owned(),
            })
        } else if let Some(name) = s
            .strip_prefix("test ")
            .and_then(|r| r.strip_suffix(" ... FAILED"))
        {
            Some(FailureItem {
                kind: "failure".into(),
                location: None,
                test_or_code: Some(name.trim().to_owned()),
                message: s.to_owned(),
            })
        } else if let Some(rest) = s.strip_prefix("--- FAIL: ") {
            let name = rest.split_whitespace().next().unwrap_or(rest).to_owned();
            Some(FailureItem {
                kind: "failure".into(),
                location: None,
                test_or_code: (!name.is_empty()).then_some(name),
                message: s.to_owned(),
            })
        } else if let Some(name) = s
            .strip_prefix("Test Case '")
            .and_then(|r| r.split_once("' failed").map(|(n, _)| n))
        {
            Some(FailureItem {
                kind: "failure".into(),
                location: None,
                test_or_code: Some(name.to_owned()),
                message: s.to_owned(),
            })
        } else if let Some(rest) = s
            .strip_prefix("✘ Test ")
            .or_else(|| s.strip_prefix("◇ Test "))
        {
            let name = rest.strip_suffix(" failed").unwrap_or(rest).trim();
            Some(FailureItem {
                kind: "failure".into(),
                location: None,
                test_or_code: (!name.is_empty()).then(|| name.to_owned()),
                message: s.to_owned(),
            })
        } else if s.starts_with("Expectation failed:") {
            Some(FailureItem {
                kind: "failure".into(),
                location: None,
                test_or_code: None,
                message: s.to_owned(),
            })
        } else if let Some(ts_pos) = s.find(": error TS") {
            let before = &s[..ts_pos];
            let loc = before
                .split_once('(')
                .map(|(file, line_col)| {
                    let line = line_col.split([',', ')']).next().unwrap_or("");
                    if line.chars().all(|c| c.is_ascii_digit()) && !line.is_empty() {
                        format!("{file}:{line}")
                    } else {
                        file.to_owned()
                    }
                })
                .or_else(|| extract_colon_location(before));
            let after_ts = &s[ts_pos + ": error ".len()..];
            let code = after_ts
                .split(':')
                .next()
                .map(str::trim)
                .filter(|c| !c.is_empty())
                .map(str::to_owned);
            Some(FailureItem {
                kind: "error".into(),
                location: loc,
                test_or_code: code,
                message: s.to_owned(),
            })
        } else if let Some(after) = s.strip_prefix("error[") {
            let code = after
                .split(']')
                .next()
                .filter(|c| !c.is_empty())
                .map(str::to_owned);
            Some(FailureItem {
                kind: "error".into(),
                location: None,
                test_or_code: code,
                message: s.to_owned(),
            })
        } else if let Some(err_at) = s.find(": error:") {
            let loc = extract_colon_location(&s[..err_at]);
            Some(FailureItem {
                kind: "error".into(),
                location: loc,
                test_or_code: None,
                message: s.to_owned(),
            })
        } else if let Some(rest) = s.strip_prefix("FAILED ") {
            let test_name = rest.split_whitespace().next().unwrap_or(rest).to_owned();
            Some(FailureItem {
                kind: "failure".into(),
                location: None,
                test_or_code: (!test_name.is_empty()).then_some(test_name),
                message: s.to_owned(),
            })
        } else if s.starts_with("error: ")
            || (s.starts_with("thread '") && s.contains("panicked at"))
            || (raw.starts_with("E   ") && s.contains("assert"))
            || ["AssertionError", "SyntaxError", "TypeError"]
                .iter()
                .any(|x| s.contains(x))
        {
            Some(FailureItem {
                kind: "diagnostic".into(),
                location: None,
                test_or_code: None,
                message: s.to_owned(),
            })
        } else {
            None
        };

        if let Some(item) = parsed {
            if seen.insert(s.to_owned()) {
                items.push(item);
            }
        }
    }
    items
}

fn cap_head(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.into();
    }
    let mut end = max_bytes;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].into()
}

fn cap_tail(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.into();
    }
    let mut start = s.len() - max_bytes;
    while !s.is_char_boundary(start) {
        start += 1;
    }
    s[start..].into()
}

impl FailureDigest {
    pub fn to_json(&self) -> String {
        let items = self
            .items
            .iter()
            .map(|i| {
                format!(
                    "{{\"kind\":\"{}\",\"location\":{},\"test_or_code\":{},\"message\":\"{}\"}}",
                    crate::json::json_escape(&i.kind),
                    i.location
                        .as_ref()
                        .map(|s| format!("\"{}\"", crate::json::json_escape(s)))
                        .unwrap_or_else(|| "null".into()),
                    i.test_or_code
                        .as_ref()
                        .map(|s| format!("\"{}\"", crate::json::json_escape(s)))
                        .unwrap_or_else(|| "null".into()),
                    crate::json::json_escape(&i.message)
                )
            })
            .collect::<Vec<_>>()
            .join(",");
        format!(
            "{{\"summary\":\"{}\",\"truncated\":{},\"items\":[{}]}}",
            crate::json::json_escape(&self.summary),
            self.truncated,
            items
        )
    }
    /// Render a surgical repair brief strictly capped at `max_bytes` on a UTF-8 boundary.
    pub fn render_repair_brief(&self, max_bytes: usize) -> String {
        let mut out = self.summary.clone();
        for item in &self.items {
            let code_part = item
                .test_or_code
                .as_ref()
                .map(|c| format!(" [{c}]"))
                .unwrap_or_default();
            let loc_part = item
                .location
                .as_ref()
                .map(|l| format!(" at {l}"))
                .unwrap_or_default();
            out.push_str(&format!(
                "\n{}{code_part}{loc_part}: {}",
                item.kind, item.message
            ));
        }
        cap_head(&out, max_bytes)
    }
}

/// Extract a bounded [`FailureDigest`] from raw test/compiler logs.
pub fn extract_failure_digest(
    raw_output: &str,
    max_items: usize,
    max_bytes: usize,
) -> FailureDigest {
    let mut items = parse_junit_xml(raw_output);
    items.extend(parse_cargo_json_diagnostics(raw_output));
    items.extend(parse_generic_diagnostics(raw_output));
    let truncated = items.len() > max_items || raw_output.len() > max_bytes;
    items.truncate(max_items);
    let summary = if items.is_empty() {
        cap_tail(raw_output, max_bytes)
    } else {
        format!("{} failure(s)", items.len())
    };
    FailureDigest {
        summary,
        items,
        truncated,
    }
}

/// Classification of worker edits relative to assigned paths.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScopeDriftReport {
    pub in_scope: Vec<String>,
    pub out_of_scope: Vec<String>,
    pub drifted: bool,
}

fn norm(s: &str) -> &str {
    s.strip_prefix("./").unwrap_or(s)
}

/// Classify `touched_paths` against `allowed_paths` (`dir/` entries match prefixes).
pub fn check_scope_drift(allowed_paths: &[String], touched_paths: &[String]) -> ScopeDriftReport {
    let (mut inside, mut outside) = (Vec::new(), Vec::new());
    for p in touched_paths {
        if allowed_paths.iter().any(|a| {
            let a = norm(a);
            let p = norm(p);
            if a.ends_with('/') {
                p.starts_with(a)
            } else {
                p == a
            }
        }) {
            inside.push(p.clone());
        } else {
            outside.push(p.clone());
        }
    }
    let drifted = !outside.is_empty();
    ScopeDriftReport {
        in_scope: inside,
        out_of_scope: outside,
        drifted,
    }
}

/// Tracks repeated identical command failures to break runaway loops early.
#[derive(Clone, Debug)]
pub struct LoopDetector {
    threshold: usize,
    counts: BTreeMap<String, usize>,
}

impl LoopDetector {
    /// Create a detector that trips once an identical failure repeats `threshold` times (min 2).
    pub fn new(threshold: usize) -> Self {
        Self {
            threshold: threshold.max(2),
            counts: BTreeMap::new(),
        }
    }

    /// Record a failed command; returns `true` once `threshold` is reached.
    pub fn record_failure(&mut self, command: &str, exit_code: i32, signature: &str) -> bool {
        let k = format!("{command}\0{exit_code}\0{signature}");
        let n = self.counts.entry(k).or_default();
        *n += 1;
        *n >= self.threshold
    }

    pub fn has_repeated_failure(&self) -> bool {
        self.counts.values().any(|&count| count >= 2)
    }

    /// Clear recorded counts.
    pub fn reset(&mut self) {
        self.counts.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repair_digest_swift_failures() {
        let items = parse_generic_diagnostics("✘ Test suite.testOne() failed\n◇ Test suite.testTwo() failed\nExpectation failed: value == 1\nTest Case 'Suite.testThree' failed (0.0 seconds)");
        assert_eq!(items.len(), 4);
        assert_eq!(items[0].test_or_code.as_deref(), Some("suite.testOne()"));
        assert_eq!(items[1].test_or_code.as_deref(), Some("suite.testTwo()"));
        assert_eq!(items[2].kind, "failure");
        assert_eq!(items[3].test_or_code.as_deref(), Some("Suite.testThree"));
    }

    #[test]
    fn repair_digest_to_json_parses() {
        let digest = FailureDigest {
            summary: "bad \"thing\"".into(),
            truncated: false,
            items: vec![FailureItem {
                kind: "failure".into(),
                location: None,
                test_or_code: Some("test".into()),
                message: "oops".into(),
            }],
        };
        let parsed = crate::json::parse_json(&digest.to_json()).unwrap();
        assert_eq!(
            parsed.get("summary").and_then(|x| x.as_str()),
            Some("bad \"thing\"")
        );
        assert_eq!(
            parsed.get("items").and_then(|x| x.as_arr()).unwrap().len(),
            1
        );
    }

    #[test]
    fn repair_digest_junit_self_closing_and_entities() {
        let xml = concat!(
            r#"<testsuite>"#,
            r#"<testcase classname="suite" name="passes_first" />"#,
            r#"<testcase classname="a" name="b"><failure message="x &amp; y"/></testcase>"#,
            r#"<testcase classname="a" name="c"><error>boom &lt;1&gt;</error></testcase>"#,
            r#"</testsuite>"#
        );
        let items = parse_junit_xml(xml);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].test_or_code.as_deref(), Some("a::b"));
        assert_eq!(items[0].message, "x & y");
        assert_eq!(items[1].test_or_code.as_deref(), Some("a::c"));
        assert_eq!(items[1].message, "boom <1>");
    }

    #[test]
    fn repair_digest_cargo_json_and_render_with_code() {
        let jsonl = r#"{"reason":"compiler-message","message":{"code":{"code":"E0425"},"level":"error","message":"cannot find value `x`","spans":[{"file_name":"src/lib.rs","line_start":12,"is_primary":true}]}}"#;
        let digest = extract_failure_digest(jsonl, 8, 2048);
        assert_eq!(digest.items.len(), 1);
        assert_eq!(digest.items[0].location.as_deref(), Some("src/lib.rs:12"));
        assert_eq!(digest.items[0].test_or_code.as_deref(), Some("E0425"));
        let brief = digest.render_repair_brief(1024);
        assert!(brief.contains("error [E0425] at src/lib.rs:12: cannot find value `x`"));
    }

    #[test]
    fn repair_digest_fmt_cargo_go_tsc_and_tail_fallback() {
        let log = concat!(
            "Diff in src/main.rs:4:\n",
            "test tests::it_works ... FAILED\n",
            "--- FAIL: TestAuth (0.01s)\n",
            "src/app.ts(10,3): error TS2304: Cannot find name 'x'.\n",
            "FAILED test_x\nFAILED test_x\n"
        );
        let items = parse_generic_diagnostics(log);
        assert_eq!(items.len(), 5);
        assert_eq!(items[0].kind, "format");
        assert_eq!(items[0].location.as_deref(), Some("src/main.rs:4"));
        assert_eq!(items[1].test_or_code.as_deref(), Some("tests::it_works"));
        assert_eq!(items[2].test_or_code.as_deref(), Some("TestAuth"));
        assert_eq!(items[3].test_or_code.as_deref(), Some("TS2304"));
        assert_eq!(items[3].location.as_deref(), Some("src/app.ts:10"));
        assert_eq!(items[4].test_or_code.as_deref(), Some("test_x"));

        // Unstructured output keeps the tail bounded on a UTF-8 boundary.
        let tail_digest = extract_failure_digest("prefix noise\nfinal é tail", 8, 6);
        assert!(tail_digest.items.is_empty());
        assert_eq!(tail_digest.summary, " tail");

        let d = FailureDigest {
            summary: "éé".into(),
            items: vec![],
            truncated: false,
        };
        assert_eq!(d.render_repair_brief(3), "é");
    }

    #[test]
    fn repair_digest_scope_loop() {
        let r = check_scope_drift(&["src/".into()], &["./src/a".into(), "x".into()]);
        assert!(r.drifted);
        assert_eq!(r.in_scope, vec!["./src/a"]);
        assert_eq!(r.out_of_scope, vec!["x"]);
        let mut l = LoopDetector::new(2);
        assert!(!l.record_failure("c", 1, "s"));
        assert!(l.record_failure("c", 1, "s"));
        l.reset();
        assert!(!l.record_failure("c", 1, "s"));
    }
}
