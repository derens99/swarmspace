//! Proof-carrying diff-targeted mutation engine, standalone commit-range
//! verification (`swarm verify`), and differential disagreement oracle.
//!
//! Operates strictly on changed source lines using zero external crates,
//! descriptor-safe tree I/O (`worker_git::open_tree`), hardened Git helpers
//! (`process::git_command`), and sandbox-aware command execution
//! (`process::gate_shell`).

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use swarm_workspace::{DiskBudget, SlotLease, SlotPool};

use crate::assist::failing_test_ids;
use crate::config::{repo_id_for, SwarmConfig};
use crate::delegated::{
    build_delegated_env, is_escalation_exit_code, select_gate_command, write_changed_files_file,
    DelegatedEnvInputs, DelegatedGateConfig, DelegatedTier, DEFAULT_ALWAYS_FULL,
};
use crate::intent::{extract_diagnostic, is_source, parse_diff_git_b_path};
use crate::json::json_escape;
use crate::json::{parse_json, JsonVal};
use crate::process::{
    checked, gate_shell, git, git_command, read_git, spawn_in_group, wait_limited, RunContext,
};
use crate::syntax::{non_code_spans, rust_test_line_set};
use crate::test_manifest::{parse_swarm_jsonl, parse_swift_stdout, TestOutcome};
use crate::worker_git;
use swarm_workspace::write_atomic;

pub use swarm_core::policy::{DEFAULT_MIN_KILL_PCT, DEFAULT_MUTATION_BUDGET};

/// Default per-mutant test timeout in seconds.
pub const DEFAULT_PER_MUTANT_TIMEOUT_SECS: u64 = 30;
/// Filename for persisted mutation proof certificates inside a run directory.
pub const PROOF_CERTIFICATE_FILE: &str = "mutation-proof.json";

/// Maximum source file size read from a checkout for mutation (16 MiB).
const MAX_MUTANT_FILE_BYTES: u64 = 16 * 1024 * 1024;
/// Maximum captured stdout/stderr bytes per command invocation (2 MiB).
const MAX_CAPTURED_OUTPUT_BYTES: u64 = 2 * 1024 * 1024;
/// Maximum proof certificate size read back from disk (8 MiB).
const MAX_PROOF_CERT_BYTES: u64 = 8 * 1024 * 1024;

static TEMP_NONCE: AtomicU64 = AtomicU64::new(1);

fn next_temp_dir(prefix: &str) -> PathBuf {
    let nonce = TEMP_NONCE.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!("swarm-{prefix}-{}-{nonce}", std::process::id()))
}

fn create_canonical_temp_dir(prefix: &str) -> io::Result<PathBuf> {
    use std::os::unix::fs::DirBuilderExt;
    let raw = next_temp_dir(prefix);
    fs::DirBuilder::new().mode(0o700).create(&raw)?;
    raw.canonicalize()
}

/// RAII cleanup for an isolated temp directory holding detached checkouts.
pub(crate) struct DetachedCheckoutGuard {
    root: PathBuf,
    trees: Vec<PathBuf>,
}

impl DetachedCheckoutGuard {
    pub(crate) fn directory(&self) -> &Path {
        &self.root
    }
    pub(crate) fn new(prefix: &str) -> io::Result<Self> {
        Ok(Self {
            root: create_canonical_temp_dir(prefix)?,
            trees: Vec::new(),
        })
    }

    pub(crate) fn checkout(
        &mut self,
        repo: &Path,
        name: &str,
        commit: &str,
    ) -> io::Result<PathBuf> {
        let tree = self.root.join(name);
        worker_git::create_detached_checkout(repo, &tree, commit)?;
        self.trees.push(tree.clone());
        Ok(tree)
    }
}

impl Drop for DetachedCheckoutGuard {
    fn drop(&mut self) {
        for tree in &self.trees {
            let _ = worker_git::remove_checkout(tree);
        }
        let _ = worker_git::remove_no_follow(&self.root);
    }
}

/// RAII cleanup for temporary output/stdin files used during command capture.
struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = worker_git::remove_no_follow(&self.0);
    }
}

/// RAII cleanup that restores a mutated file in a checkout even on early error
/// or panic.
struct FileRestoreGuard<'a> {
    tree: &'a Path,
    file: String,
    original: Vec<u8>,
    executable: bool,
    restored: bool,
}

impl<'a> FileRestoreGuard<'a> {
    fn restore_now(&mut self) -> io::Result<()> {
        if self.restored {
            return Ok(());
        }
        self.restored = true;
        let checkout = worker_git::open_tree(self.tree)?;
        match checkout.overwrite(&self.file, &self.original) {
            Ok(()) => Ok(()),
            Err(_) => checkout.write(&self.file, &self.original, self.executable),
        }
    }

    fn restore(mut self) -> io::Result<()> {
        self.restore_now()
    }
}

impl Drop for FileRestoreGuard<'_> {
    fn drop(&mut self) {
        if !self.restored {
            let _ = self.restore_now();
        }
    }
}

// ---------------------------------------------------------------------------
// 1. Types & Config
// ---------------------------------------------------------------------------

pub use swarm_core::policy::MutationMode;

/// Execution environment and delegated-gate configuration for mutation runs
/// and standalone `swarm verify` invocations.
#[derive(Clone, Debug, Default)]
pub struct MutationEnv<'a> {
    /// Extra environment variables (e.g. expanded `[cache.env]` + `[worker.env]`,
    /// such as `SWARM_DERIVED_DATA`, `SWARM_SPMS_DIR`, `PD_BUILD_JOBS`).
    pub extra_env: Option<&'a BTreeMap<String, String>>,
    /// Optional delegated fast/full gate contract so heavy repos (Xcode /
    /// SwiftPM / large Cargo) run `fast_cmd` with `SWARM_CHANGED_FILES_FILE`
    /// and escalate immediately to `full_cmd` on exit code 86 or `always_full`.
    pub delegated: Option<&'a DelegatedGateConfig>,
    /// Optional timeout for escalated full-gate runs (defaults to
    /// `config.per_mutant_timeout`).
    pub full_timeout: Option<Duration>,
    /// Optional timeout for baseline tests in [`verify_range_with_env`].
    pub baseline_timeout: Option<Duration>,
}

/// Resolve the effective per-mutant timeout from an explicit override,
/// `[protect] mutation_timeout_s`, or the repository's calibrated gate timeouts.
pub fn resolve_mutation_timeout(
    explicit_secs: Option<u64>,
    swarm_cfg: Option<&SwarmConfig>,
    test_timeout: Option<Duration>,
    fast_timeout: Option<Duration>,
) -> Duration {
    if let Some(secs) = explicit_secs.filter(|&s| s > 0) {
        return Duration::from_secs(secs);
    }
    if let Some(secs) = swarm_cfg.and_then(|c| c.protect.mutation_timeout_s) {
        if secs > 0 {
            return Duration::from_secs(secs);
        }
    }
    if let Some(cfg) = swarm_cfg {
        let has_fast = cfg
            .gate
            .fast_cmd
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
        if has_fast {
            let secs = fast_timeout
                .map(|d| d.as_secs())
                .unwrap_or(cfg.gate.fast_timeout_s)
                .max(DEFAULT_PER_MUTANT_TIMEOUT_SECS);
            return Duration::from_secs(secs);
        }
        let secs = test_timeout
            .map(|d| d.as_secs())
            .unwrap_or(cfg.gate.timeout_s)
            .max(DEFAULT_PER_MUTANT_TIMEOUT_SECS);
        return Duration::from_secs(secs);
    }
    Duration::from_secs(DEFAULT_PER_MUTANT_TIMEOUT_SECS)
}

/// Build a [`DelegatedGateConfig`] from `swarm.toml` when `[gate] fast_cmd` or
/// custom `always_full` patterns are configured.
pub fn delegated_from_config(cfg: &SwarmConfig, full_cmd: &str) -> Option<DelegatedGateConfig> {
    let fast = cfg
        .gate
        .fast_cmd
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if fast.is_none() && cfg.gate.always_full.is_empty() {
        return None;
    }
    let mut dcfg = DelegatedGateConfig::new(full_cmd);
    if let Some(f) = fast {
        dcfg = dcfg.with_fast_cmd(f);
    }
    if !cfg.gate.always_full.is_empty() {
        for pat in &cfg.gate.always_full {
            if !dcfg.always_full.contains(pat) {
                dcfg.always_full.push(pat.clone());
            }
        }
    } else {
        dcfg.always_full = DEFAULT_ALWAYS_FULL
            .iter()
            .map(|s| (*s).to_owned())
            .collect();
    }
    Some(dcfg)
}

/// Configuration for the diff-targeted mutation engine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MutationConfig {
    pub mode: MutationMode,
    pub budget: usize,
    pub min_kill_pct: u8,
    pub per_mutant_timeout: Duration,
}

impl Default for MutationConfig {
    fn default() -> Self {
        Self {
            mode: MutationMode::Off,
            budget: DEFAULT_MUTATION_BUDGET,
            min_kill_pct: DEFAULT_MIN_KILL_PCT,
            per_mutant_timeout: Duration::from_secs(DEFAULT_PER_MUTANT_TIMEOUT_SECS),
        }
    }
}

/// Atomic single-site mutation operator category.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MutantKind {
    BoundaryFlip,
    EqualityFlip,
    LogicalFlip,
    ArithmeticFlip,
    OverflowGuard,
    ReturnGuard,
    StringTrim,
    ZeroOneLiteral,
}

impl MutantKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::BoundaryFlip => "boundary_flip",
            Self::EqualityFlip => "equality_flip",
            Self::LogicalFlip => "logical_flip",
            Self::ArithmeticFlip => "arithmetic_flip",
            Self::OverflowGuard => "overflow_guard",
            Self::ReturnGuard => "return_guard",
            Self::StringTrim => "string_trim",
            Self::ZeroOneLiteral => "zero_one_literal",
        }
    }

    /// Higher priority mutants are scheduled first when capping to `budget`.
    pub fn priority(&self) -> u8 {
        match self {
            Self::OverflowGuard => 100,
            Self::BoundaryFlip => 95,
            Self::EqualityFlip => 90,
            Self::StringTrim => 85,
            Self::ReturnGuard => 80,
            Self::LogicalFlip => 75,
            Self::ArithmeticFlip => 65,
            Self::ZeroOneLiteral => 55,
        }
    }
}

impl fmt::Display for MutantKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for MutantKind {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim() {
            "boundary_flip" => Ok(Self::BoundaryFlip),
            "equality_flip" => Ok(Self::EqualityFlip),
            "logical_flip" => Ok(Self::LogicalFlip),
            "arithmetic_flip" => Ok(Self::ArithmeticFlip),
            "overflow_guard" => Ok(Self::OverflowGuard),
            "return_guard" => Ok(Self::ReturnGuard),
            "string_trim" => Ok(Self::StringTrim),
            "zero_one_literal" => Ok(Self::ZeroOneLiteral),
            other => Err(format!("unknown mutant kind '{other}'")),
        }
    }
}

/// One concrete, single-line surgical mutation candidate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MutantSpec {
    pub id: String,
    pub file: String,
    pub line: usize,
    pub col: usize,
    pub kind: MutantKind,
    pub before: String,
    pub after: String,
    pub original_line: String,
    pub mutated_line: String,
    pub priority: u8,
}

/// Classification of one executed mutant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MutantStatus {
    Killed,
    Survived,
    Timeout,
    Uncompiled,
    Error,
}

impl MutantStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Killed => "killed",
            Self::Survived => "survived",
            Self::Timeout => "timeout",
            Self::Uncompiled => "uncompiled",
            Self::Error => "error",
        }
    }
}

impl fmt::Display for MutantStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for MutantStatus {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim() {
            "killed" => Ok(Self::Killed),
            "survived" => Ok(Self::Survived),
            "timeout" => Ok(Self::Timeout),
            "uncompiled" => Ok(Self::Uncompiled),
            "error" => Ok(Self::Error),
            other => Err(format!("unknown mutant status '{other}'")),
        }
    }
}

/// Execution result of a single mutant.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MutantOutcome {
    pub spec: MutantSpec,
    pub status: MutantStatus,
    pub elapsed_ms: u64,
    pub killing_tests: Vec<String>,
    pub detail: String,
}

/// Aggregate proof-carrying mutation report for a commit range.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MutationReport {
    pub base: String,
    pub head: String,
    pub total_generated: usize,
    pub tested: usize,
    pub killed: usize,
    pub survived: usize,
    pub timed_out: usize,
    pub uncompiled: usize,
    pub errors: usize,
    pub kill_rate_pct: u8,
    pub outcomes: Vec<MutantOutcome>,
}

/// Compute kill rate excluding uncompiled and errored mutants from the
/// denominator so compiler type errors never falsely inflate kill rate.
pub fn compute_kill_rate_pct(killed: usize, timed_out: usize, survived: usize) -> u8 {
    // Timeouts consume attempts without providing evidence of a kill.
    let effective = killed as u128 + timed_out as u128 + survived as u128;
    ((killed as u128 * 100) / effective.max(1)) as u8
}

impl MutationReport {
    /// Build a report from executed outcomes, deriving all counters and the
    /// exact kill rate percentage.
    pub fn from_outcomes(
        base: String,
        head: String,
        total_generated: usize,
        outcomes: Vec<MutantOutcome>,
    ) -> Self {
        let mut killed = 0usize;
        let mut survived = 0usize;
        let mut timed_out = 0usize;
        let mut uncompiled = 0usize;
        let mut errors = 0usize;
        for outcome in &outcomes {
            match outcome.status {
                MutantStatus::Killed => killed += 1,
                MutantStatus::Survived => survived += 1,
                MutantStatus::Timeout => timed_out += 1,
                MutantStatus::Uncompiled => uncompiled += 1,
                MutantStatus::Error => errors += 1,
            }
        }
        let tested = outcomes.len();
        let kill_rate_pct = compute_kill_rate_pct(killed, timed_out, survived);
        Self {
            base,
            head,
            total_generated,
            tested,
            killed,
            survived,
            timed_out,
            uncompiled,
            errors,
            kill_rate_pct,
            outcomes,
        }
    }

    /// Surviving mutants that the test suite failed to kill.
    pub fn surviving(&self) -> Vec<&MutantOutcome> {
        self.outcomes
            .iter()
            .filter(|o| o.status == MutantStatus::Survived)
            .collect()
    }

    /// Require evidence even when the configured threshold is zero.
    pub fn passes(&self, min_kill_pct: u8) -> bool {
        (self.killed != 0 || self.survived != 0 || self.timed_out != 0)
            && compute_kill_rate_pct(self.killed, self.timed_out, self.survived) >= min_kill_pct
    }

    /// Actionable worker/repair prompt listing every surviving `file:line: before -> after`.
    pub fn format_diagnostic(&self, min_kill_pct: u8) -> String {
        let effective = self.killed + self.timed_out + self.survived;
        if effective == 0 {
            return format!(
                "Mutation gate failed: no effective mutants ({} generated, {} uncompiled, {} errors).",
                self.total_generated, self.uncompiled, self.errors
            );
        }
        if self.passes(min_kill_pct) {
            return format!(
                "Mutation audit passed: {}% kill rate ({} killed, {} timed out, {} survived, {} uncompiled).",
                self.kill_rate_pct, self.killed, self.timed_out, self.survived, self.uncompiled
            );
        }
        let mut out = format!(
            "Mutation gate failed: kill rate {}% ({}/{effective} killed, {} timed out, {} survived; minimum required: {min_kill_pct}%).\n",
            self.kill_rate_pct, self.killed, self.timed_out, self.survived
        );
        let surviving = self.surviving();
        if surviving.is_empty() {
            return out;
        }
        out.push_str(
            "Your test suite still passed when the following code mutations were injected:\n",
        );
        for outcome in surviving {
            let s = &outcome.spec;
            out.push_str(&format!(
                "  - {}:{} [{}]: `{}` -> `{}`\n    original: {}\n    mutated:  {}\n",
                s.file,
                s.line,
                s.kind.as_str(),
                s.before,
                s.after,
                s.original_line.trim(),
                s.mutated_line.trim(),
            ));
        }
        out.push_str(
            "Add targeted tests asserting the exact boundary, error, or return behavior at each surviving site so those mutations fail the test suite.\n",
        );
        out
    }

    /// Deduplicated `(source_file, test_id)` causal sensitivity edges from every
    /// killed mutant's `killing_tests`.
    pub fn causal_test_edges(&self) -> Vec<(String, String)> {
        let mut edges: BTreeSet<(String, String)> = BTreeSet::new();
        for outcome in &self.outcomes {
            if outcome.status != MutantStatus::Killed {
                continue;
            }
            if outcome.spec.file.is_empty() {
                continue;
            }
            for test_id in &outcome.killing_tests {
                let id = test_id.trim();
                if !id.is_empty() {
                    edges.insert((outcome.spec.file.clone(), id.to_owned()));
                }
            }
        }
        edges.into_iter().collect()
    }

    /// Serialize this report to compact JSON.
    pub fn to_json(&self) -> String {
        self.serialize("")
    }

