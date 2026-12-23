---
name: repair-digest-and-scope-watchdog
accept: cargo test --locked -p swarm-queue --lib repair_digest:: 2>&1 | grep -q 'test result: ok. [1-9]'
---

Implement zero-token surgical failure compression (JUnit XML, compiler JSON,
and generic diagnostic extraction) plus scope-drift and runaway loop detection
in a new module `crates/swarm-queue/src/repair_digest.rs` and export
`pub mod repair_digest;` in `crates/swarm-queue/src/lib.rs` (placed
alphabetically between `pub mod publish;` and `pub mod review;`).

Requirements (std-only Rust 1.87, zero external crates):
1. Structured Failure Compression:
   - `#[derive(Clone, Debug, PartialEq, Eq)] pub struct FailureItem { pub kind: String, pub location: Option<String>, pub test_or_code: Option<String>, pub message: String }`
   - `#[derive(Clone, Debug, PartialEq, Eq)] pub struct FailureDigest { pub summary: String, pub items: Vec<FailureItem>, pub truncated: bool }`
   - Implement:
     - `pub fn parse_junit_xml(xml: &str) -> Vec<FailureItem>`: std-only parser extracting `<testcase ...>` elements containing `<failure ...>` or `<error ...>`, capturing `classname::name` (or `name`) in `test_or_code` and decoded XML text/message attribute in `message`.
     - `pub fn parse_cargo_json_diagnostics(output: &str) -> Vec<FailureItem>`: parses newline-delimited JSON lines using `crate::mcp::parse_json`, extracting `reason == "compiler-message"` with `level == "error"`, capturing primary span `file_name:line_start` in `location`, `code.code` in `test_or_code`, and `message` in `message`.
     - `pub fn parse_generic_diagnostics(output: &str) -> Vec<FailureItem>`: extracts Rust/C/TS/Python error lines (`error[E...]:`, `file:line:col: error:`, `FAILED <test>`, `thread '...' panicked at ...`, `AssertionError`, `SyntaxError`, `TypeError`), deduplicated while preserving order.
     - `pub fn extract_failure_digest(raw_output: &str, max_items: usize, max_bytes: usize) -> FailureDigest`: tries JUnit XML, Cargo JSON diagnostics, and generic diagnostics (combining or falling back to a bounded tail excerpt if none match), capping to `max_items` and `max_bytes`.
     - `FailureDigest::render_repair_brief(&self, max_bytes: usize) -> String`: formats a concise, surgical failure brief bounded cleanly on UTF-8 char boundaries.
2. Scope-Drift & Runaway Loop Detection:
   - `#[derive(Clone, Debug, PartialEq, Eq)] pub struct ScopeDriftReport { pub in_scope: Vec<String>, pub out_of_scope: Vec<String>, pub drifted: bool }`
   - `pub fn check_scope_drift(allowed_paths: &[String], touched_paths: &[String]) -> ScopeDriftReport`: normalizes leading `./`, classifies each touched path as in-scope (exact match or directory prefix when an allowed path ends with `/`) or out-of-scope.
   - `#[derive(Clone, Debug)] pub struct LoopDetector { threshold: usize, counts: std::collections::BTreeMap<String, usize> }` with `new(threshold: usize)` (minimum 2), `record_failure(&mut self, command: &str, exit_code: i32, signature: &str) -> bool` (returns `true` once the identical failure signature reaches `threshold`), and `reset(&mut self)`.
3. Add thorough unit tests in `crates/swarm-queue/src/repair_digest.rs` covering JUnit XML (including XML entities), Cargo JSON diagnostics, generic compiler/pytest/panic output, `max_bytes` UTF-8 boundary capping, scope-drift classification, and loop detection.

Do not modify or rename any existing tests. Do not run the full test suite;
run `cargo fmt --all`, `sh .swarm/check`, and `sh .swarm/accept` before `sh .swarm/land`.