    fn serialize(&self, bindings: &str) -> String {
        let outcomes_json: Vec<String> = self.outcomes.iter().map(outcome_to_json).collect();
        format!(
            "{{{bindings}\"base\":\"{}\",\"head\":\"{}\",\"total_generated\":{},\"tested\":{},\"killed\":{},\"survived\":{},\"timed_out\":{},\"uncompiled\":{},\"errors\":{},\"kill_rate_pct\":{},\"outcomes\":[{}]}}",
            json_escape(&self.base),
            json_escape(&self.head),
            self.total_generated,
            self.tested,
            self.killed,
            self.survived,
            self.timed_out,
            self.uncompiled,
            self.errors,
            self.kill_rate_pct,
            outcomes_json.join(","),
        )
    }

    /// Deserialize a report produced by [`Self::to_json`].
    pub fn from_json(raw: &str) -> io::Result<Self> {
        let root = parse_json(raw).map_err(|err| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("invalid mutation report JSON: {err}"),
            )
        })?;
        let base = req_str(&root, "base")?;
        let head = req_str(&root, "head")?;
        let total_generated = req_usize(&root, "total_generated")?;
        let tested = req_usize(&root, "tested")?;
        let killed = req_usize(&root, "killed")?;
        let survived = req_usize(&root, "survived")?;
        let timed_out = req_usize(&root, "timed_out")?;
        let uncompiled = req_usize(&root, "uncompiled")?;
        let errors = req_usize(&root, "errors")?;
        // Older certificates credited timeouts and empty runs as kills.
        req_u8(&root, "kill_rate_pct")?;
        let kill_rate_pct = compute_kill_rate_pct(killed, timed_out, survived);
        let outcomes_arr = root
            .get("outcomes")
            .and_then(JsonVal::as_arr)
            .ok_or_else(|| invalid_field("outcomes"))?;
        let mut outcomes = Vec::with_capacity(outcomes_arr.len());
        for item in outcomes_arr {
            outcomes.push(outcome_from_json(item)?);
        }
        Ok(Self {
            base,
            head,
            total_generated,
            tested,
            killed,
            survived,
            timed_out,
            uncompiled,
            errors,
            kill_rate_pct,
            outcomes,
        })
    }
}

fn outcome_to_json(o: &MutantOutcome) -> String {
    let tests_json: Vec<String> = o
        .killing_tests
        .iter()
        .map(|t| format!("\"{}\"", json_escape(t)))
        .collect();
    let s = &o.spec;
    format!(
        "{{\"spec\":{{\"id\":\"{}\",\"file\":\"{}\",\"line\":{},\"col\":{},\"kind\":\"{}\",\"before\":\"{}\",\"after\":\"{}\",\"original_line\":\"{}\",\"mutated_line\":\"{}\",\"priority\":{}}},\"status\":\"{}\",\"elapsed_ms\":{},\"killing_tests\":[{}],\"detail\":\"{}\"}}",
        json_escape(&s.id),
        json_escape(&s.file),
        s.line,
        s.col,
        json_escape(s.kind.as_str()),
        json_escape(&s.before),
        json_escape(&s.after),
        json_escape(&s.original_line),
        json_escape(&s.mutated_line),
        s.priority,
        json_escape(o.status.as_str()),
        o.elapsed_ms,
        tests_json.join(","),
        json_escape(&o.detail),
    )
}

fn outcome_from_json(val: &JsonVal) -> io::Result<MutantOutcome> {
    let spec_val = val.get("spec").ok_or_else(|| invalid_field("spec"))?;
    let kind_raw = req_str(spec_val, "kind")?;
    let kind = MutantKind::from_str(&kind_raw).map_err(|err| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("invalid spec.kind: {err}"),
        )
    })?;
    let spec = MutantSpec {
        id: req_str(spec_val, "id")?,
        file: req_str(spec_val, "file")?,
        line: req_usize(spec_val, "line")?,
        col: req_usize(spec_val, "col")?,
        kind,
        before: req_str(spec_val, "before")?,
        after: req_str(spec_val, "after")?,
        original_line: req_str(spec_val, "original_line")?,
        mutated_line: req_str(spec_val, "mutated_line")?,
        priority: req_u8(spec_val, "priority")?,
    };
    let status_raw = req_str(val, "status")?;
    let status = MutantStatus::from_str(&status_raw).map_err(|err| {
        io::Error::new(io::ErrorKind::InvalidData, format!("invalid status: {err}"))
    })?;
    let elapsed_ms = req_u64(val, "elapsed_ms")?;
    let tests_arr = val
        .get("killing_tests")
        .and_then(JsonVal::as_arr)
        .ok_or_else(|| invalid_field("killing_tests"))?;
    let mut killing_tests = Vec::with_capacity(tests_arr.len());
    for item in tests_arr {
        let s = item
            .as_str()
            .ok_or_else(|| invalid_field("killing_tests[]"))?;
        killing_tests.push(s.to_owned());
    }
    let detail = req_str(val, "detail")?;
    Ok(MutantOutcome {
        spec,
        status,
        elapsed_ms,
        killing_tests,
        detail,
    })
}

fn invalid_field(name: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("missing or invalid mutation report field '{name}'"),
    )
}

fn req_str(obj: &JsonVal, key: &str) -> io::Result<String> {
    obj.get(key)
        .and_then(JsonVal::as_str)
        .map(str::to_owned)
        .ok_or_else(|| invalid_field(key))
}

fn req_u64(obj: &JsonVal, key: &str) -> io::Result<u64> {
    obj.get(key)
        .and_then(JsonVal::as_u64)
        .ok_or_else(|| invalid_field(key))
}

fn req_usize(obj: &JsonVal, key: &str) -> io::Result<usize> {
    let v = req_u64(obj, key)?;
    usize::try_from(v).map_err(|_| invalid_field(key))
}

fn req_u8(obj: &JsonVal, key: &str) -> io::Result<u8> {
    let v = req_u64(obj, key)?;
    u8::try_from(v).map_err(|_| invalid_field(key))
}

// ---------------------------------------------------------------------------
// 2. Diff-Line Surgical Mutant Generator
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SourceLang {
    Rust,
    Swift,
    Python,
    JsTs,
    Go,
    Shell,
    CStyle,
}

fn detect_source_lang(path: &str) -> SourceLang {
    let ext = Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "rs" => SourceLang::Rust,
        "swift" => SourceLang::Swift,
        "py" => SourceLang::Python,
        "js" | "jsx" | "ts" | "tsx" | "mjs" | "cjs" | "mts" | "cts" => SourceLang::JsTs,
        "go" => SourceLang::Go,
        "sh" => SourceLang::Shell,
        _ => SourceLang::CStyle,
    }
}

/// True for test, benchmark, or documentation paths that should never be
/// mutated as production logic.
pub fn is_test_source_path(path: &str) -> bool {
    let normalized = path.replace('\\', "/");
    let parts: Vec<&str> = normalized.split('/').filter(|p| !p.is_empty()).collect();
    if parts.is_empty() {
        return false;
    }
    // Check directory components (all except the final filename).
    for dir in &parts[..parts.len().saturating_sub(1)] {
        let lower = dir.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "tests"
                | "test"
                | "__tests__"
                | "spec"
                | "specs"
                | "bench"
                | "benches"
                | "benchmark"
                | "benchmarks"
                | "docs"
                | "doc"
                | "testdata"
                | "fixtures"
        ) || dir.ends_with("Tests")
        {
            return true;
        }
    }
    let file = parts[parts.len() - 1];
    let lower_file = file.to_ascii_lowercase();
    if lower_file.starts_with("test_")
        || lower_file.contains(".test.")
        || lower_file.contains(".spec.")
    {
        return true;
    }
    let stem = Path::new(file)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(file);
    let lower_stem = stem.to_ascii_lowercase();
    lower_stem == "test"
        || lower_stem == "tests"
        || lower_stem.ends_with("_test")
        || lower_stem.ends_with("_tests")
        || lower_stem.ends_with("_spec")
        || stem.ends_with("Tests")
        || stem.ends_with("Test")
        || stem.ends_with("Spec")
}

fn parse_hunk_new_start(line: &str) -> Option<(usize, &str)> {
    let after_at = line.strip_prefix("@@ ")?;
    let plus_idx = after_at.find('+')?;
    let rest = &after_at[plus_idx + 1..];
    let num_end = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    let start = rest[..num_end].parse::<usize>().ok()?;
    let context = rest.find("@@").map_or("", |idx| rest[idx + 2..].trim());
    Some((start, context))
}

fn hunk_context_is_test(lang: SourceLang, context: &str) -> bool {
    let trimmed = context.trim();
    if trimmed.is_empty() {
        return false;
    }
    match lang {
        SourceLang::Rust => {
            trimmed.starts_with("mod tests")
                || trimmed.contains(" mod tests")
                || trimmed.contains("fn test_")
        }
        SourceLang::Python => trimmed.starts_with("def test_") || trimmed.starts_with("class Test"),
        SourceLang::Go => trimmed.starts_with("func Test") || trimmed.starts_with("func Benchmark"),
        SourceLang::Swift => trimmed.contains("func test") || trimmed.contains("XCTestCase"),
        _ => false,
    }
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

// Shell isn't covered by the shared tokenizer. Quotes can span lines,
// and backslashes are literal in single quotes.
fn shell_spans(source: &str) -> impl Iterator<Item = Range<usize>> + '_ {
    let bytes = source.as_bytes();
    let mut i = 0;
    std::iter::from_fn(move || {
        while i < bytes.len() {
            let start = i;
            let mark = bytes[i];
            i += 1;
            match mark {
                b'#' => {
                    while i < bytes.len() && bytes[i] != b'\n' {
                        i += 1;
                    }
                }
                b'\'' | b'"' => {
                    while i < bytes.len() {
                        let c = bytes[i];
                        i += 1;
                        if c == mark {
                            break;
                        }
                        if c == b'\\' && mark == b'"' && i < bytes.len() {
                            i += 1;
                        }
                    }
                }
                b'\\' => {
                    i += 1;
                    continue;
                }
                _ => continue,
            }
            return Some(start..i);
        }
        None
    })
}

fn should_skip_line(trimmed: &str, lang: SourceLang) -> bool {
    if trimmed.is_empty() {
        return true;
    }
    // Comments, docstrings, attributes, annotations, preprocessor directives.
    if trimmed.starts_with("//")
        || trimmed.starts_with("/*")
        || trimmed.starts_with('*')
        || trimmed.starts_with("*/")
        || trimmed.starts_with('#')
        || trimmed.starts_with('@')
        || trimmed.starts_with("\"\"\"")
        || trimmed.starts_with("'''")
    {
        return true;
    }
    // Import / use / mod / package / re-export lines.
    if trimmed.starts_with("use ")
        || trimmed.starts_with("pub use ")
        || trimmed.starts_with("pub(crate) use ")
        || trimmed.starts_with("pub(super) use ")
        || trimmed.starts_with("mod ")
        || trimmed.starts_with("pub mod ")
        || trimmed.starts_with("pub(crate) mod ")
        || trimmed.starts_with("pub(super) mod ")
        || trimmed.starts_with("extern crate ")
        || trimmed.starts_with("import ")
        || trimmed.starts_with("package ")
        || (lang == SourceLang::Python
            && trimmed.starts_with("from ")
            && trimmed.contains(" import "))
        || (lang == SourceLang::JsTs
            && (trimmed.starts_with("export * from ")
                || trimmed.starts_with("export type ")
                || trimmed.starts_with("import{")))
    {
        return true;
    }
    // Logging / debug / trace / print statements.
    let log_prefixes = [
        "println!(",
        "eprintln!(",
        "print!(",
        "eprint!(",
        "dbg!(",
        "log::",
        "tracing::",
        "debug!(",
        "trace!(",
        "info!(",
        "warn!(",
        "error!(",
        "console.log(",
        "console.debug(",
        "console.trace(",
        "console.info(",
        "console.warn(",
        "console.error(",
        "logger.",
        "logging.",
        "print(",
        "fmt.Print",
        "log.Print",
        "NSLog(",
        "os_log(",
    ];
    if log_prefixes.iter().any(|p| trimmed.starts_with(p)) {
        return true;
    }
    let log_substrings = [
        "println!(",
        "eprintln!(",
        "tracing::debug!(",
        "tracing::trace!(",
        "log::debug!(",
        "log::trace!(",
    ];
    log_substrings.iter().any(|s| trimmed.contains(s))
}

fn is_type_or_signature_line(trimmed: &str, lang: SourceLang) -> bool {
    if lang != SourceLang::Rust {
        return false;
    }
    let prefixes = [
        "fn ",
        "pub fn ",
        "pub(crate) fn ",
        "pub(super) fn ",
        "async fn ",
        "pub async fn ",
        "const fn ",
        "pub const fn ",
        "unsafe fn ",
        "pub unsafe fn ",
        "struct ",
        "pub struct ",
        "enum ",
        "pub enum ",
        "trait ",
        "pub trait ",
        "impl ",
        "impl<",
        "where ",
        "type ",
        "pub type ",
    ];
    prefixes.iter().any(|p| trimmed.starts_with(p))
}

fn span_all_code(mask: &[bool], start: usize, end: usize) -> bool {
    end <= mask.len() && start < end && mask[start..end].iter().all(|&m| m)
}

fn word_boundary_before(bytes: &[u8], idx: usize) -> bool {
    idx == 0 || !is_ident_byte(bytes[idx - 1])
}

fn word_boundary_after(bytes: &[u8], end: usize) -> bool {
    end >= bytes.len() || !is_ident_byte(bytes[end])
}

struct LineCtx<'a> {
    file: &'a str,
    line_no: usize,
    line: &'a str,
    lang: SourceLang,
}

impl LineCtx<'_> {
    fn push(
        &self,
        out: &mut Vec<MutantSpec>,
        start: usize,
        end: usize,
        kind: MutantKind,
        after: &str,
    ) {
        let before = &self.line[start..end];
        if before == after {
            return;
        }
        let mutated_line = format!("{}{after}{}", &self.line[..start], &self.line[end..]);
        out.push(MutantSpec {
            id: String::new(),
            file: self.file.to_owned(),
            line: self.line_no,
            col: start + 1,
            kind,
            before: before.to_owned(),
            after: after.to_owned(),
            original_line: self.line.to_owned(),
            mutated_line,
            priority: kind.priority(),
        });
    }
}

fn line_risky_for_arithmetic(line: &str, has_string: bool, lang: SourceLang) -> bool {
    if has_string {
        return true;
    }
    let trimmed = line.trim();
    if is_type_or_signature_line(trimmed, lang) {
        return true;
    }
    let markers = [
        "format!(",
        "&str",
        "String",
        "concat!(",
        "push_str(",
        ".to_string(",
        ".to_owned(",
        "f\"",
        "f'",
    ];
    markers.iter().any(|m| line.contains(m))
}

fn find_receiver_start(bytes: &[u8], mask: &[bool], dot_idx: usize) -> Option<usize> {
    if dot_idx == 0 {
        return None;
    }
    let mut start = dot_idx;
    while start > 0 {
        let prev = bytes[start - 1];
        if mask[start - 1] && (is_ident_byte(prev) || prev == b'.') {
            start -= 1;
        } else {
            break;
        }
    }
    if start == dot_idx || !(bytes[start].is_ascii_alphabetic() || bytes[start] == b'_') {
        return None;
    }
    if start > 0 {
        let before = bytes[start - 1];
        if !matches!(
            before,
            b' ' | b'\t' | b'(' | b',' | b'=' | b'&' | b'|' | b'!' | b'{'
        ) {
            return None;
        }
    }
    Some(start)
}

fn scan_line_mutants(
    ctx: &LineCtx<'_>,
    mask: &[bool],
    has_string: bool,
    out: &mut Vec<MutantSpec>,
) {
    let line = ctx.line;
    let lang = ctx.lang;
    let bytes = line.as_bytes();
    let len = bytes.len();
    let trimmed = line.trim();

    // 1. Overflow-safe method & operator flips (priority 100).
    let overflow_methods: &[(&str, &str)] = &[
        ("saturating_sub", "wrapping_sub"),
        ("checked_sub", "wrapping_sub"),
        ("saturating_add", "wrapping_add"),
        ("checked_add", "wrapping_add"),
        ("saturating_abs", "wrapping_abs"),
        ("saturating_mul", "wrapping_mul"),
        ("saturating_neg", "wrapping_neg"),
    ];
    for &(from, to) in overflow_methods {
        let mut pos = 0usize;
        while let Some(rel) = line[pos..].find(from) {
            let start = pos + rel;
            let end = start + from.len();
            if span_all_code(mask, start, end)
                && word_boundary_before(bytes, start)
                && word_boundary_after(bytes, end)
            {
                ctx.push(out, start, end, MutantKind::OverflowGuard, to);
            }
            pos = end;
        }
    }
    // Swift wrapping arithmetic `&+`, `&-`, `&*`.
    if lang == SourceLang::Swift {
        for &(from, to) in &[("&+", "+"), ("&-", "-"), ("&*", "*")] {
            let mut pos = 0usize;
            while let Some(rel) = line[pos..].find(from) {
                let start = pos + rel;
                let end = start + from.len();
                if span_all_code(mask, start, end) {
                    ctx.push(out, start, end, MutantKind::OverflowGuard, to);
                }
                pos = end;
            }
        }
    }
    // `Math.abs(` -> `(` (JS/TS) and standalone `abs(` -> `(`.
    if lang == SourceLang::JsTs {
        let mut pos = 0usize;
        while let Some(rel) = line[pos..].find("Math.abs(") {
            let start = pos + rel;
            let end = start + "Math.abs(".len();
            if span_all_code(mask, start, end) && word_boundary_before(bytes, start) {
                ctx.push(out, start, end, MutantKind::OverflowGuard, "(");
            }
            pos = end;
        }
    }
    {
        let mut pos = 0usize;
        while let Some(rel) = line[pos..].find("abs(") {
            let start = pos + rel;
            let end = start + "abs(".len();
            let prev_ok = if start == 0 {
                true
            } else {
                let prev = bytes[start - 1];
                !is_ident_byte(prev) && prev != b'.' && prev != b':'
            };
            let before_trimmed = line[..start].trim_end();
            let is_definition = before_trimmed.ends_with("fn")
                || before_trimmed.ends_with("func")
                || before_trimmed.ends_with("def")
                || before_trimmed.ends_with("function");
            let next_not_close = end < len && bytes[end] != b')';
            if span_all_code(mask, start, end) && prev_ok && !is_definition && next_not_close {
                ctx.push(out, start, end, MutantKind::OverflowGuard, "(");
            }
            pos = end;
        }
    }

    // 2. String trim / strip flips (priority 85) preserving static types.
    let trim_rules: &[(&str, &str)] = match lang {
        SourceLang::Rust => &[
            (".trim()", ".trim_matches('\\0')"),
            (".trim_start()", ".trim_start_matches('\\0')"),
            (".trim_end()", ".trim_end_matches('\\0')"),
        ],
        SourceLang::Python => &[
            (".strip()", ".strip('\\0')"),
            (".lstrip()", ".lstrip('\\0')"),
            (".rstrip()", ".rstrip('\\0')"),
        ],
        SourceLang::Swift => &[
            (
                ".trimmingCharacters(in: .whitespacesAndNewlines)",
                ".trimmingCharacters(in: [])",
            ),
            (
                ".trimmingCharacters(in: .whitespaces)",
                ".trimmingCharacters(in: [])",
            ),
        ],
        SourceLang::JsTs => &[
            (".trim()", ".toString()"),
            (".trimStart()", ".toString()"),
            (".trimEnd()", ".toString()"),
        ],
        _ => &[(".strip()", ".strip('\\0')")],
    };
    for &(from, to) in trim_rules {
        let mut pos = 0usize;
        while let Some(rel) = line[pos..].find(from) {
            let start = pos + rel;
            let end = start + from.len();
            if span_all_code(mask, start, end) {
                ctx.push(out, start, end, MutantKind::StringTrim, to);
            }
            pos = end;
        }
    }

    // 3. Return / early-guard flips (priority 80).
    // `if !expr` -> `if expr`
    {
        let mut pos = 0usize;
        while let Some(rel) = line[pos..].find("if !") {
            let start = pos + rel;
            let end = start + "if !".len();
            let target_ok = end < len
                && mask[end]
                && (bytes[end].is_ascii_alphabetic() || bytes[end] == b'_' || bytes[end] == b'(');
            if span_all_code(mask, start, end) && word_boundary_before(bytes, start) && target_ok {
                ctx.push(out, start, end, MutantKind::ReturnGuard, "if ");
            }
            pos = end;
        }
    }
    // Python `if not expr` -> `if expr`
    if lang == SourceLang::Python {
        let mut pos = 0usize;
        while let Some(rel) = line[pos..].find("if not ") {
            let start = pos + rel;
            let end = start + "if not ".len();
            let target_ok = end < len
                && mask[end]
                && (bytes[end].is_ascii_alphabetic() || bytes[end] == b'_' || bytes[end] == b'(');
            if span_all_code(mask, start, end) && word_boundary_before(bytes, start) && target_ok {
                ctx.push(out, start, end, MutantKind::ReturnGuard, "if ");
            }
            pos = end;
        }
    }
    // `return true` <-> `return false`, `return True` <-> `return False`, `return Ok(true)` <-> `return Ok(false)`.
    for &(from, to) in &[
        ("return true", "return false"),
        ("return false", "return true"),
        ("return True", "return False"),
        ("return False", "return True"),
        ("return Ok(true)", "return Ok(false)"),
        ("return Ok(false)", "return Ok(true)"),
    ] {
        let mut pos = 0usize;
        while let Some(rel) = line[pos..].find(from) {
            let start = pos + rel;
            let end = start + from.len();
            let after_ok = if from.ends_with(')') {
                true
            } else {
                word_boundary_after(bytes, end)
            };
            if span_all_code(mask, start, end) && word_boundary_before(bytes, start) && after_ok {
                ctx.push(out, start, end, MutantKind::ReturnGuard, to);
            }
            pos = end;
        }
    }
    // `.is_empty()` and Swift `.isEmpty` flips: `recv.is_empty()` <-> `!recv.is_empty()`.
    for suffix in [".is_empty()", ".isEmpty"] {
        if suffix == ".isEmpty" && lang != SourceLang::Swift {
            continue;
        }
        let mut pos = 0usize;
        while let Some(rel) = line[pos..].find(suffix) {
            let dot = pos + rel;
            let end = dot + suffix.len();
            let end_ok = if suffix.ends_with(')') {
                true
            } else {
                word_boundary_after(bytes, end)
            };
            if span_all_code(mask, dot, end) && end_ok {
                if let Some(recv_start) = find_receiver_start(bytes, mask, dot) {
                    if recv_start > 0 && bytes[recv_start - 1] == b'!' && mask[recv_start - 1] {
                        let repl = &line[recv_start..end];
                        ctx.push(out, recv_start - 1, end, MutantKind::ReturnGuard, repl);
                    } else {
                        let repl = format!("!{}", &line[recv_start..end]);
                        ctx.push(out, recv_start, end, MutantKind::ReturnGuard, &repl);
                    }
                }
            }
            pos = end;
        }
    }

    // 4. Operator token sweep: relational boundaries, equality, logical, arithmetic, 0->1.
    let allow_arith = !line_risky_for_arithmetic(line, has_string, lang);
    let is_sig = is_type_or_signature_line(trimmed, lang);
    let mut bracket_depth = 0usize;
    let mut i = 0usize;
    while i < len {
        if !mask[i] {
            i += 1;
            continue;
        }
        let b = bytes[i];
        if b == b'[' {
            bracket_depth += 1;
            i += 1;
            continue;
        }
        if b == b']' {
            bracket_depth = bracket_depth.saturating_sub(1);
            i += 1;
            continue;
        }

        // Strict JS/TS equality: `===` <-> `!==`
        if i + 3 <= len && span_all_code(mask, i, i + 3) {
            let tri = &bytes[i..i + 3];
            if tri == b"===" {
                ctx.push(out, i, i + 3, MutantKind::EqualityFlip, "!==");
                i += 3;
                continue;
            }
            if tri == b"!==" {
                ctx.push(out, i, i + 3, MutantKind::EqualityFlip, "===");
                i += 3;
                continue;
            }
        }

        // Two-byte operators: `<=`, `>=`, `==`, `!=`, `&&`, `||`, `<<`, `>>`, `->`, `=>`.
        if i + 2 <= len && span_all_code(mask, i, i + 2) {
            let pair = &bytes[i..i + 2];
            match pair {
                b"<<" | b">>" | b"->" | b"=>" => {
                    i += 2;
                    continue;
                }
                b"<=" => {
                    let prev_ok = i == 0 || bytes[i - 1] != b'<';
                    if prev_ok {
                        ctx.push(out, i, i + 2, MutantKind::BoundaryFlip, "<");
                    }
                    i += 2;
                    continue;
                }
                b">=" => {
                    let prev_ok = i == 0 || bytes[i - 1] != b'>';
                    if prev_ok {
                        ctx.push(out, i, i + 2, MutantKind::BoundaryFlip, ">");
                    }
                    i += 2;
                    continue;
                }
                b"==" => {
                    let prev_ok = i == 0 || !matches!(bytes[i - 1], b'=' | b'!' | b'<' | b'>');
                    let next_ok = i + 2 >= len || bytes[i + 2] != b'=';
                    if prev_ok && next_ok {
                        ctx.push(out, i, i + 2, MutantKind::EqualityFlip, "!=");
                    }
                    i += 2;
                    continue;
                }
                b"!=" => {
                    let next_ok = i + 2 >= len || bytes[i + 2] != b'=';
                    if next_ok {
                        ctx.push(out, i, i + 2, MutantKind::EqualityFlip, "==");
                    }
                    i += 2;
                    continue;
                }
                b"&&" => {
                    ctx.push(out, i, i + 2, MutantKind::LogicalFlip, "||");
                    i += 2;
                    continue;
                }
                b"||" => {
                    ctx.push(out, i, i + 2, MutantKind::LogicalFlip, "&&");
                    i += 2;
                    continue;
                }
                _ => {}
            }
        }

        // Single-byte relational `<` -> `<=` and `>` -> `>=` (carefully excluding generics & arrows).
        if !is_sig && matches!(b, b'<' | b'>') {
            let prev = if i > 0 { Some(bytes[i - 1]) } else { None };
            let next = bytes.get(i + 1).copied();
            let spaced = prev.is_some_and(|p| p.is_ascii_whitespace())
                && next.is_some_and(|n| n.is_ascii_whitespace());
            let tight_num = prev.is_some_and(|p| {
                p.is_ascii_lowercase() || p.is_ascii_digit() || matches!(p, b')' | b']' | b'_')
            }) && next.is_some_and(|n| n.is_ascii_digit());
            if (spaced || tight_num)
                && !matches!(prev, Some(b'<' | b'>' | b'-' | b'=' | b':'))
                && !matches!(next, Some(b'=' | b'<' | b'>' | b'-' | b'/'))
            {
                let repl = if b == b'<' { "<=" } else { ">=" };
                ctx.push(out, i, i + 1, MutantKind::BoundaryFlip, repl);
            }
            i += 1;
            continue;
        }

        // Arithmetic flips (` + ` <-> ` - `, ` * ` <-> ` / `) outside string concat.
        if allow_arith && matches!(b, b'+' | b'-' | b'*' | b'/') && i > 0 && i + 1 < len {
            let spaced = bytes[i - 1] == b' ' && bytes[i + 1] == b' ';
            if spaced && span_all_code(mask, i - 1, i + 2) {
                let left_non_ws = line[..i - 1]
                    .bytes()
                    .rev()
                    .find(|c| !c.is_ascii_whitespace());
                let right_slice = line[i + 2..].trim_start();
                let right_first = right_slice.as_bytes().first().copied();
                let left_ok =
                    left_non_ws.is_some_and(|c| is_ident_byte(c) || matches!(c, b')' | b']'));
                let right_ok =
                    right_first.is_some_and(|c| is_ident_byte(c) || matches!(c, b'(' | b'['));
                // Never generate division by literal 0 (` * 0` -> ` / 0`), nor mutate Rust trait bounds.
                let div_zero = b == b'*'
                    && right_slice.starts_with('0')
                    && right_slice
                        .as_bytes()
                        .get(1)
                        .is_none_or(|c| !c.is_ascii_alphanumeric() && *c != b'.');
                let rust_trait_bound = lang == SourceLang::Rust
                    && b == b'+'
                    && right_first.is_some_and(|c| {
                        c == b'\'' || (c.is_ascii_uppercase() && trimmed.contains(':'))
                    });
                if left_ok && right_ok && !div_zero && !rust_trait_bound {
                    let repl = match b {
                        b'+' => " - ",
                        b'-' => " + ",
                        b'*' => " / ",
                        b'/' => " * ",
                        _ => unreachable!(),
                    };
                    ctx.push(out, i - 1, i + 2, MutantKind::ArithmeticFlip, repl);
                }
            }
            i += 1;
            continue;
        }

        // Keyword logical flips: ` and ` <-> ` or `, `true` <-> `false`, `True` <-> `False`.
        if lang == SourceLang::Python {
            if bytes[i..].starts_with(b" and ") && span_all_code(mask, i, i + 5) {
                ctx.push(out, i, i + 5, MutantKind::LogicalFlip, " or ");
                i += 5;
                continue;
            }
            if bytes[i..].starts_with(b" or ") && span_all_code(mask, i, i + 4) {
                ctx.push(out, i, i + 4, MutantKind::LogicalFlip, " and ");
                i += 4;
                continue;
            }
        }
        let bool_pairs: &[(&str, &str)] = if lang == SourceLang::Python {
            &[("True", "False"), ("False", "True")]
        } else {
            &[("true", "false"), ("false", "true")]
        };
        let mut matched_bool = false;
        for &(from, to) in bool_pairs {
            let end = i + from.len();
            if end <= len
                && &bytes[i..end] == from.as_bytes()
                && span_all_code(mask, i, end)
                && word_boundary_before(bytes, i)
                && word_boundary_after(bytes, end)
            {
                let prev_non_dot = i == 0 || bytes[i - 1] != b'.';
                let next_non_colon = end >= len || bytes[end] != b':';
                if prev_non_dot && next_non_colon {
                    ctx.push(out, i, end, MutantKind::LogicalFlip, to);
                }
                i = end;
                matched_bool = true;
                break;
            }
        }
        if matched_bool {
            continue;
        }

        // Numeric boundary literal flip: ` 0` -> ` 1` only in comparisons or returns, never inside `[...]`.
        if b == b'0' && bracket_depth == 0 && i > 0 && matches!(bytes[i - 1], b' ' | b'\t') {
            let next_ok = bytes
                .get(i + 1)
                .is_none_or(|c| !c.is_ascii_alphanumeric() && *c != b'_' && *c != b'.');
            if next_ok && preceding_is_comparison_or_return(&line[..i]) {
                ctx.push(out, i, i + 1, MutantKind::ZeroOneLiteral, "1");
            }
        }

        i += 1;
    }
}

fn preceding_is_comparison_or_return(prefix: &str) -> bool {
    let trimmed = prefix.trim_end();
    if trimmed.is_empty() {
        return false;
    }
    for op in ["===", "!==", "==", "!=", "<=", ">="] {
        if trimmed.ends_with(op) {
            return true;
        }
    }
    if (trimmed.ends_with('<') && !trimmed.ends_with("<<"))
        || (trimmed.ends_with('>')
            && !trimmed.ends_with(">>")
            && !trimmed.ends_with("->")
            && !trimmed.ends_with("=>"))
    {
        return true;
    }
    if let Some(before_ret) = trimmed.strip_suffix("return") {
        return before_ret
            .as_bytes()
            .last()
            .is_none_or(|b| !is_ident_byte(*b));
    }
    false
}

// Map each added line in the available source to its actual file line.
// Scan spans across line boundaries, allocating masks only for additions.
fn scan_source_mutants(
    file: &str,
    source: &str,
    additions: &BTreeMap<usize, usize>,
    raw: &mut Vec<MutantSpec>,
) {
    let lang = detect_source_lang(file);
    let tests = if lang == SourceLang::Rust {
        rust_test_line_set(source)
    } else {
        BTreeSet::new()
    };
    let spans: Box<dyn Iterator<Item = Range<usize>> + '_> = match lang {
        SourceLang::Shell => Box::new(shell_spans(source)),
        // The generic fallback needs both quote styles and C comments.
        SourceLang::CStyle => Box::new(non_code_spans(source, "file.js")),
        _ => Box::new(non_code_spans(source, file)),
    };
    let mut spans = spans.peekable();
    let mut offset = 0;
    for (idx, chunk) in source.split_inclusive('\n').enumerate() {
        let start = offset;
        offset += chunk.len();
        let Some(&line_no) = additions.get(&(idx + 1)) else {
            continue;
        };
        if tests.contains(&(idx + 1)) {
            continue;
        }
        let line = chunk.lines().next().unwrap_or_default();
        let end = start + line.len();
        let mut mask = vec![true; line.len()];
        let mut has_string = false;
        while let Some(span) = spans.peek() {
            if span.start >= end {
                break;
            }
            if span.end > start {
                mask[span.start.saturating_sub(start)..span.end.min(end) - start].fill(false);
                let token = &source[span.clone()];
                let comment = token.starts_with('/')
                    || (token.starts_with('#')
                        && matches!(lang, SourceLang::Python | SourceLang::Shell));
                let character =
                    matches!(lang, SourceLang::Rust | SourceLang::Go | SourceLang::CStyle)
                        && (token.starts_with('\'') || token.starts_with("b'"));
                has_string |= !comment && !character;
            }
            if span.end > end {
                break;
            }
            spans.next();
        }
        let Some(first) = line
            .bytes()
            .enumerate()
            .position(|(i, b)| mask[i] && !b.is_ascii_whitespace())
        else {
            continue;
        };
        if should_skip_line(line[first..].trim(), lang) {
            continue;
        }
        scan_line_mutants(
            &LineCtx {
                file,
                line_no,
                line,
                lang,
            },
            &mask,
            has_string,
            raw,
        );
    }
}

fn generate_mutants_from_diff_filtered(
    diff: &str,
    budget: usize,
    commit: Option<(&Path, &str)>,
) -> io::Result<Vec<MutantSpec>> {
    if budget == 0 {
        return Ok(Vec::new());
    }
    let mut raw = Vec::new();
    let mut lines = diff.lines().peekable();
    while let Some(header) = lines.next() {
        let Some(file) = parse_diff_git_b_path(header) else {
            continue;
        };
        if !is_source(file) || is_test_source_path(file) {
            continue;
        }
        let lang = detect_source_lang(file);
        let mut additions = BTreeMap::new();
        let mut context = String::new();
        let mut context_line = 0;
        let mut hunk = None;
        while let Some(line) = lines.next_if(|l| !l.starts_with("diff --git ")) {
            if line.starts_with("@@ ") {
                hunk = parse_hunk_new_start(line)
                    .map(|(n, label)| (n, hunk_context_is_test(lang, label)));
                continue;
            }
            let Some((number, skip)) = hunk.as_mut() else {
                continue;
            };
            let Some(content) = line.strip_prefix(['+', ' ']) else {
                continue;
            };
            // Standalone patches only provide context and additions. Keep
            // their order without allocating for missing line numbers.
            let index = if commit.is_some() {
                *number
            } else {
                context.push_str(content);
                context.push('\n');
                context_line += 1;
                context_line
            };
            if !*skip && line.starts_with('+') {
                additions.insert(index, *number);
            }
            *number = number.saturating_add(1);
        }
        if additions.is_empty() {
            continue;
        }
        if let Some((repo, head)) = commit {
            // Zero-context hunks can start deep inside a literal or comment.
            let blob = checked(
                git_command(repo)
                    .env("GIT_OPTIONAL_LOCKS", "0")
                    .env("GIT_NO_LAZY_FETCH", "1")
                    .args(["cat-file", "blob", &format!("{head}:{file}")]),
                &format!("read {file} at {head} for mutation generation"),
            )?;
            scan_source_mutants(
                file,
                &String::from_utf8_lossy(&blob.stdout),
                &additions,
                &mut raw,
            );
        } else {
            scan_source_mutants(file, &context, &additions, &mut raw);
        }
    }
    Ok(select_and_rank_mutants(raw, budget))
}

fn select_and_rank_mutants(mut raw: Vec<MutantSpec>, budget: usize) -> Vec<MutantSpec> {
    if raw.is_empty() || budget == 0 {
        return Vec::new();
    }
    // Sort by priority descending, then deterministic location order.
    raw.sort_by(|a, b| {
        b.priority
            .cmp(&a.priority)
            .then_with(|| a.file.cmp(&b.file))
            .then_with(|| a.line.cmp(&b.line))
            .then_with(|| a.col.cmp(&b.col))
            .then_with(|| a.after.cmp(&b.after))
    });

    // Deduplicate by (file, line, col, after) and also avoid duplicate identical mutated lines.
    let mut seen_site: BTreeSet<(String, usize, usize, String)> = BTreeSet::new();
    let mut seen_line: BTreeSet<(String, usize, String)> = BTreeSet::new();
    let mut deduped = Vec::with_capacity(raw.len());
    for spec in raw {
        let site_key = (spec.file.clone(), spec.line, spec.col, spec.after.clone());
        let line_key = (spec.file.clone(), spec.line, spec.mutated_line.clone());
        if seen_site.insert(site_key) && seen_line.insert(line_key) {
            deduped.push(spec);
        }
    }

    // Group by file so budget spreads fairly across changed files via round-robin.
    let mut by_file: BTreeMap<String, VecDeque<MutantSpec>> = BTreeMap::new();
    for spec in deduped {
        by_file
            .entry(spec.file.clone())
            .or_default()
            .push_back(spec);
    }
    let mut file_order: Vec<(u8, String)> = by_file
        .iter()
        .map(|(file, q)| (q.front().map_or(0, |s| s.priority), file.clone()))
        .collect();
    file_order.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));

    let mut selected = Vec::with_capacity(budget.min(file_order.len().saturating_mul(4)));
    loop {
        let mut progressed = false;
        for (_, file) in &file_order {
            if selected.len() >= budget {
                break;
            }
            if let Some(queue) = by_file.get_mut(file) {
                if let Some(spec) = queue.pop_front() {
                    selected.push(spec);
                    progressed = true;
                }
            }
        }
        if !progressed || selected.len() >= budget {
            break;
        }
    }

    // Final deterministic order: priority descending, then file/line/col.
    selected.sort_by(|a, b| {
        b.priority
            .cmp(&a.priority)
            .then_with(|| a.file.cmp(&b.file))
            .then_with(|| a.line.cmp(&b.line))
            .then_with(|| a.col.cmp(&b.col))
            .then_with(|| a.after.cmp(&b.after))
    });
    for (idx, spec) in selected.iter_mut().enumerate() {
        spec.id = format!("M{:03}", idx + 1);
    }
    selected
}

/// Generate up to `budget` surgical, single-site mutants from a unified diff.
pub fn generate_mutants_from_diff(diff: &str, budget: usize) -> Vec<MutantSpec> {
    generate_mutants_from_diff_filtered(diff, budget, None)
        .expect("standalone patches require no I/O")
}

fn validate_git_ref(value: &str, label: &str) -> io::Result<()> {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.starts_with('-') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid {label} revision {value:?}"),
        ));
    }
    Ok(())
}

/// Generate up to `budget` surgical mutants for the commit range `base..head`
/// inside `repo`.
pub fn generate_mutants_for_commit(
    repo: &Path,
    base: &str,
    head: &str,
    budget: usize,
) -> io::Result<Vec<MutantSpec>> {
    validate_git_ref(base, "base")?;
    validate_git_ref(head, "head")?;
    if budget == 0 {
        return Ok(Vec::new());
    }
    let output = checked(
        git_command(repo).args(["diff", "--unified=0", "--no-renames", base, head, "--"]),
        "diff commits for mutation generation",
    )?;
    let diff = String::from_utf8_lossy(&output.stdout);

    generate_mutants_from_diff_filtered(&diff, budget, Some((repo, head)))
}

// ---------------------------------------------------------------------------
// 3. Hardened Mutant Executor & Proof Certificates
// ---------------------------------------------------------------------------

pub(crate) struct CapturedRun {
    pub(crate) exit_code: Option<i32>,
    pub(crate) timed_out: bool,
    pub(crate) stdout: String,
    pub(crate) stderr: String,
}

impl CapturedRun {
    fn combined_output(&self) -> String {
        match (self.stdout.is_empty(), self.stderr.is_empty()) {
            (true, true) => String::new(),
            (false, true) => self.stdout.clone(),
            (true, false) => self.stderr.clone(),
            (false, false) => format!("{}\n{}", self.stdout, self.stderr),
        }
    }

    pub(crate) fn succeeded(&self) -> bool {
        !self.timed_out && self.exit_code == Some(0)
    }
}

/// Run `script` via `gate_shell` in `tree` with stdout and stderr redirected to
/// temp files so noisy output can never deadlock a pipe under `wait_limited`.
fn run_gate_command_captured(
    tree: &Path,
    script: &str,
    timeout: Duration,
    extra_env: &[(&str, &str)],
    stdin_bytes: Option<&[u8]>,
    ctx: &RunContext,
) -> io::Result<CapturedRun> {
    let mut cmd = gate_shell(ctx, script, tree);
    for &(k, v) in extra_env {
        cmd.env(k, v);
    }
    capture_command(cmd, timeout, stdin_bytes, ctx)
}

pub(crate) fn capture_command(
    mut cmd: std::process::Command,
    timeout: Duration,
    stdin_bytes: Option<&[u8]>,
    ctx: &RunContext,
) -> io::Result<CapturedRun> {
    let dir = create_canonical_temp_dir("mut-io")?;
    let _guard = TempDirGuard(dir.clone());
    let stdout_path = dir.join("stdout.log");
    let stderr_path = dir.join("stderr.log");
    let stdout_file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&stdout_path)?;
    let stderr_file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&stderr_path)?;

    if let Some(bytes) = stdin_bytes {
        let stdin_path = dir.join("stdin.dat");
        {
            let mut f = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&stdin_path)?;
            f.write_all(bytes)?;
        }
        cmd.stdin(Stdio::from(File::open(&stdin_path)?));
    } else {
        cmd.stdin(Stdio::null());
    }
    cmd.stdout(Stdio::from(stdout_file))
        .stderr(Stdio::from(stderr_file));

    let mut child = spawn_in_group(&mut cmd)?;
    let status = wait_limited(&mut child, Some(timeout), ctx)?;

    let stdout_bytes = read_bounded_lossy(&stdout_path, MAX_CAPTURED_OUTPUT_BYTES);
    let stderr_bytes = read_bounded_lossy(&stderr_path, MAX_CAPTURED_OUTPUT_BYTES);

    match status {
        None => Ok(CapturedRun {
            exit_code: None,
            timed_out: true,
            stdout: stdout_bytes,
            stderr: stderr_bytes,
        }),
        Some(exit) => Ok(CapturedRun {
            exit_code: exit.code(),
            timed_out: false,
            stdout: stdout_bytes,
            stderr: stderr_bytes,
        }),
    }
}

fn read_bounded_lossy(path: &Path, max_bytes: u64) -> String {
    match worker_git::open_regular_no_follow(path) {
        Ok(file) => {
            let mut buf = Vec::new();
            let _ = file.take(max_bytes).read_to_end(&mut buf);
            String::from_utf8_lossy(&buf).into_owned()
        }
        Err(_) => String::new(),
    }
}

#[cfg(unix)]
fn is_tree_file_executable(checkout: &worker_git::TreeRoot, relative: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    match checkout {
        worker_git::TreeRoot::Handle(dir) => {
            let (Some(parent), Some(name)) = (relative.parent(), relative.file_name()) else {
                return false;
            };
            dir.descend(parent, false)
                .and_then(|d| d.open_file_at(name))
                .and_then(|f| f.metadata())
                .is_ok_and(|meta| meta.permissions().mode() & 0o111 != 0)
        }
        worker_git::TreeRoot::Path(root) => {
            worker_git::open_regular_no_follow(&root.join(relative))
                .and_then(|f| f.metadata())
                .is_ok_and(|meta| meta.permissions().mode() & 0o111 != 0)
        }
    }
}

#[cfg(not(unix))]
fn is_tree_file_executable(_checkout: &worker_git::TreeRoot, _relative: &Path) -> bool {
    false
}

/// Replace 1-based line `line_no` in `original` after verifying exact match
/// against `expected_line`, preserving `\n` vs `\r\n` endings.
fn apply_line_mutation(
    original: &[u8],
    line_no: usize,
    expected_line: &str,
    mutated_line: &str,
) -> Result<Vec<u8>, String> {
    if line_no == 0 {
        return Err("line number must be >= 1".to_owned());
    }
    let text =
        std::str::from_utf8(original).map_err(|_| "target file is not valid UTF-8".to_owned())?;
    let mut out = String::with_capacity(text.len() + mutated_line.len());
    let mut replaced = false;
    for (idx, segment) in text.split_inclusive('\n').enumerate() {
        let current = idx + 1;
        if current == line_no {
            let (body, eol) = if let Some(stripped) = segment.strip_suffix("\r\n") {
                (stripped, "\r\n")
            } else if let Some(stripped) = segment.strip_suffix('\n') {
                (stripped, "\n")
            } else {
                (segment, "")
            };
            if body != expected_line {
                return Err(format!(
                    "line {line_no} mismatch: expected {:?}, found {:?}",
                    expected_line, body
                ));
            }
            out.push_str(mutated_line);
            out.push_str(eol);
            replaced = true;
        } else {
            out.push_str(segment);
        }
    }
    if !replaced {
        return Err(format!("line {line_no} out of range"));
    }
    Ok(out.into_bytes())
}

/// Heuristic classifier for compiler/type/syntax errors in non-zero test output.
/// Only called when `failing_test_ids` is empty so genuine test failures are
/// never misclassified as `Uncompiled`.
pub fn looks_like_compile_error(output: &str) -> bool {
    let exact_markers = [
        "error[E",
        "error: could not compile",
        "error: aborting due to",
        "error: cannot find",
        "error: type mismatch",
        "error: mismatched types",
        "error: no method named",
        "error: expected ",
        "error: cannot convert",
        "error: value of type ",
        "error: binary operator ",
        "error: type '",
        "error: missing argument",
        "error: extra argument",
        "error: invalid redeclaration",
        "error: ambiguous use of",
        "error: use of unresolved identifier",
        "error: cannot assign",
        "error: extraneous ",
        "error: consecutive statements",
        "SyntaxError:",
        "IndentationError:",
        "TabError:",
        "[build failed]",
    ];
    for raw in output.lines() {
        let line = raw.trim();
        if line.is_empty()
            || line.contains("AssertionError")
            || line.contains("panicked at")
            || line.contains("XCTAssert")
        {
            continue;
        }
        if exact_markers.iter().any(|m| line.contains(m)) {
            return true;
        }
        if contains_ts_compile_code(line) || is_go_compile_error(line) {
            return true;
        }
    }
    false
}

fn is_go_compile_error(line: &str) -> bool {
    // Compiler output includes a column, unlike typical testing.T logs.
    let Some((_, location)) = line.rsplit_once(".go:") else {
        return false;
    };
    let Some((row, rest)) = location.split_once(':') else {
        return false;
    };
    row.parse::<usize>().is_ok()
        && (rest
            .split_once(':')
            .is_some_and(|(col, msg)| col.parse::<usize>().is_ok() && !msg.trim().is_empty())
            || [
                "undefined:",
                "cannot use ",
                "invalid operation:",
                "syntax error:",
                "declared and not used:",
                "cannot convert ",
                "mismatched types ",
            ]
            .iter()
            .any(|prefix| rest.trim_start().starts_with(prefix)))
}

fn contains_ts_compile_code(line: &str) -> bool {
    let bytes = line.as_bytes();
    let mut pos = 0usize;
    while let Some(rel) = line[pos..].find("TS") {
        let start = pos + rel;
        let end = start + 6;
        let prev_ok = start == 0 || !is_ident_byte(bytes[start - 1]);
        if prev_ok
            && end <= bytes.len()
            && bytes.get(end).is_none_or(|b| !is_ident_byte(*b))
            && matches!(bytes[start + 2], b'1' | b'2')
            && bytes[start + 3..end].iter().all(u8::is_ascii_digit)
        {
            return true;
        }
        pos = start + 2;
    }
    false
}

fn extract_killing_tests_with_manifest(manifest_path: Option<&Path>, output: &str) -> Vec<String> {
    let mut seen: BTreeSet<String> = BTreeSet::new();
    if let Some(path) = manifest_path {
        if let Ok(bytes) = worker_git::read_no_follow(path, MAX_CAPTURED_OUTPUT_BYTES) {
            if let Ok(text) = std::str::from_utf8(&bytes) {
                if let Ok(manifest) = parse_swarm_jsonl(text) {
                    for (id, rec) in &manifest.entries {
                        if rec.outcome == TestOutcome::Failed && !id.0.is_empty() {
                            seen.insert(id.0.clone());
                        }
                    }
                }
            }
        }
    }
    for id in failing_test_ids(None, output) {
        if !id.is_empty() {
            seen.insert(id);
        }
    }
    if seen.is_empty() {
        if let Some(swift_manifest) = parse_swift_stdout(output) {
            for (id, rec) in &swift_manifest.entries {
                if rec.outcome == TestOutcome::Failed && !id.0.is_empty() {
                    seen.insert(id.0.clone());
                }
            }
        }
    }
    if seen.is_empty() {
        // Also capture XCTest lines directly when suite headers are absent.
        for raw in output.lines() {
            let line = raw.trim();
            if let Some(rest) = line.strip_prefix("Test Case '") {
                if let Some((name, after)) = rest.split_once('\'') {
                    if after.contains("failed") && !name.is_empty() {
                        seen.insert(name.to_owned());
                    }
                }
            }
        }
    }
    seen.into_iter().collect()
}

fn changed_files_in_range(tree: &Path, base: &str, head: &str) -> Vec<String> {
    let Ok(output) = git_command(tree)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .args([
            "-c",
            "core.quotePath=false",
            "diff",
            "--name-only",
            "--no-renames",
            base,
            head,
        ])
        .output()
    else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Run a test command inside `tree` with optional delegated fast/full contract,
/// `SWARM_*` environment variables, and automatic exit-86 escalation.
#[allow(clippy::too_many_arguments)]
fn run_mutation_test_command(
    tree: &Path,
    base: &str,
    head: &str,
    changed_files: &[String],
    test_cmd: &str,
    env: &MutationEnv<'_>,
    fast_timeout: Duration,
    full_timeout: Duration,
    ctx: &RunContext,
) -> io::Result<(CapturedRun, Option<PathBuf>, TempDirGuard)> {
    let scratch = create_canonical_temp_dir("mut-env")?;
    let manifest_path = scratch.join("manifest.jsonl");
    let changed_path = scratch.join("changed-files.txt");
    let changed_file_opt = if !changed_files.is_empty() {
        write_changed_files_file(&changed_path, changed_files)?;
        Some(changed_path.as_path())
    } else {
        None
    };

    let mut base_env: BTreeMap<String, String> = env.extra_env.cloned().unwrap_or_default();
    let run_tier = |cmd_str: &str,
                    tier: DelegatedTier,
                    timeout: Duration,
                    base_env: &BTreeMap<String, String>|
     -> io::Result<CapturedRun> {
        let _ = fs::remove_file(&manifest_path);
        let mut combined_env = base_env.clone();
        if env.delegated.is_some() {
            let delegated_vars = build_delegated_env(&DelegatedEnvInputs {
                tier,
                base_sha: base,
                candidate_sha: head,
                changed_files,
                changed_files_file: changed_file_opt,
                test_manifest: Some(manifest_path.as_path()),
                result_bundle: None,
            });
            combined_env.extend(delegated_vars);
        } else {
            combined_env.insert(
                "SWARM_TEST_MANIFEST".to_owned(),
                manifest_path.to_string_lossy().into_owned(),
            );
        }
        let pairs: Vec<(&str, &str)> = combined_env
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        run_gate_command_captured(tree, cmd_str, timeout, &pairs, None, ctx)
    };

    let guard = TempDirGuard(scratch);
    if let Some(dcfg) = env.delegated {
        let selected = select_gate_command(dcfg, DelegatedTier::Fast, changed_files);
        let is_fast = selected.effective_tier == DelegatedTier::Fast && !selected.forced_full;
        let timeout = if is_fast { fast_timeout } else { full_timeout };
        let run = run_tier(
            &selected.command,
            selected.effective_tier,
            timeout,
            &base_env,
        )?;
        if is_fast && !run.timed_out && is_escalation_exit_code(run.exit_code) && !ctx.stopped() {
            // Delegated `fast_cmd` requested escalation (exit 86): run `full_cmd`
            // so exit 86 is never misclassified as a killed mutant or baseline failure.
            let escalated = run_tier(&dcfg.full_cmd, DelegatedTier::Full, full_timeout, &base_env)?;
            return Ok((escalated, Some(manifest_path), guard));
        }
        return Ok((run, Some(manifest_path), guard));
    }

    // Ensure SWARM_BASE_SHA is available even for non-delegated scripts that check it.
    base_env
        .entry("SWARM_BASE_SHA".to_owned())
        .or_insert_with(|| base.to_owned());
    let run = run_tier(test_cmd, DelegatedTier::Full, fast_timeout, &base_env)?;
    Ok((run, Some(manifest_path), guard))
}

/// A gate-produced report carries the inputs unavailable to synthetic reports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MutationProof {
    pub report: MutationReport,
    pub tree_hash: String,
    pub cmd_hash: String,
}

impl std::ops::Deref for MutationProof {
    type Target = MutationReport;

    fn deref(&self) -> &MutationReport {
        &self.report
    }
}

impl MutationProof {
    pub fn to_json(&self) -> String {
        self.report.serialize(&format!(
            "\"tree_hash\":\"{}\",\"cmd_hash\":\"{}\",",
            json_escape(&self.tree_hash),
            json_escape(&self.cmd_hash)
        ))
    }
}

fn mutation_command_hash(
    test_cmd: &str,
    accept_cmds: &[String],
    delegated: Option<&DelegatedGateConfig>,
) -> String {
    // Shell commands cannot contain NUL. Tag each additional command so
    // different roles and command boundaries produce distinct digests.
    let mut commands = test_cmd.to_owned();
    if let Some(config) = delegated {
        commands.push_str("\0full\0");
        commands.push_str(&config.full_cmd);
        if let Some(fast) = &config.fast_cmd {
            commands.push_str("\0fast\0");
            commands.push_str(fast);
        }
    }
    for cmd in accept_cmds {
        commands.push_str("\0accept\0");
        commands.push_str(cmd);
    }
    crate::sha256::sha256_hex(commands.as_bytes())
}

/// Run the diff-targeted mutation gate on `base..head` inside checkout `tree`.
///
/// Each mutant is injected via `worker_git::open_tree`, tested through
/// `gate_shell` + `wait_limited`, and unconditionally restored before moving on.
pub fn run_mutation_gate(
    tree: &Path,
    base: &str,
    head: &str,
    test_cmd: &str,
    accept_cmds: &[String],
    config: &MutationConfig,
    ctx: &RunContext,
) -> io::Result<MutationProof> {
    run_mutation_gate_with_env(
        tree,
        base,
        head,
        test_cmd,
        accept_cmds,
        config,
        &MutationEnv::default(),
        ctx,
    )
}

/// Like [`run_mutation_gate`], propagating `[cache.env]` / `[worker.env]` and
/// delegated fast/full gate selection (including exit-86 escalation).
#[allow(clippy::too_many_arguments)]
pub fn run_mutation_gate_with_env(
    tree: &Path,
    base: &str,
    head: &str,
    test_cmd: &str,
    accept_cmds: &[String],
    config: &MutationConfig,
    env: &MutationEnv<'_>,
    ctx: &RunContext,
) -> io::Result<MutationProof> {
    if test_cmd.trim().is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "mutation gate requires a non-empty test command",
        ));
    }
    let resolved_head = resolve_commit(tree, head)?;
    let head = resolved_head.as_str();
    let tree_hash = crate::gate_cache::GateCache::git_tree_hash(tree, head)?;
    let proof = |total, outcomes| MutationProof {
        tree_hash,
        cmd_hash: mutation_command_hash(test_cmd, accept_cmds, env.delegated),
        report: MutationReport::from_outcomes(base.to_owned(), head.to_owned(), total, outcomes),
    };
    let specs = if config.budget == 0 || ctx.stopped() {
        Vec::new()
    } else {
        generate_mutants_for_commit(tree, base, head, config.budget)?
    };
    let total_generated = specs.len();
    if specs.is_empty() {
        return Ok(proof(0, Vec::new()));
    }

    let mut changed_files = changed_files_in_range(tree, base, head);
    if changed_files.is_empty() {
        let mut fallback: BTreeSet<String> = BTreeSet::new();
        for spec in &specs {
            fallback.insert(spec.file.clone());
        }
        changed_files = fallback.into_iter().collect();
    }

    let mut outcomes = Vec::with_capacity(specs.len());
    for spec in specs {
        if ctx.stopped() {
            break;
        }
        let started = Instant::now();
        let outcome = execute_single_mutant(
            tree,
            base,
            head,
            &changed_files,
            &spec,
            test_cmd,
            accept_cmds,
            config,
            env,
            ctx,
        );
        let elapsed_ms = started.elapsed().as_millis() as u64;
        match outcome {
            Ok(Some(mut out)) => {
                out.elapsed_ms = elapsed_ms;
                outcomes.push(out);
            }
            Ok(None) => {
                // Interrupted via `ctx.stopped()`.
                break;
            }
            Err(err) => {
                outcomes.push(MutantOutcome {
                    spec,
                    status: MutantStatus::Error,
                    elapsed_ms,
                    killing_tests: Vec::new(),
                    detail: err.to_string(),
                });
            }
        }
    }

    Ok(proof(total_generated, outcomes))
}

#[allow(clippy::too_many_arguments)]
fn execute_single_mutant(
    tree: &Path,
    base: &str,
    head: &str,
    changed_files: &[String],
    spec: &MutantSpec,
    test_cmd: &str,
    accept_cmds: &[String],
    config: &MutationConfig,
    env: &MutationEnv<'_>,
    ctx: &RunContext,
) -> io::Result<Option<MutantOutcome>> {
    let checkout = worker_git::open_tree(tree)?;
    let original = checkout.read(&spec.file, MAX_MUTANT_FILE_BYTES)?;
    let executable = is_tree_file_executable(&checkout, Path::new(&spec.file));
    let mutated = match apply_line_mutation(
        &original,
        spec.line,
        &spec.original_line,
        &spec.mutated_line,
    ) {
        Ok(bytes) => bytes,
        Err(reason) => {
            return Ok(Some(MutantOutcome {
                spec: spec.clone(),
                status: MutantStatus::Error,
                elapsed_ms: 0,
                killing_tests: Vec::new(),
                detail: reason,
            }));
        }
    };

    // Overwrite preserves file permissions and refuses symlinks/hard links.
    checkout.overwrite(&spec.file, &mutated)?;
    let guard = FileRestoreGuard {
        tree,
        file: spec.file.clone(),
        original,
        executable,
        restored: false,
    };

    let started = Instant::now();
    let full_timeout = env
        .full_timeout
        .unwrap_or(config.per_mutant_timeout)
        .max(config.per_mutant_timeout);

    // 1. Run primary test command (delegated fast_cmd with exit-86 escalation when configured).
    let (test_run, manifest_path, _env_guard) = run_mutation_test_command(
        tree,
        base,
        head,
        changed_files,
        test_cmd,
        env,
        config.per_mutant_timeout,
        full_timeout,
        ctx,
    )?;
    if test_run.timed_out {
        if ctx.stopped() {
            guard.restore()?;
            return Ok(None);
        }
        guard.restore()?;
        return Ok(Some(MutantOutcome {
            spec: spec.clone(),
            status: MutantStatus::Timeout,
            elapsed_ms: 0,
            killing_tests: Vec::new(),
            detail: format!("timed out after {}ms", full_timeout.as_millis()),
        }));
    }
    if !test_run.succeeded() {
        let combined = test_run.combined_output();
        let killing_tests =
            extract_killing_tests_with_manifest(manifest_path.as_deref(), &combined);
        let status = if killing_tests.is_empty() && looks_like_compile_error(&combined) {
            MutantStatus::Uncompiled
        } else {
            MutantStatus::Killed
        };
        let detail = extract_diagnostic(&combined, 512).trim().to_owned();
        guard.restore()?;
        return Ok(Some(MutantOutcome {
            spec: spec.clone(),
            status,
            elapsed_ms: 0,
            killing_tests,
            detail,
        }));
    }

    // 2. Run any task acceptance commands if the test suite alone did not kill the mutant.
    let extra_pairs: Vec<(&str, &str)> = env
        .extra_env
        .map(|m| m.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect())
        .unwrap_or_default();
    let mut result: Option<MutantOutcome> = None;
    for cmd_str in accept_cmds
        .iter()
        .map(|c| c.trim())
        .filter(|c| !c.is_empty())
    {
        let remaining = full_timeout.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            if ctx.stopped() {
                guard.restore()?;
                return Ok(None);
            }
            result = Some(MutantOutcome {
                spec: spec.clone(),
                status: MutantStatus::Timeout,
                elapsed_ms: 0,
                killing_tests: Vec::new(),
                detail: format!("timed out after {}ms", full_timeout.as_millis()),
            });
            break;
        }
        let run = run_gate_command_captured(tree, cmd_str, remaining, &extra_pairs, None, ctx)?;
        if run.timed_out {
            if ctx.stopped() {
                guard.restore()?;
                return Ok(None);
            }
            result = Some(MutantOutcome {
                spec: spec.clone(),
                status: MutantStatus::Timeout,
                elapsed_ms: 0,
                killing_tests: Vec::new(),
                detail: format!("timed out after {}ms", full_timeout.as_millis()),
            });
            break;
        }
        if !run.succeeded() {
            let combined = run.combined_output();
            let killing_tests = extract_killing_tests_with_manifest(None, &combined);
            let status = if killing_tests.is_empty() && looks_like_compile_error(&combined) {
                MutantStatus::Uncompiled
            } else {
                MutantStatus::Killed
            };
            let detail = extract_diagnostic(&combined, 512).trim().to_owned();
            result = Some(MutantOutcome {
                spec: spec.clone(),
                status,
                elapsed_ms: 0,
                killing_tests,
                detail,
            });
            break;
        }
    }

    guard.restore()?;

    Ok(Some(result.unwrap_or_else(|| MutantOutcome {
        spec: spec.clone(),
        status: MutantStatus::Survived,
        elapsed_ms: 0,
        killing_tests: Vec::new(),
        detail: "all test and acceptance commands passed despite mutation".to_owned(),
    })))
}

/// Gate results include input hashes. Standalone reports retain the legacy
/// format for callers that only have aggregate outcomes.
pub trait ProofCertificate {
    fn certificate_json(&self) -> String;
}

impl ProofCertificate for MutationReport {
    fn certificate_json(&self) -> String {
        self.to_json()
    }
}

impl ProofCertificate for MutationProof {
    fn certificate_json(&self) -> String {
        self.to_json()
    }
}

/// Atomically persist `<run_dir>/mutation-proof.json`.
pub fn save_proof_certificate(
    run_dir: &Path,
    report: &impl ProofCertificate,
) -> io::Result<PathBuf> {
    fs::create_dir_all(run_dir)?;
    let path = run_dir.join(PROOF_CERTIFICATE_FILE);
    let mut json = report.certificate_json();
    json.push('\n');
    write_atomic(&path, json.as_bytes())?;
    Ok(path)
}

/// Safely load `<run_dir>/mutation-proof.json` without following symlinks.
pub fn load_proof_certificate(run_dir: &Path) -> Option<MutationReport> {
    let path = run_dir.join(PROOF_CERTIFICATE_FILE);
    let bytes = worker_git::read_no_follow(&path, MAX_PROOF_CERT_BYTES).ok()?;
    let text = String::from_utf8(bytes).ok()?;
    MutationReport::from_json(&text).ok()
}

// ---------------------------------------------------------------------------
// 4. Standalone `swarm verify` & Differential Disagreement Oracle
// ---------------------------------------------------------------------------

/// Result of standalone commit-range verification (`verify_range`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifyResult {
    pub base: String,
    pub head: String,
    pub test_passed: bool,
    pub test_elapsed_ms: u64,
    pub test_output_tail: String,
    pub mutation: Option<MutationProof>,
    pub passed: bool,
}

impl VerifyResult {
    pub fn to_json(&self) -> String {
        let mutation_json = match &self.mutation {
            Some(report) => report.to_json(),
            None => "null".to_owned(),
        };
        format!(
            "{{\"base\":\"{}\",\"head\":\"{}\",\"test_passed\":{},\"test_elapsed_ms\":{},\"test_output_tail\":\"{}\",\"mutation\":{},\"passed\":{}}}",
            json_escape(&self.base),
            json_escape(&self.head),
            self.test_passed,
            self.test_elapsed_ms,
            json_escape(&self.test_output_tail),
            mutation_json,
            self.passed,
        )
    }

    pub fn render(&self) -> String {
        let mut out = format!(
            "Verify {}..{}\n  baseline tests: {} ({}ms)\n",
            short_sha(&self.base),
            short_sha(&self.head),
            if self.test_passed { "PASS" } else { "FAIL" },
            self.test_elapsed_ms,
        );
        if !self.test_passed && !self.test_output_tail.is_empty() {
            out.push_str("  test output:\n");
            for line in self.test_output_tail.lines().take(20) {
                out.push_str(&format!("    {line}\n"));
            }
        }
        if let Some(report) = &self.mutation {
            out.push_str(&format!(
                "  mutation audit: {}% kill rate ({} killed, {} timed out, {} survived, {} uncompiled, {} errors / {} generated)\n",
                report.kill_rate_pct,
                report.killed,
                report.timed_out,
                report.survived,
                report.uncompiled,
                report.errors,
                report.total_generated,
            ));
            for s in report.surviving() {
                out.push_str(&format!(
                    "    survived {}:{} [{}]: `{}` -> `{}`\n",
                    s.spec.file,
                    s.spec.line,
                    s.spec.kind.as_str(),
                    s.spec.before,
                    s.spec.after,
                ));
            }
        }
        out.push_str(&format!(
            "  verdict: {}\n",
            if self.passed { "PASS" } else { "FAIL" }
        ));
        out
    }
}

/// Guard that holds either a non-blocking persistent warm `gate/` slot lease
/// (keeping `DerivedData` / `target/` / `NativeBuild` warm for `swarm verify`)
/// or a temporary detached checkout when no slot is available.
enum VerifyCheckout {
    WarmSlot {
        lease: SlotLease,
    },
    Detached {
        _guard: DetachedCheckoutGuard,
        tree: PathBuf,
    },
}

impl VerifyCheckout {
    fn tree(&self) -> &Path {
        match self {
            Self::WarmSlot { lease } => &lease.tree_dir,
            Self::Detached { tree, .. } => tree,
        }
    }
}

impl Drop for VerifyCheckout {
    fn drop(&mut self) {
        if let Self::WarmSlot { lease } = self {
            worker_git::forget_tree(&lease.tree_dir);
        }
    }
}

fn repo_objects_dir_for_verify(repo: &Path) -> io::Result<PathBuf> {
    let common = PathBuf::from(git(repo, &["rev-parse", "--git-common-dir"])?);
    if common.is_absolute() {
        Ok(common.join("objects"))
    } else {
        Ok(repo.join(common).join("objects"))
    }
}

fn try_lease_warm_verify_slot(
    repo: &Path,
    head_sha: &str,
    cfg: &SwarmConfig,
) -> Option<(VerifyCheckout, BTreeMap<String, String>)> {
    let repo_objects = repo_objects_dir_for_verify(repo).ok()?;
    let repo_id = {
        let configured = cfg.repo.id.trim();
        if configured.is_empty() {
            repo_id_for(repo)
        } else {
            configured.to_owned()
        }
    };
    let slots_base_root = cfg.resolve_slots_base_root(&repo_id);
    let cache_root = cfg.resolve_cache_root(&repo_id);
    let strategy = SlotPool::auto_strategy(&slots_base_root);
    let pool = SlotPool::new(
        slots_base_root,
        repo_id,
        cache_root.clone(),
        repo_objects.clone(),
        strategy,
        DiskBudget::from_gb(
            cfg.slots.disk_floor_gb,
            cfg.slots.max_total_disk_gb,
            cfg.slots.build_slots.max(1),
        ),
        cfg.slots.worker_slots.max(1),
    )
    .ok()?;
    // Non-blocking acquire: if another run holds the gate slot, fall back to a
    // detached checkout rather than blocking indefinitely.
    let mut lease = pool.acquire_gate_index(1, false).ok()?;
    if lease
        .attach_run_objects(&repo_objects, &repo_objects)
        .is_err()
        || lease.sync_to_commit(head_sha).is_err()
        || worker_git::adopt_checkout(&lease.tree_dir, &lease.git_dir, None).is_err()
    {
        worker_git::forget_tree(&lease.tree_dir);
        return None;
    }
    let _ = git(
        &lease.tree_dir,
        &["update-ref", "--no-deref", "HEAD", head_sha],
    );
    let mut env = cfg.expand_cache_env(&lease.slot_dir, &cache_root);
    env.entry("SWARM_DERIVED_DATA".to_owned())
        .or_insert_with(|| lease.derived_dir.to_string_lossy().into_owned());
    let _ = fs::create_dir_all(&lease.derived_dir);
    if let Some(spms) = env.get("SWARM_SPMS_DIR") {
        let _ = fs::create_dir_all(spms);
    }
    Some((VerifyCheckout::WarmSlot { lease }, env))
}

/// Verify commit range `base..head` in an isolated detached checkout: runs
/// baseline `test_cmd` via `gate_shell`, then runs the mutation gate when
/// enabled in `config`.
pub fn verify_range(
    repo: &Path,
    base: &str,
    head: &str,
    test_cmd: &str,
    config: &MutationConfig,
    ctx: &RunContext,
) -> io::Result<VerifyResult> {
    verify_range_with_env(
        repo,
        base,
        head,
        test_cmd,
        config,
        &MutationEnv::default(),
        None,
        ctx,
    )
}

/// Like [`verify_range`], honoring `swarm.toml` warm slots, `[cache.env]` /
/// `[worker.env]`, and delegated fast/full gate selection with exit-86 escalation.
#[allow(clippy::too_many_arguments)]
pub fn verify_range_with_env(
    repo: &Path,
    base: &str,
    head: &str,
    test_cmd: &str,
    config: &MutationConfig,
    env: &MutationEnv<'_>,
    swarm_cfg: Option<&SwarmConfig>,
    ctx: &RunContext,
) -> io::Result<VerifyResult> {
    validate_git_ref(base, "base")?;
    validate_git_ref(head, "head")?;
    if test_cmd.trim().is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "verify_range requires a non-empty test command",
        ));
    }
    let base_sha = resolve_commit(repo, base)?;
    let head_sha = resolve_commit(repo, head)?;

    let mut owned_env: BTreeMap<String, String> = env.extra_env.cloned().unwrap_or_default();
    let checkout = if let Some((warm, slot_env)) =
        swarm_cfg.and_then(|cfg| try_lease_warm_verify_slot(repo, &head_sha, cfg))
    {
        for (k, v) in slot_env {
            owned_env.entry(k).or_insert(v);
        }
        warm
    } else {
        if let Some(cfg) = swarm_cfg {
            for (k, v) in &cfg.worker.env {
                owned_env.entry(k.clone()).or_insert_with(|| v.clone());
            }
            let repo_id = {
                let configured = cfg.repo.id.trim();
                if configured.is_empty() {
                    repo_id_for(repo)
                } else {
                    configured.to_owned()
                }
            };
            let cache_root = cfg.resolve_cache_root(&repo_id);
            if let Some(ref spm) = cfg.cache.swiftpm_packages_dir {
                let trimmed = spm.trim();
                if !trimmed.is_empty() {
                    let expanded = trimmed.replace("{cache_dir}", &cache_root.to_string_lossy());
                    let _ = fs::create_dir_all(&expanded);
                    owned_env
                        .entry("SWARM_SPMS_DIR".to_owned())
                        .or_insert(expanded);
                }
            }
        }
        let mut checkouts = DetachedCheckoutGuard::new("verify")?;
        let tree = checkouts.checkout(repo, "work", &head_sha)?;
        VerifyCheckout::Detached {
            _guard: checkouts,
            tree,
        }
    };

    let tree = checkout.tree();
    let changed_files = changed_files_in_range(tree, &base_sha, &head_sha);
    let effective_env = MutationEnv {
        extra_env: (!owned_env.is_empty()).then_some(&owned_env),
        delegated: env.delegated,
        full_timeout: env.full_timeout,
        baseline_timeout: env.baseline_timeout,
    };

    let full_timeout = effective_env
        .full_timeout
        .unwrap_or(config.per_mutant_timeout)
        .max(config.per_mutant_timeout);
    let baseline_fast_timeout = effective_env.baseline_timeout.unwrap_or_else(|| {
        config
            .per_mutant_timeout
            .saturating_mul(2)
            .max(Duration::from_secs(5))
    });
    let baseline_full_timeout = effective_env
        .baseline_timeout
        .unwrap_or(full_timeout)
        .max(baseline_fast_timeout);

    let started = Instant::now();
    let (baseline, _manifest_path, _env_guard) = run_mutation_test_command(
        tree,
        &base_sha,
        &head_sha,
        &changed_files,
        test_cmd,
        &effective_env,
        baseline_fast_timeout,
        baseline_full_timeout,
        ctx,
    )?;
    let test_elapsed_ms = started.elapsed().as_millis() as u64;
    let test_passed = baseline.succeeded();
    let test_output_tail = extract_diagnostic(&baseline.combined_output(), 2048);

    if !test_passed {
        return Ok(VerifyResult {
            base: base_sha,
            head: head_sha,
            test_passed: false,
            test_elapsed_ms,
            test_output_tail,
            mutation: None,
            passed: false,
        });
    }

    let mutation = if config.mode.is_enabled() {
        Some(run_mutation_gate_with_env(
            tree,
            &base_sha,
            &head_sha,
            test_cmd,
            &[],
            config,
            &effective_env,
            ctx,
        )?)
    } else {
        None
    };

    let passed = match (config.mode, &mutation) {
        (MutationMode::Enforce, Some(report)) => report.passes(config.min_kill_pct),
        _ => test_passed,
    };

    Ok(VerifyResult {
        base: base_sha,
        head: head_sha,
        test_passed,
        test_elapsed_ms,
        test_output_tail,
        mutation,
        passed,
    })
}

/// One probe input on which two candidate commits behaved differently.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProbeDisagreement {
    pub input: String,
    pub ref_a_exit: Option<i32>,
    pub ref_b_exit: Option<i32>,
    pub ref_a_output: String,
    pub ref_b_output: String,
    pub reason: String,
}

/// Differential execution report comparing two candidate revisions across probe inputs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DifferentialReport {
    pub ref_a: String,
    pub ref_b: String,
    pub probes_run: usize,
    pub agreements: usize,
    pub disagreements: Vec<ProbeDisagreement>,
}

impl DifferentialReport {
    pub fn to_json(&self) -> String {
        let items: Vec<String> = self
            .disagreements
            .iter()
            .map(|d| {
                format!(
                    "{{\"input\":\"{}\",\"ref_a_exit\":{},\"ref_b_exit\":{},\"ref_a_output\":\"{}\",\"ref_b_output\":\"{}\",\"reason\":\"{}\"}}",
                    json_escape(&d.input),
                    opt_i32_json(d.ref_a_exit),
                    opt_i32_json(d.ref_b_exit),
                    json_escape(&d.ref_a_output),
                    json_escape(&d.ref_b_output),
                    json_escape(&d.reason),
                )
            })
            .collect();
        format!(
            "{{\"ref_a\":\"{}\",\"ref_b\":\"{}\",\"probes_run\":{},\"agreements\":{},\"disagreements\":[{}]}}",
            json_escape(&self.ref_a),
            json_escape(&self.ref_b),
            self.probes_run,
            self.agreements,
            items.join(","),
        )
    }

    pub fn render(&self) -> String {
        let mut out = format!(
            "Differential probe {} vs {}: {} run, {} agreed, {} disagreed\n",
            self.ref_a,
            self.ref_b,
            self.probes_run,
            self.agreements,
            self.disagreements.len(),
        );
        for d in &self.disagreements {
            out.push_str(&format!(
                "  - input={:?}: {} (ref_a exit={:?}, ref_b exit={:?})\n    ref_a: {}\n    ref_b: {}\n",
                d.input,
                d.reason,
                d.ref_a_exit,
                d.ref_b_exit,
                truncate_single_line(&d.ref_a_output, 160),
                truncate_single_line(&d.ref_b_output, 160),
            ));
        }
        out
    }
}

/// Compare two candidate revisions (`ref_a` vs `ref_b`) in isolated detached
/// checkouts by executing `probe_cmd` for each input (passing the input in
/// `SWARM_PROBE_INPUT` and on stdin).
pub fn compare_candidates(
    repo: &Path,
    ref_a: &str,
    ref_b: &str,
    probe_cmd: &str,
    probe_inputs: &[String],
    timeout: Duration,
    ctx: &RunContext,
) -> io::Result<DifferentialReport> {
    validate_git_ref(ref_a, "ref_a")?;
    validate_git_ref(ref_b, "ref_b")?;
    if probe_cmd.trim().is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "compare_candidates requires a non-empty probe command",
        ));
    }
    let sha_a = resolve_commit(repo, ref_a)?;
    let sha_b = resolve_commit(repo, ref_b)?;

    let mut checkouts = DetachedCheckoutGuard::new("diff-probe")?;
    let tree_a = checkouts.checkout(repo, "cand-a", &sha_a)?;
    let tree_b = checkouts.checkout(repo, "cand-b", &sha_b)?;

    let fallback = [String::new()];
    let inputs: &[String] = if probe_inputs.is_empty() {
        &fallback
    } else {
        probe_inputs
    };

    let mut report = DifferentialReport {
        ref_a: ref_a.to_owned(),
        ref_b: ref_b.to_owned(),
        probes_run: 0,
        agreements: 0,
        disagreements: Vec::new(),
    };

    for input in inputs {
        if ctx.stopped() {
            break;
        }
        let env = [("SWARM_PROBE_INPUT", input.as_str())];
        let run_a = run_gate_command_captured(
            &tree_a,
            probe_cmd,
            timeout,
            &env,
            Some(input.as_bytes()),
            ctx,
        )?;
        let run_b = run_gate_command_captured(
            &tree_b,
            probe_cmd,
            timeout,
            &env,
            Some(input.as_bytes()),
            ctx,
        )?;
        report.probes_run += 1;

        let reason = if run_a.timed_out != run_b.timed_out {
            if run_a.timed_out {
                Some("timeout divergence (ref_a timed out, ref_b exited)".to_owned())
            } else {
                Some("timeout divergence (ref_a exited, ref_b timed out)".to_owned())
            }
        } else if run_a.exit_code != run_b.exit_code {
            Some(format!(
                "exit code mismatch: ref_a={:?} vs ref_b={:?}",
                run_a.exit_code, run_b.exit_code
            ))
        } else if run_a.stdout != run_b.stdout {
            Some("stdout divergence".to_owned())
        } else {
            None
        };

        if let Some(reason) = reason {
            report.disagreements.push(ProbeDisagreement {
                input: input.clone(),
                ref_a_exit: if run_a.timed_out {
                    None
                } else {
                    run_a.exit_code
                },
                ref_b_exit: if run_b.timed_out {
                    None
                } else {
                    run_b.exit_code
                },
                ref_a_output: format_probe_output(&run_a),
                ref_b_output: format_probe_output(&run_b),
                reason,
            });
        } else {
            report.agreements += 1;
        }
    }

    Ok(report)
}

/// A trusted operator supplies checks separately from the implementation
/// tasks. Pin revisions once and run every side in its own clean tree.
pub fn independent_checks(
    repo: &Path,
    base: &str,
    head: &str,
    paths: &[String],
    ctx: &RunContext,
    json: bool,
) -> io::Result<(bool, String)> {
    let base = resolve_commit(repo, base)?;
    let head = resolve_commit(repo, head)?;
    let mut seen = BTreeSet::new();
    let mut checks = Vec::new();
    for path in paths {
        let raw = worker_git::read_text_no_follow(Path::new(path))
            .map_err(|e| io::Error::other(format!("--independent {path}: {e}")))?;
        let (meta, _) = crate::dag::parse_task_file(&raw, path);
        let name = meta.name.unwrap_or_default();
        if name.is_empty() || !seen.insert(name.clone()) || meta.accept.is_none() {
            return Err(io::Error::other(format!(
                "--independent {path} needs a unique name and accept: command"
            )));
        }
        checks.push((name, meta.accept.unwrap()));
    }
    if checks.is_empty() {
        return Err(io::Error::other("--independent needs at least one check"));
    }
    let mut rows = vec![];
    let mut passed = true;
    for (name, command) in checks {
        let run = |revision: &str| -> io::Result<bool> {
            let mut scope = DetachedCheckoutGuard::new("independent")?;
            let tree = scope.checkout(repo, "tree", revision)?;
            let mut cmd = gate_shell(ctx, &command, &tree);
            cmd.stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            let mut child = spawn_in_group(&mut cmd)?;
            let status = wait_limited(&mut child, Some(Duration::from_secs(90)), ctx)?;
            match status.and_then(|s| s.code()) {
                Some(0) => Ok(true),
                Some(1) => Ok(false),
                _ => Err(io::Error::other(format!(
                    "independent check {name} on {revision} could not run or timed out: {status:?}"
                ))),
            }
        };
        let before = run(&base)?;
        let after = run(&head)?;
        passed &= !before && after;
        rows.push(if json {
            format!(
                r#"{{"name":"{}","before":{before},"after":{after}}}"#,
                json_escape(&name)
            )
        } else {
            format!("{name}  base passed={before}  candidate passed={after}")
        });
    }
    let text = if json {
        format!(
            r#"{{"base":"{base}","head":"{head}","checks":[{}]}}"#,
            rows.join(",")
        )
    } else {
        rows.join("\n")
    };
    Ok((passed, text))
}

fn resolve_commit(repo: &Path, rev: &str) -> io::Result<String> {
    read_git(
        repo,
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{rev}^{{commit}}"),
        ],
    )
}

fn format_probe_output(run: &CapturedRun) -> String {
    let raw = if !run.stdout.is_empty() && (run.succeeded() || run.stderr.is_empty()) {
        run.stdout.as_str()
    } else if run.stdout.is_empty() {
        run.stderr.as_str()
    } else {
        return truncate_utf8(&format!("{}\n[stderr]\n{}", run.stdout, run.stderr), 1024);
    };
    truncate_utf8(raw, 1024)
}

fn opt_i32_json(v: Option<i32>) -> String {
    match v {
        Some(code) => code.to_string(),
        None => "null".to_owned(),
    }
}

fn short_sha(sha: &str) -> &str {
    let end = floor_char_boundary(sha, 12);
    &sha[..end]
}

fn floor_char_boundary(s: &str, mut index: usize) -> usize {
    if index >= s.len() {
        return s.len();
    }
    while index > 0 && !s.is_char_boundary(index) {
        index -= 1;
    }
    index
}

fn truncate_utf8(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_owned();
    }
    let cut = floor_char_boundary(s, max_bytes.saturating_sub(3));
    format!("{}...", &s[..cut])
}

fn truncate_single_line(s: &str, max_bytes: usize) -> String {
    let flat: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    truncate_utf8(&flat, max_bytes)
}

// ---------------------------------------------------------------------------
// 5. Unit Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::process::git;

    fn init_temp_repo(tag: &str) -> (TempDirGuard, PathBuf) {
        let dir = create_canonical_temp_dir(tag).unwrap();
        let repo = dir.join("repo");
        fs::create_dir_all(&repo).unwrap();
        checked(
            git_command(&repo).args(["init", "--quiet", "-b", "main"]),
            "git init",
        )
        .unwrap();
        (TempDirGuard(dir), repo)
    }

    fn commit_file(
        repo: &Path,
        relative: &str,
        content: &str,
        executable: bool,
        msg: &str,
    ) -> String {
        let path = repo.join(relative);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&path, content).unwrap();
        #[cfg(unix)]
        if executable {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = fs::metadata(&path).unwrap().permissions();
            perms.set_mode(0o755);
            fs::set_permissions(&path, perms).unwrap();
        }
        #[cfg(not(unix))]
        let _ = executable;
        git(repo, &["add", "--all"]).unwrap();
        git(repo, &["commit", "--quiet", "-m", msg]).unwrap();
        git(repo, &["rev-parse", "HEAD"]).unwrap()
    }

    #[test]
    fn mutation_mode_and_config_defaults() {
        assert_eq!(MutationMode::default(), MutationMode::Off);
        assert!(!MutationMode::Off.is_enabled());
        assert!(MutationMode::Report.is_enabled());
        assert!(MutationMode::Enforce.is_enabled());

        for (raw, expected) in [
            ("off", MutationMode::Off),
            ("REPORT", MutationMode::Report),
            (" enforce ", MutationMode::Enforce),
        ] {
            let parsed: MutationMode = raw.parse().unwrap();
            assert_eq!(parsed, expected);
            assert_eq!(parsed.to_string(), expected.as_str());
        }
        let err = "bogus".parse::<MutationMode>().unwrap_err();
        assert!(err.contains("bogus"), "{err}");

        let cfg = MutationConfig::default();
        assert_eq!(cfg.mode, MutationMode::Off);
        assert_eq!(cfg.budget, 8);
        assert_eq!(cfg.min_kill_pct, 80);
        assert_eq!(cfg.per_mutant_timeout, Duration::from_secs(30));
    }

    #[test]
    fn is_test_source_path_filters_tests_bench_and_docs() {
        for skipped in [
            "tests/integration.rs",
            "src/foo/tests/bar.rs",
            "pkg/math_test.go",
            "src/calc_test.rs",
            "test_calc.py",
            "pkg/test_validator.py",
            "web/app.spec.ts",
            "web/app.test.js",
            "bench/run.py",
            "benches/perf.rs",
            "docs/design.md",
            "Tests/AppTests/ScoreTests.swift",
        ] {
            assert!(is_test_source_path(skipped), "should skip {skipped}");
        }
        for prod in [
            "src/calc.rs",
            "Sources/App/Score.swift",
            "pkg/validator.py",
            "web/util.ts",
            "crates/swarm-queue/src/mutation.rs",
        ] {
            assert!(!is_test_source_path(prod), "should keep {prod}");
        }
    }

    #[test]
    fn p2_mutator_nested_comments_raw_strings_and_byte_columns() {
        let diff = r###"diff --git a/lib.rs b/lib.rs
@@ -3,1 +3,6 @@
 /* outer
+/* inner */ x <= y
+true && false */
+let text = br##"first
+"# x == y
+"##; let s = "é \" == true"; x >= y
"###;
        let mutants = generate_mutants_from_diff(&diff.replace('\n', "\r\n"), 32);
        assert_eq!(mutants.len(), 1, "{mutants:?}");
        let m = &mutants[0];
        assert_eq!((m.line, m.before.as_str()), (8, ">="));
        assert_eq!(m.col, m.original_line.find(">=").unwrap() + 1);
        assert_eq!(m.mutated_line, m.original_line.replace(">=", ">"));
    }

    #[test]
    fn p2_mutator_multiline_literals_resume_at_live_code() {
        for (ext, open, close) in [
            ("py", "r\"\"\"", "\"\"\""),
            ("ts", "`", "`"),
            ("go", "`", "`"),
            ("swift", "#\"\"\"", "\"\"\"#"),
            ("sh", "'", "'"),
            ("c", "/*", "*/"),
        ] {
            let diff = format!(
                "diff --git a/a.{ext} b/a.{ext}\n@@ -1 +1,3 @@\n value = {open}\n+x == y && true\n+{close}; x <= y\n"
            );
            let mutants = generate_mutants_from_diff(&diff, 32);
            assert_eq!(mutants.len(), 1, "{ext}: {mutants:?}");
            assert_eq!(mutants[0].line, 3);
            assert_eq!(mutants[0].before, "<=");
        }
    }

    #[test]
    fn p2_mutator_rust_test_attributes_and_braces_require_code() {
        let source = r##"/* /* inner */ #[cfg(test)]
*/
fn live() {}
#[test] // trailing comment
fn check() {
    let text = r#"
}
"#;
    assert!(!text.is_empty());
}
fn live_again() {}
"##;
        assert_eq!(rust_test_line_set(source), (4..=10).collect());
    }

    #[test]
    fn p2_mutator_commit_uses_context_outside_zero_context_hunks() {
        let (_guard, repo) = init_temp_repo("mut-multiline");
        let original = "text = '''\nold\n'''\nunchanged = a == b\nresult = a < b\n";
        let base = commit_file(&repo, "src/app.py", original, false, "base");
        let edited = original
            .replace("old", "a == b and True")
            .replace("a < b", "a >= b");
        let head = commit_file(&repo, "src/app.py", &edited, false, "edit");
        let mutants = generate_mutants_for_commit(&repo, &base, &head, 32).unwrap();
        assert_eq!(mutants.len(), 1, "{mutants:?}");
        assert_eq!(mutants[0].line, 5);
        assert_eq!(mutants[0].before, ">=");
    }

    #[test]
    fn generates_mutants_across_languages_and_skips_noise() {
        let diff = "\
diff --git a/src/math.rs b/src/math.rs
--- a/src/math.rs
+++ b/src/math.rs
@@ -1,0 +1,23 @@
+use std::io;
+// comment: if a <= b { return true; }
+#[inline]
+pub fn clamp<T>(a: u32, b: u32, limit: u32, _v: Vec<T>) -> u32 {
+    println!(\"debug: a <= b\");
+    let diff = a.saturating_sub(b);
+    if diff <= limit && diff != 0 {
+        return diff;
+    }
+    let name = \"hello == world\".trim();
+    if !name.is_empty() {
+        return limit;
+    }
+    0
+}
+
+#[cfg(test)]
+mod tests {
+    #[test]
+    fn test_clamp() {
+        assert!(clamp::<u8>(5, 2, 10, vec![]) <= 10);
+    }
+}
diff --git a/Sources/App/Score.swift b/Sources/App/Score.swift
--- a/Sources/App/Score.swift
+++ b/Sources/App/Score.swift
@@ -1,0 +1,9 @@
+import Foundation
+func normalize(_ raw: String, delta: Int) -> Int {
+    let cleaned = raw.trimmingCharacters(in: .whitespacesAndNewlines)
+    if cleaned.isEmpty {
+        return 0
+    }
+    let mag = abs(delta)
+    return mag >= 10 ? mag &+ 1 : mag
+}
diff --git a/pkg/validator.py b/pkg/validator.py
--- a/pkg/validator.py
+++ b/pkg/validator.py
@@ -1,0 +1,8 @@
+import os
+# a <= b
+@staticmethod
+def check(text, count):
+    s = text.strip()
+    if count > 0 and s != \"\":
+        return True
+    return False
diff --git a/web/util.ts b/web/util.ts
--- a/web/util.ts
+++ b/web/util.ts
@@ -1,0 +1,10 @@
+import { x } from \"./x\";
+export function compute(raw: string, a: number, b: number): boolean {
+  console.log(\"a === b\");
+  const s = raw.trim();
+  const label = \"a\" + \"b\";
+  if (a < b && s !== label) {
+    return a + b === 0;
+  }
+  return false;
+}
diff --git a/tests/ignored_test.rs b/tests/ignored_test.rs
--- a/tests/ignored_test.rs
+++ b/tests/ignored_test.rs
@@ -1,0 +1,3 @@
+fn t() {
+    assert!(1 <= 2);
+}
diff --git a/README.md b/README.md
--- a/README.md
+++ b/README.md
@@ -1,0 +1,1 @@
+1 <= 2 && true
";

        let mutants = generate_mutants_from_diff(diff, 64);
        assert!(!mutants.is_empty());

        // Excluded files / regions must never appear.
        assert!(mutants.iter().all(|m| m.file != "tests/ignored_test.rs"));
        assert!(mutants.iter().all(|m| m.file != "README.md"));
        // Rust lines 1..=5 (use, comment, attr, generic fn sig, println) and lines 17..=24 (#[cfg(test)]) skipped.
        for m in mutants.iter().filter(|m| m.file == "src/math.rs") {
            assert!(
                (6..=14).contains(&m.line),
                "unexpected rust mutant at line {}: {:?}",
                m.line,
                m
            );
        }
        // String literal `"hello == world"` must not produce an EqualityFlip.
        assert!(
            !mutants.iter().any(|m| m.file == "src/math.rs"
                && m.line == 10
                && m.kind == MutantKind::EqualityFlip),
            "mutated inside string literal: {mutants:?}"
        );
        // String concatenation `"a" + "b"` in TS must not produce an ArithmeticFlip.
        assert!(
            !mutants.iter().any(|m| m.file == "web/util.ts"
                && m.line == 5
                && m.kind == MutantKind::ArithmeticFlip),
            "mutated string concatenation: {mutants:?}"
        );

        // Verify key high-signal operators across all 4 languages.
        assert!(mutants.iter().any(|m| {
            m.file == "src/math.rs"
                && m.kind == MutantKind::OverflowGuard
                && m.before == "saturating_sub"
                && m.after == "wrapping_sub"
        }));
        assert!(mutants.iter().any(|m| {
            m.file == "src/math.rs"
                && m.kind == MutantKind::StringTrim
                && m.after == ".trim_matches('\\0')"
        }));
        assert!(mutants.iter().any(|m| {
            m.file == "Sources/App/Score.swift"
                && m.kind == MutantKind::StringTrim
                && m.after == ".trimmingCharacters(in: [])"
        }));
        assert!(mutants.iter().any(|m| {
            m.file == "Sources/App/Score.swift"
                && m.kind == MutantKind::OverflowGuard
                && m.before == "abs("
                && m.after == "("
        }));
        assert!(mutants.iter().any(|m| {
            m.file == "pkg/validator.py"
                && m.kind == MutantKind::StringTrim
                && m.after == ".strip('\\0')"
        }));
        assert!(mutants.iter().any(|m| {
            m.file == "pkg/validator.py"
                && m.kind == MutantKind::LogicalFlip
                && m.before == " and "
                && m.after == " or "
        }));
        assert!(mutants.iter().any(|m| {
            m.file == "web/util.ts"
                && m.kind == MutantKind::EqualityFlip
                && m.before == "!=="
                && m.after == "==="
        }));
        assert!(mutants.iter().any(|m| {
            m.file == "web/util.ts"
                && m.line == 7
                && m.kind == MutantKind::ArithmeticFlip
                && m.before == " + "
                && m.after == " - "
        }));

        // Priority ordering: highest-priority kinds appear before ArithmeticFlip/ZeroOneLiteral.
        assert!(mutants[0].priority >= MutantKind::BoundaryFlip.priority());
        assert!(mutants.windows(2).all(|w| w[0].priority >= w[1].priority));
    }

    #[test]
    fn budget_spreads_fairly_across_changed_files() {
        let mut diff = String::from("diff --git a/src/huge.rs b/src/huge.rs\n@@ -1,0 +1,12 @@\n");
        for i in 0..10 {
            diff.push_str(&format!("+    let v{i} = a <= b;\n"));
        }
        diff.push_str(
            "diff --git a/src/small.rs b/src/small.rs\n@@ -1,0 +1,2 @@\n+    let ok = x == y;\n+    let ok2 = x != z;\n",
        );

        let selected = generate_mutants_from_diff(&diff, 4);
        assert_eq!(selected.len(), 4);
        let huge_count = selected.iter().filter(|m| m.file == "src/huge.rs").count();
        let small_count = selected.iter().filter(|m| m.file == "src/small.rs").count();
        assert_eq!(huge_count, 2);
        assert_eq!(small_count, 2);
    }

    #[test]
    fn kill_rate_math_excludes_uncompiled_and_formats_diagnostics() {
        let mk = |id: &str, file: &str, line: usize, status: MutantStatus, tests: &[&str]| {
            MutantOutcome {
                spec: MutantSpec {
                    id: id.to_owned(),
                    file: file.to_owned(),
                    line,
                    col: 8,
                    kind: MutantKind::BoundaryFlip,
                    before: "<=".to_owned(),
                    after: "<".to_owned(),
                    original_line: "    if a <= b {".to_owned(),
                    mutated_line: "    if a < b {".to_owned(),
                    priority: MutantKind::BoundaryFlip.priority(),
                },
                status,
                elapsed_ms: 12,
                killing_tests: tests.iter().map(|s| (*s).to_owned()).collect(),
                detail: String::new(),
            }
        };

        // 1 killed, 1 survived, 10 uncompiled -> effective = 2 -> 50% (NOT inflated by uncompiled!).
        let mut outcomes = vec![
            mk(
                "M001",
                "src/a.rs",
                10,
                MutantStatus::Killed,
                &["t_one", "t_two"],
            ),
            mk("M002", "src/a.rs", 14, MutantStatus::Survived, &[]),
        ];
        for i in 0..10 {
            outcomes.push(mk(
                &format!("M{:03}", i + 3),
                "src/a.rs",
                20 + i,
                MutantStatus::Uncompiled,
                &[],
            ));
        }
        let report = MutationReport::from_outcomes(
            "base".to_owned(),
            "head".to_owned(),
            outcomes.len(),
            outcomes,
        );
        assert_eq!(report.killed, 1);
        assert_eq!(report.survived, 1);
        assert_eq!(report.uncompiled, 10);
        assert_eq!(report.kill_rate_pct, 50);
        assert!(!report.passes(80));
        assert!(report.passes(50));

        let diag = report.format_diagnostic(80);
        assert!(diag.contains("src/a.rs:14"), "{diag}");
        assert!(diag.contains("`<=` -> `<`"), "{diag}");

        // Deduplicated causal edges only from Killed mutants.
        let edges = report.causal_test_edges();
        assert_eq!(
            edges,
            vec![
                ("src/a.rs".to_owned(), "t_one".to_owned()),
                ("src/a.rs".to_owned(), "t_two".to_owned()),
            ]
        );

        assert_eq!(compute_kill_rate_pct(0, 0, 0), 0);
        assert_eq!(compute_kill_rate_pct(2, 1, 1), 50);

        // Compile error heuristics handle short TS tokens without panicking.
        assert!(looks_like_compile_error(
            "src/a.ts(3,5): error TS2322: bad type"
        ));
        assert!(looks_like_compile_error("SyntaxError: invalid syntax"));
        assert!(!looks_like_compile_error("TS23"));
        assert!(!looks_like_compile_error("AssertionError: expected TS2322"));
    }

    #[test]
    fn p1_mutation_timeout_does_not_kill_or_bypass_threshold() {
        let report = MutationReport {
            timed_out: 1,
            tested: 1,
            total_generated: 1,
            ..MutationReport::default()
        };
        assert_eq!(compute_kill_rate_pct(0, 1, 0), 0);
        assert_eq!(compute_kill_rate_pct(1, 1, 0), 50);
        assert!(!report.passes(1));
        let diag = report.format_diagnostic(80);
        assert!(
            diag.contains("0/1 killed") && diag.contains("1 timed out"),
            "{diag}"
        );
        let legacy = report
            .to_json()
            .replace("\"kill_rate_pct\":0", "\"kill_rate_pct\":100");
        assert_eq!(MutationReport::from_json(&legacy).unwrap().kill_rate_pct, 0);
    }

    #[test]
    fn p1_mutation_go_compile_errors_exclude_test_logs() {
        for message in [
            "./calc.go:6:12: invalid operation: x + y (mismatched types int and bool)",
            "pkg/calc.go:9:3: undefined: limit",
            "./calc.go:17: cannot use true as int value in return statement",
        ] {
            assert!(looks_like_compile_error(message), "{message}");
        }
        assert!(!looks_like_compile_error(
            "--- FAIL: TestLimit\n    calc_test.go:12: got 3, want 2"
        ));
    }

    #[test]
    fn p1_mutation_empty_and_zero_budget_fail_enforce() {
        let (_guard, repo) = init_temp_repo("mut-empty");
        let base = commit_file(&repo, "lib.rs", "// initial\n", false, "base");
        let head = commit_file(
            &repo,
            "lib.rs",
            "fn ok() -> bool {\n    true\n}\n",
            false,
            "head",
        );
        let ctx = RunContext::isolated(false);
        for (start, budget) in [(&head, 8), (&base, 0)] {
            let config = MutationConfig {
                mode: MutationMode::Enforce,
                min_kill_pct: 0,
                budget,
                ..MutationConfig::default()
            };
            let result = verify_range(&repo, start, &head, "true", &config, &ctx).unwrap();
            assert!(result.test_passed);
            assert!(!result.passed);
            let proof = result.mutation.unwrap();
            assert_eq!(proof.kill_rate_pct, 0);
            assert!(proof.format_diagnostic(0).contains("no effective mutants"));
        }
    }

    #[test]
    fn p1_mutation_certificate_binds_exact_tree_and_command() {
        let (guard, repo) = init_temp_repo("mut-bound");
        let base = commit_file(&repo, "lib.rs", "// initial\n", false, "base");
        let head = commit_file(
            &repo,
            "lib.rs",
            "fn ok(x: i32) -> bool {\n    x <= 5\n}\n",
            false,
            "head",
        );
        let ctx = RunContext::isolated(false);
        let config = MutationConfig {
            mode: MutationMode::Report,
            ..MutationConfig::default()
        };
        let result = verify_range(&repo, &base, &head, "true", &config, &ctx).unwrap();
        let proof = result.mutation.unwrap();
        assert!(proof.tested > 0);
        let path = save_proof_certificate(&guard.0, &proof).unwrap();
        let bytes = worker_git::read_no_follow(&path, MAX_PROOF_CERT_BYTES).unwrap();
        let json = parse_json(std::str::from_utf8(&bytes).unwrap()).unwrap();
        let expected_tree = git(&repo, &["rev-parse", "HEAD^{tree}"]).unwrap();
        assert_eq!(req_str(&json, "tree_hash").unwrap(), expected_tree);
        assert_eq!(
            req_str(&json, "cmd_hash").unwrap(),
            crate::sha256::sha256_hex(b"true")
        );
        assert_ne!(proof.cmd_hash, mutation_command_hash("false", &[], None));
        assert_ne!(
            proof.cmd_hash,
            mutation_command_hash("true", &["false".into()], None)
        );
        assert_eq!(load_proof_certificate(&guard.0).unwrap(), proof.report);
    }

    #[test]
    fn proof_certificate_round_trips_and_refuses_symlinks() {
        let dir = create_canonical_temp_dir("proof-cert").unwrap();
        let _guard = TempDirGuard(dir.clone());

        let report = MutationReport::from_outcomes(
            "0123456789abcdef0123456789abcdef01234567".to_owned(),
            "fedcba9876543210fedcba9876543210fedcba98".to_owned(),
            2,
            vec![
                MutantOutcome {
                    spec: MutantSpec {
                        id: "M001".to_owned(),
                        file: "src/lib.rs".to_owned(),
                        line: 12,
                        col: 5,
                        kind: MutantKind::StringTrim,
                        before: ".trim()".to_owned(),
                        after: ".trim_matches('\\0')".to_owned(),
                        original_line: "    s.trim()".to_owned(),
                        mutated_line: "    s.trim_matches('\\0')".to_owned(),
                        priority: MutantKind::StringTrim.priority(),
                    },
                    status: MutantStatus::Killed,
                    elapsed_ms: 42,
                    killing_tests: vec!["trim_tests::strips_spaces".to_owned()],
                    detail: "assertion failed: \"a\" != \" a \"".to_owned(),
                },
                MutantOutcome {
                    spec: MutantSpec {
                        id: "M002".to_owned(),
                        file: "src/lib.rs".to_owned(),
                        line: 20,
                        col: 9,
                        kind: MutantKind::OverflowGuard,
                        before: "saturating_sub".to_owned(),
                        after: "wrapping_sub".to_owned(),
                        original_line: "    x.saturating_sub(y)".to_owned(),
                        mutated_line: "    x.wrapping_sub(y)".to_owned(),
                        priority: MutantKind::OverflowGuard.priority(),
                    },
                    status: MutantStatus::Survived,
                    elapsed_ms: 35,
                    killing_tests: Vec::new(),
                    detail: "passed\nwithout failure".to_owned(),
                },
            ],
        );

        let cert_path = save_proof_certificate(&dir, &report).unwrap();
        assert_eq!(cert_path, dir.join(PROOF_CERTIFICATE_FILE));
        let loaded = load_proof_certificate(&dir).unwrap();
        assert_eq!(loaded, report);

        // Symlinked certificate must be refused by `load_proof_certificate`.
        let link_dir = dir.join("linked");
        fs::create_dir_all(&link_dir).unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&cert_path, link_dir.join(PROOF_CERTIFICATE_FILE)).unwrap();
            assert!(load_proof_certificate(&link_dir).is_none());
        }
    }

    #[test]
    fn end_to_end_mutation_gate_weak_strong_uncompiled_and_restore() {
        let (_dir_guard, repo) = init_temp_repo("mut-e2e");
        let base = commit_file(&repo, "src/calc.rs", "// baseline\n", true, "base");
        let head_src = "pub fn in_range(x: i32, limit: i32) -> bool {\n    x <= limit\n}\n";
        let head = commit_file(&repo, "src/calc.rs", head_src, true, "add in_range");

        let ctx = RunContext::isolated(false);
        let mut checkouts = DetachedCheckoutGuard::new("mut-e2e-work").unwrap();
        let tree = checkouts.checkout(&repo, "work", &head).unwrap();

        let cfg = MutationConfig {
            mode: MutationMode::Enforce,
            budget: 8,
            min_kill_pct: 80,
            per_mutant_timeout: Duration::from_secs(5),
        };

        // 1. Weak test suite -> mutant survives (kill rate 0%) and file is cleanly restored.
        let weak_cmd = "grep -q 'in_range' src/calc.rs";
        let weak_report =
            run_mutation_gate(&tree, &base, &head, weak_cmd, &[], &cfg, &ctx).unwrap();
        assert_eq!(weak_report.tested, 1);
        assert_eq!(weak_report.survived, 1);
        assert_eq!(weak_report.kill_rate_pct, 0);
        assert!(!weak_report.passes(cfg.min_kill_pct));
        assert_eq!(
            worker_git::read_tree_file(&tree, "src/calc.rs", MAX_MUTANT_FILE_BYTES).unwrap(),
            head_src.as_bytes()
        );
        #[cfg(unix)]
        {
            let checkout = worker_git::open_tree(&tree).unwrap();
            assert!(is_tree_file_executable(&checkout, Path::new("src/calc.rs")));
        }

        // 2. Strong test suite -> mutant killed with causal test ID captured.
        let strong_cmd =
            "if grep -q 'x <= limit' src/calc.rs; then echo 'test calc::boundary ... ok'; else echo 'test calc::boundary ... FAILED'; exit 1; fi";
        let strong_report =
            run_mutation_gate(&tree, &base, &head, strong_cmd, &[], &cfg, &ctx).unwrap();
        assert_eq!(strong_report.tested, 1);
        assert_eq!(strong_report.killed, 1);
        assert_eq!(strong_report.survived, 0);
        assert_eq!(strong_report.kill_rate_pct, 100);
        assert!(strong_report.passes(cfg.min_kill_pct));
        assert_eq!(
            strong_report.outcomes[0].killing_tests,
            vec!["calc::boundary".to_owned()]
        );
        assert_eq!(
            strong_report.causal_test_edges(),
            vec![("src/calc.rs".to_owned(), "calc::boundary".to_owned())]
        );
        assert_eq!(
            worker_git::read_tree_file(&tree, "src/calc.rs", MAX_MUTANT_FILE_BYTES).unwrap(),
            head_src.as_bytes()
        );

        // 3. Compile-error output without failing test IDs -> classified Uncompiled.
        let compile_err_cmd =
            "if grep -q 'x <= limit' src/calc.rs; then exit 0; else echo 'error[E0308]: mismatched types'; echo 'error: could not compile `calc`'; exit 101; fi";
        let uncompiled_report =
            run_mutation_gate(&tree, &base, &head, compile_err_cmd, &[], &cfg, &ctx).unwrap();
        assert_eq!(uncompiled_report.tested, 1);
        assert_eq!(uncompiled_report.uncompiled, 1);
        assert_eq!(uncompiled_report.killed, 0);
        assert_eq!(uncompiled_report.survived, 0);
        assert_eq!(uncompiled_report.kill_rate_pct, 0);
        assert!(!uncompiled_report.passes(0));

        // 3b. Acceptance command can kill a mutant that test_cmd missed.
        let accept_kill = run_mutation_gate(
            &tree,
            &base,
            &head,
            weak_cmd,
            &[strong_cmd.to_owned()],
            &cfg,
            &ctx,
        )
        .unwrap();
        assert_eq!(accept_kill.killed, 1);
        assert_eq!(accept_kill.kill_rate_pct, 100);

        // 4. Standalone `verify_range` honors Enforce vs Report mode and produces valid JSON.
        let enforced_fail = verify_range(&repo, &base, &head, weak_cmd, &cfg, &ctx).unwrap();
        assert!(enforced_fail.test_passed);
        assert!(!enforced_fail.passed);
        assert!(parse_json(&enforced_fail.to_json()).is_ok());
        assert!(enforced_fail.render().contains("FAIL"));

        let report_cfg = MutationConfig {
            mode: MutationMode::Report,
            ..cfg.clone()
        };
        let reported_pass = verify_range(&repo, &base, &head, weak_cmd, &report_cfg, &ctx).unwrap();
        assert!(reported_pass.test_passed);
        assert!(reported_pass.passed);

        let enforced_pass = verify_range(&repo, &base, &head, strong_cmd, &cfg, &ctx).unwrap();
        assert!(enforced_pass.passed);
        assert_eq!(enforced_pass.mutation.as_ref().unwrap().kill_rate_pct, 100);
    }

    #[test]
    fn commit_diff_skips_edits_inside_existing_rust_cfg_test_block() {
        let (_dir_guard, repo) = init_temp_repo("mut-cfg-test");
        let v1 = "\
pub fn add(a: i32, b: i32) -> i32 {
    a + b
}

#[cfg(test)]
mod tests {
    #[test]
    fn existing() {
        assert!(1 <= 2);
    }
}
";
        let v2 = "\
pub fn add(a: i32, b: i32) -> i32 {
    a + b
}

#[cfg(test)]
mod tests {
    #[test]
    fn existing() {
        assert!(1 <= 2);
        assert!(3 >= 2 && true);
    }
}
";
        let base = commit_file(&repo, "src/lib.rs", v1, false, "base");
        let head = commit_file(&repo, "src/lib.rs", v2, false, "test only edit");
        let mutants = generate_mutants_for_commit(&repo, &base, &head, 8).unwrap();
        assert!(
            mutants.is_empty(),
            "edits inside existing #[cfg(test)] should produce 0 mutants: {mutants:?}"
        );
    }

    #[test]
    fn compare_candidates_catches_crash_and_stdout_divergence() {
        let (_dir_guard, repo) = init_temp_repo("diff-probe-e2e");

        let safe_script = "\
#!/bin/sh
case \"$SWARM_PROBE_INPUT\" in
  -9223372036854775808) echo \"9223372036854775807\"; exit 0 ;;
  \"  hi  \") echo \"hi\"; exit 0 ;;
  *) echo \"ok:$SWARM_PROBE_INPUT\"; exit 0 ;;
esac
";
        let buggy_script = "\
#!/bin/sh
case \"$SWARM_PROBE_INPUT\" in
  -9223372036854775808) echo \"Fatal error: integer overflow\" >&2; exit 2 ;;
  \"  hi  \") echo \"  hi  \"; exit 0 ;;
  *) echo \"ok:$SWARM_PROBE_INPUT\"; exit 0 ;;
esac
";
        let ref_a = commit_file(&repo, "probe.sh", safe_script, true, "safe candidate");
        let ref_b = commit_file(&repo, "probe.sh", buggy_script, true, "buggy candidate");

        let ctx = RunContext::isolated(false);
        let inputs = [
            "42".to_owned(),
            "-5".to_owned(),
            "-9223372036854775808".to_owned(),
            "  hi  ".to_owned(),
        ];
        let report = compare_candidates(
            &repo,
            &ref_a,
            &ref_b,
            "sh probe.sh",
            &inputs,
            Duration::from_secs(5),
            &ctx,
        )
        .unwrap();

        assert_eq!(report.probes_run, 4);
        assert_eq!(report.agreements, 2);
        assert_eq!(report.disagreements.len(), 2);

        let crash = &report.disagreements[0];
        assert_eq!(crash.input, "-9223372036854775808");
        assert_eq!(crash.ref_a_exit, Some(0));
        assert_eq!(crash.ref_b_exit, Some(2));
        assert!(
            crash.ref_b_output.contains("overflow"),
            "{}",
            crash.ref_b_output
        );

        let ws = &report.disagreements[1];
        assert_eq!(ws.input, "  hi  ");
        assert_eq!(ws.ref_a_exit, Some(0));
        assert_eq!(ws.ref_b_exit, Some(0));
        assert_eq!(ws.reason, "stdout divergence");
        assert_eq!(ws.ref_a_output, "hi\n");
        assert_eq!(ws.ref_b_output, "  hi  \n");

        assert!(parse_json(&report.to_json()).is_ok());
        assert!(report.render().contains("2 disagreed"));
    }

    #[test]
    fn mutation_gate_with_env_propagates_cache_env_handles_exit_86_and_reads_manifest() {
        let (_dir_guard, repo) = init_temp_repo("mut-delegated");
        let base = commit_file(
            &repo,
            "Sources/Cap.swift",
            "func ok() -> Bool { true }\n",
            false,
            "base",
        );
        let head = commit_file(
            &repo,
            "Sources/Cap.swift",
            "func allows(_ x: Int) -> Bool {\n    return x <= 100\n}\n",
            false,
            "add allows",
        );

        let mut extra = BTreeMap::new();
        extra.insert(
            "SWARM_DERIVED_DATA".to_owned(),
            "/tmp/fake-derived".to_owned(),
        );
        extra.insert("PD_BUILD_JOBS".to_owned(), "4".to_owned());

        // Fast gate checks cache env + SWARM_CHANGED_FILES_FILE, then exits 86 to request
        // escalation to full_cmd. Exit 86 must NOT count as a killed mutant!
        let fast_cmd = r#"test "$SWARM_DERIVED_DATA" = "/tmp/fake-derived" && test "$PD_BUILD_JOBS" = "4" && grep -Fq "Sources/Cap.swift" "$SWARM_CHANGED_FILES_FILE" && exit 86"#;
        // Full gate fails on the mutated line and writes a Swift JSONL test manifest entry.
        let full_cmd = r#"if grep -Fq "x <= 100" Sources/Cap.swift; then
  printf '{"id":"CapTests::allowsBoundary","outcome":"pass"}\n' > "$SWARM_TEST_MANIFEST"
  exit 0
else
  printf '{"id":"CapTests::allowsBoundary","outcome":"fail"}\n' > "$SWARM_TEST_MANIFEST"
  exit 1
fi"#;
        let dcfg = DelegatedGateConfig::new(full_cmd).with_fast_cmd(fast_cmd);
        let env = MutationEnv {
            extra_env: Some(&extra),
            delegated: Some(&dcfg),
            full_timeout: Some(Duration::from_secs(10)),
            baseline_timeout: Some(Duration::from_secs(10)),
        };
        let cfg = MutationConfig {
            mode: MutationMode::Enforce,
            budget: 4,
            min_kill_pct: 80,
            per_mutant_timeout: Duration::from_secs(5),
        };
        let ctx = RunContext::isolated(false);
        let report =
            run_mutation_gate_with_env(&repo, &base, &head, full_cmd, &[], &cfg, &env, &ctx)
                .unwrap();
        assert!(report.killed >= 1, "{report:?}");
        assert_eq!(report.kill_rate_pct, 100, "{report:?}");
        let edges = report.causal_test_edges();
        assert!(
            edges.contains(&(
                "Sources/Cap.swift".to_owned(),
                "CapTests::allowsBoundary".to_owned()
            )),
            "expected killing test from SWARM_TEST_MANIFEST: {edges:?}"
        );

        // Verify that if full_cmd passes despite mutation, exit 86 from fast_cmd does NOT
        // falsely mark the mutant killed.
        let weak_full = "exit 0";
        let weak_dcfg = DelegatedGateConfig::new(weak_full).with_fast_cmd(fast_cmd);
        let weak_env = MutationEnv {
            extra_env: Some(&extra),
            delegated: Some(&weak_dcfg),
            full_timeout: Some(Duration::from_secs(10)),
            baseline_timeout: Some(Duration::from_secs(10)),
        };
        let weak_report =
            run_mutation_gate_with_env(&repo, &base, &head, weak_full, &[], &cfg, &weak_env, &ctx)
                .unwrap();
        assert_eq!(
            weak_report.killed, 0,
            "exit 86 must not count as killed: {weak_report:?}"
        );
        assert!(weak_report.survived >= 1, "{weak_report:?}");
    }

    #[test]
    fn verify_range_with_env_reuses_persistent_warm_gate_slot() {
        let (tmp_guard, repo) = init_temp_repo("verify-warm-slot");
        let base = commit_file(
            &repo,
            "Sources/Score.swift",
            "func base() -> Int { 1 }\n",
            false,
            "base",
        );
        let head = commit_file(
            &repo,
            "Sources/Score.swift",
            "func bonus(_ x: Int) -> Int {\n    return x >= 10 ? 2 : 0\n}\n",
            false,
            "add bonus",
        );

        let slots_dir = tmp_guard.0.join("slots");
        let cache_dir = tmp_guard.0.join("cache");
        let mut cfg = SwarmConfig::default();
        cfg.repo.id = "verify-warm-test".to_owned();
        cfg.slots.root = slots_dir.join("verify-warm-test").display().to_string();
        cfg.slots.disk_floor_gb = 0.0;
        cfg.cache.shared_root = cache_dir.join("verify-warm-test").display().to_string();
        cfg.cache.env.insert(
            "SWARM_DERIVED_DATA".to_owned(),
            "{slot_dir}/derived".to_owned(),
        );
        cfg.gate.full_cmd = Some("true".to_owned());

        // Test command writes a warm build stamp into $SWARM_DERIVED_DATA and checks the mutation.
        let script = r#"test -n "$SWARM_DERIVED_DATA" && mkdir -p "$SWARM_DERIVED_DATA" && echo warm > "$SWARM_DERIVED_DATA/stamp" && grep -Fq "x >= 10" Sources/Score.swift"#;
        let mcfg = MutationConfig {
            mode: MutationMode::Enforce,
            budget: 2,
            min_kill_pct: 80,
            per_mutant_timeout: Duration::from_secs(10),
        };
        let ctx = RunContext::isolated(false);
        let res = verify_range_with_env(
            &repo,
            &base,
            &head,
            script,
            &mcfg,
            &MutationEnv::default(),
            Some(&cfg),
            &ctx,
        )
        .unwrap();
        assert!(res.passed, "{res:?}");
        let stamp = slots_dir.join("verify-warm-test/gate/derived/stamp");
        assert!(
            stamp.is_file(),
            "expected verify_range_with_env to populate warm gate/derived at {}",
            stamp.display()
        );
    }

    #[test]
    fn resolve_mutation_timeout_prefers_explicit_then_config_then_gate_tiers() {
        assert_eq!(
            resolve_mutation_timeout(Some(90), None, None, None),
            Duration::from_secs(90)
        );
        assert_eq!(
            resolve_mutation_timeout(None, None, None, None),
            Duration::from_secs(DEFAULT_PER_MUTANT_TIMEOUT_SECS)
        );
        let mut cfg = SwarmConfig::default();
        cfg.gate.timeout_s = 600;
        cfg.gate.fast_timeout_s = 180;
        cfg.gate.fast_cmd = Some("scripts/verify fast".to_owned());
        assert_eq!(
            resolve_mutation_timeout(None, Some(&cfg), None, None),
            Duration::from_secs(180)
        );
        cfg.protect.mutation_timeout_s = Some(240);
        assert_eq!(
            resolve_mutation_timeout(None, Some(&cfg), None, None),
            Duration::from_secs(240)
        );
        cfg.protect.mutation_timeout_s = None;
        cfg.gate.fast_cmd = None;
        assert_eq!(
            resolve_mutation_timeout(None, Some(&cfg), None, None),
            Duration::from_secs(600)
        );
    }
}
