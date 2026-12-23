//! Unified repository configuration (`swarm.toml` + `.swarm/local.toml`).
//!
//! Resolution precedence (highest wins):
//! CLI flags > `SWARM_*` env > `<repo>/.swarm/local.toml` > `<repo>/swarm.toml` > defaults.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use swarm_workspace::SlotPool;

use crate::sha256::sha256_hex;
use crate::toml_lite::{TomlDoc, TomlVal};

/// Current `swarm.toml` schema version.
pub const SCHEMA_VERSION: u32 = 1;

/// Default unified disk floor (GiB) matching broker/governor EMERGENCY threshold.
pub const DEFAULT_DISK_FLOOR_GB: f64 = 8.0;

/// Relative path to shareable repository configuration.
pub const REPO_CONFIG_FILE: &str = "swarm.toml";

/// Relative path to gitignored machine-local override configuration.
pub const LOCAL_CONFIG_FILE: &str = ".swarm/local.toml";

/// Unified Swarmspace repository configuration.
#[derive(Debug, Clone, PartialEq)]
pub struct SwarmConfig {
    pub schema_version: u32,
    pub repo: RepoConfig,
    pub gate: GateConfig,
    pub calibration: CalibrationConfig,
    pub profile: ProfileConfig,
    pub slots: SlotsConfig,
    pub broker: BrokerConfig,
    pub protect: ProtectConfig,
    pub cache: CacheConfig,
    pub git: GitConfig,
    pub worker: WorkerConfig,
    pub sandbox: SandboxSectionConfig,
    pub sidecars: BTreeMap<String, SidecarTableConfig>,
    pub pricing: BTreeMap<String, PricingRateConfig>,
}

/// Ephemeral per-slot sidecar definition (`[sidecars.<name>]`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SidecarTableConfig {
    pub kind: String,
    pub template: Option<String>,
    pub init_sql: Option<String>,
}

/// `[sandbox]` table configuring default-on OS / microVM isolation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxSectionConfig {
    pub mode: String,
    pub gate_network: bool,
    pub worker_network: bool,
    pub cpu_quota_pct: Option<u32>,
    pub memory_max_mb: Option<u64>,
}

impl Default for SandboxSectionConfig {
    fn default() -> Self {
        Self {
            mode: "auto".to_owned(),
            gate_network: false,
            worker_network: true,
            cpu_quota_pct: None,
            memory_max_mb: None,
        }
    }
}

impl SandboxSectionConfig {
    pub fn is_default(&self) -> bool {
        self == &Self::default()
    }
}

/// Token-to-USD pricing override for a model (`[pricing.<model>]`).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct PricingRateConfig {
    pub input_per_m: f64,
    pub cached_per_m: f64,
    pub output_per_m: f64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GitConfig {
    /// Git commit author name (`"inherit"` reads `git config user.name` from the source repo).
    pub author_name: Option<String>,
    /// Git commit author email (`"inherit"` reads `git config user.email` from the source repo).
    pub author_email: Option<String>,
    /// Optional suffix appended to packaged commit subjects (e.g. `"[ci skip]"`).
    pub commit_subject_suffix: Option<String>,
    /// Publish verified commits incrementally each time `verified-watermark` advances.
    pub incremental_publish: bool,
}

impl GitConfig {
    pub fn is_default(&self) -> bool {
        self.author_name.is_none()
            && self.author_email.is_none()
            && self.commit_subject_suffix.is_none()
            && !self.incremental_publish
    }

    /// Resolve concrete author identity and commit subject suffix for `repo`.
    pub fn resolve_commit_style(&self, repo: &Path) -> CommitStyle {
        let resolve_git = |field: &Option<String>, key: &str| -> Option<String> {
            let raw = field.as_deref()?.trim();
            if raw.is_empty() {
                return None;
            }
            if raw.eq_ignore_ascii_case("inherit") {
                // git_command supplies a default identity for commits. Read
                // configured scopes explicitly so it cannot mask inheritance.
                return ["--worktree", "--local", "--global", "--system"]
                    .into_iter()
                    .find_map(|scope| {
                        crate::process::git_command(repo)
                            .args(["config", scope, "--includes", "--get", key])
                            .output()
                            .ok()
                            .filter(|out| out.status.success())
                            .and_then(|out| String::from_utf8(out.stdout).ok())
                            .map(|s| s.trim().to_owned())
                            .filter(|s| !s.is_empty())
                    });
            }
            Some(raw.to_owned())
        };
        CommitStyle {
            author_name: resolve_git(&self.author_name, "user.name"),
            author_email: resolve_git(&self.author_email, "user.email"),
            subject_suffix: self
                .commit_subject_suffix
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
        }
    }
}

/// Resolved commit author and subject suffix applied when packaging submissions.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CommitStyle {
    pub author_name: Option<String>,
    pub author_email: Option<String>,
    pub subject_suffix: Option<String>,
}

impl CommitStyle {
    /// Append `subject_suffix` to the first line of `message` if configured and
    /// not already present on that line.
    pub fn apply_to_message(&self, message: &str) -> String {
        let Some(ref suffix) = self.subject_suffix else {
            return message.to_owned();
        };
        if suffix.is_empty() {
            return message.to_owned();
        }
        match message.split_once('\n') {
            Some((first, rest)) => {
                if first.contains(suffix.as_str()) {
                    message.to_owned()
                } else {
                    format!("{first} {suffix}\n{rest}")
                }
            }
            None => {
                if message.contains(suffix.as_str()) {
                    message.to_owned()
                } else {
                    format!("{message} {suffix}")
                }
            }
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct WorkerConfig {
    pub collaboration: Option<String>,
    pub plan_reviewer: Option<String>,
    /// Optional repo-specific instructions injected into every worker prompt.
    pub preamble: Option<String>,
    /// Extra environment variables exported into worker and gate processes.
    pub env: BTreeMap<String, String>,
    /// Follow-up tasks workers may add with `.swarm/spawn` (also enables
    /// `.swarm/blocked-on`). `0` disables both.
    pub max_spawn: usize,
    pub max_spawn_explicit: bool,
    /// Optional per-worker USD cap passed to the built-in Claude Code runner
    /// (`--max-budget-usd`). Defaults to `1` when unset.
    pub max_budget_usd: Option<f64>,
}

impl WorkerConfig {
    pub fn is_default(&self) -> bool {
        self.preamble.is_none()
            && self.env.is_empty()
            && self.collaboration.is_none()
            && self.plan_reviewer.is_none()
            && !self.max_spawn_explicit
            && self.max_spawn == 0
            && self.max_budget_usd.is_none()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RepoConfig {
    pub id: String,
    pub ecosystem: String,
    pub toolchain_fingerprint: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GateConfig {
    pub full_cmd: Option<String>,
    pub fast_cmd: Option<String>,
    pub timeout_s: u64,
    pub fast_timeout_s: u64,
    pub always_full: Vec<String>,
    /// Compile-only command run in a worker's own checkout, outside the
    /// build broker, before `.swarm/land` queues its work.
    pub check_cmd: Option<String>,
    /// Reruns of a red gate that names failing tests (`0` = off).
    pub flake_retries: u32,
    /// Optional cheaper rerun command; failing test IDs are listed in the
    /// file named by `$SWARM_RERUN_TESTS`.
    pub flake_rerun_cmd: Option<String>,
    /// Shell text every gate, check and `accept:` command the coordinator
    /// runs is started through, as `<wrapper> sh -c '<command>'`. Meant for
    /// an OS sandbox. Off when unset.
    pub wrapper: Option<String>,
    /// Allow baseline verification to reuse a cached full/train verdict from an
    /// earlier landed commit with the exact same tree and command.
    pub reuse_landed_baseline: bool,
}

impl Default for GateConfig {
    fn default() -> Self {
        Self {
            full_cmd: None,
            fast_cmd: None,
            timeout_s: 300,
            fast_timeout_s: 90,
            always_full: Vec::new(),
            check_cmd: None,
            flake_retries: 0,
            flake_rerun_cmd: None,
            wrapper: None,
            reuse_landed_baseline: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct CalibrationConfig {
    pub calibrated_at_unix: u64,
    pub base_sha: String,
    pub host_fingerprint: String,
    pub stale_after_days: u64,
    pub stale_after_commits: u64,
    pub cold_s: f64,
    pub warm_s: f64,
    pub noop_s: f64,
    pub fast_warm_s: Option<f64>,
    pub warm_cv: f64,
    pub peak_rss_mb: u64,
    pub checkout_mb: u64,
    pub build_artifacts_mb: u64,
    pub cow_supported: bool,
    pub exclusive: bool,
    pub exclusivity_reason: String,
    pub parallel_scaling_ratio: Option<f64>,
}

impl Default for CalibrationConfig {
    fn default() -> Self {
        Self {
            calibrated_at_unix: 0,
            base_sha: String::new(),
            host_fingerprint: String::new(),
            stale_after_days: 14,
            stale_after_commits: 200,
            cold_s: 0.0,
            warm_s: 0.0,
            noop_s: 0.0,
            fast_warm_s: None,
            warm_cv: 0.0,
            peak_rss_mb: 0,
            checkout_mb: 0,
            build_artifacts_mb: 0,
            cow_supported: false,
            exclusive: false,
            exclusivity_reason: String::new(),
            parallel_scaling_ratio: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileConfig {
    pub pinned: bool,
    pub landing_mode: String,
    pub publish_policy: String,
    /// Optional conflict union policy (`"off"` | `"all"` | `"append-only"` | `"structural"`).
    pub union_mode: Option<String>,
    /// Symbol-level SSI concurrency guard (`"off"` | `"escalate"` | `"strict"`).
    pub ssi: String,
    /// Start workers concurrently with the baseline test gate when safe.
    pub eager_workers: bool,
    /// Use zero-token static structural routing before calling a planner LLM.
    pub static_routing: bool,
    pub max_concurrent_agents: usize,
    pub max_concurrent_builds: usize,
    pub gate_lanes: usize,
    pub train_max_batch: usize,
    pub preserve_tmpdir: bool,
}

impl Default for ProfileConfig {
    fn default() -> Self {
        Self {
            pinned: false,
            landing_mode: "land".to_owned(),
            publish_policy: "ff-clean".to_owned(),
            union_mode: None,
            ssi: "off".to_owned(),
            eager_workers: false,
            static_routing: false,
            max_concurrent_agents: 4,
            max_concurrent_builds: 1,
            gate_lanes: 1,
            // The same default a run without a configuration file uses.
            train_max_batch: crate::train::DEFAULT_MAX_TRAIN_SIZE,
            preserve_tmpdir: cfg!(target_os = "macos"),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SlotsConfig {
    pub root: String,
    pub worker_slots: usize,
    pub build_slots: usize,
    pub disk_floor_gb: f64,
    pub max_total_disk_gb: f64,
}

impl Default for SlotsConfig {
    fn default() -> Self {
        Self {
            root: String::new(),
            worker_slots: 4,
            build_slots: 1,
            disk_floor_gb: DEFAULT_DISK_FLOOR_GB,
            max_total_disk_gb: 24.0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrokerConfig {
    /// `"allow"` | `"fast-only"` | `"shed"`
    pub self_check: String,
    pub max_self_check_queue: usize,
    pub heavy_commands: Vec<String>,
}

impl Default for BrokerConfig {
    fn default() -> Self {
        Self {
            self_check: "allow".to_owned(),
            max_self_check_queue: 2,
            heavy_commands: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Eq)]
pub struct ProtectConfig {
    /// `"lines"` | `"semantic"` | `"strict"` | `"identity"`
    pub mode: String,
    /// Whether `[protect] mode` was explicitly written in `swarm.toml` / `.swarm/local.toml`
    /// (not serialized; used so planner profile defaults never silently downgrade an
    /// explicit repository protection mode).
    pub mode_explicit: bool,
    pub assertion_balance: bool,
    /// `"off"` | `"report"` | `"enforce"`
    pub mutation_gate: String,
    pub mutation_budget: usize,
    pub mutation_min_kill: u8,
    /// Optional per-mutant test timeout in seconds. When unset, mutation runs
    /// derive their timeout from `[gate] fast_timeout_s` / `timeout_s` (or the
    /// 30 s default when uncalibrated).
    pub mutation_timeout_s: Option<u64>,
    /// Semantic interaction guard (`"off"` | `"report"` | `"enforce"`).
    pub interaction_guard: String,
}

impl PartialEq for ProtectConfig {
    fn eq(&self, other: &Self) -> bool {
        self.mode == other.mode
            && self.assertion_balance == other.assertion_balance
            && self.mutation_gate == other.mutation_gate
            && self.mutation_budget == other.mutation_budget
            && self.mutation_min_kill == other.mutation_min_kill
            && self.mutation_timeout_s == other.mutation_timeout_s
            && self.interaction_guard == other.interaction_guard
    }
}

impl Default for ProtectConfig {
    fn default() -> Self {
        Self {
            mode: "identity".to_owned(),
            mode_explicit: false,
            assertion_balance: true,
            mutation_gate: "off".to_owned(),
            mutation_budget: swarm_core::policy::DEFAULT_MUTATION_BUDGET,
            mutation_min_kill: swarm_core::policy::DEFAULT_MIN_KILL_PCT,
            mutation_timeout_s: None,
            interaction_guard: "off".to_owned(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CacheConfig {
    pub shared_root: String,
    pub swiftpm_packages_dir: Option<String>,
    pub xcode_compilation_cache: bool,
    pub sccache: bool,
    pub env: BTreeMap<String, String>,
}

impl Default for SwarmConfig {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            repo: RepoConfig::default(),
            gate: GateConfig::default(),
            calibration: CalibrationConfig::default(),
            profile: ProfileConfig::default(),
            slots: SlotsConfig::default(),
            broker: BrokerConfig::default(),
            protect: ProtectConfig::default(),
            cache: CacheConfig::default(),
            git: GitConfig::default(),
            worker: WorkerConfig::default(),
            sandbox: SandboxSectionConfig::default(),
            sidecars: BTreeMap::new(),
            pricing: BTreeMap::new(),
        }
    }
}

/// Measured host and probe metrics fed into [`derive_from_calibration`].
#[derive(Debug, Clone, PartialEq)]
pub struct CalibrationInput {
    pub repo_id: String,
    pub ecosystem: String,
    pub toolchain_fingerprint: String,
    pub full_cmd: String,
    pub fast_cmd: Option<String>,
    pub calibrated_at_unix: u64,
    pub base_sha: String,
    pub host_fingerprint: String,
    pub cores: usize,
    pub total_ram_mb: u64,
    pub free_disk_gb: f64,
    pub cold_s: f64,
    pub warm_s: f64,
    pub noop_s: f64,
    pub fast_warm_s: Option<f64>,
    pub warm_cv: f64,
    pub peak_rss_mb: u64,
    pub checkout_mb: u64,
    pub build_artifacts_mb: u64,
    pub cow_supported: bool,
    pub exclusive: bool,
    pub exclusivity_reason: String,
    pub parallel_scaling_ratio: Option<f64>,
    pub sccache_available: bool,
    pub slots_root_override: Option<String>,
    pub cache_root_override: Option<String>,
    /// Disk floor in GiB written as `[slots] disk_floor_gb`.
    pub disk_floor_gb: f64,
}

/// The type a known configuration key must have.
#[derive(Clone, Copy, Debug)]
enum Kind {
    Str,
    U64,
    F64,
    Bool,
    StrArray,
}

impl Kind {
    fn expected(self) -> &'static str {
        match self {
            Self::Str => "a string",
            Self::U64 => "a non-negative integer",
            Self::F64 => "a number",
            Self::Bool => "true or false",
            Self::StrArray => "an array of strings",
        }
    }

    fn accepts(self, value: &TomlVal) -> bool {
        match self {
            Self::Str => value.as_str().is_some(),
            Self::U64 => value.as_u64().is_some(),
            Self::F64 => value.as_f64().is_some(),
            Self::Bool => value.as_bool().is_some(),
            Self::StrArray => value.as_str_array().is_some(),
        }
    }
}

/// Every key [`SwarmConfig::from_toml_doc`] reads, by table.
const KNOWN_KEYS: &[(&str, &str, Kind)] = &[
    ("", "schema_version", Kind::U64),
    ("repo", "id", Kind::Str),
    ("repo", "ecosystem", Kind::Str),
    ("repo", "toolchain_fingerprint", Kind::Str),
    ("gate", "full_cmd", Kind::Str),
    ("gate", "fast_cmd", Kind::Str),
    ("gate", "timeout_s", Kind::U64),
    ("gate", "fast_timeout_s", Kind::U64),
    ("gate", "always_full", Kind::StrArray),
    ("gate", "check_cmd", Kind::Str),
    ("gate", "flake_retries", Kind::U64),
    ("gate", "flake_rerun_cmd", Kind::Str),
    ("gate", "wrapper", Kind::Str),
    ("gate", "reuse_landed_baseline", Kind::Bool),
    ("calibration", "calibrated_at_unix", Kind::U64),
    ("calibration", "base_sha", Kind::Str),
    ("calibration", "host_fingerprint", Kind::Str),
    ("calibration", "stale_after_days", Kind::U64),
    ("calibration", "stale_after_commits", Kind::U64),
    ("calibration", "cold_s", Kind::F64),
    ("calibration", "warm_s", Kind::F64),
    ("calibration", "noop_s", Kind::F64),
    ("calibration", "fast_warm_s", Kind::F64),
    ("calibration", "warm_cv", Kind::F64),
    ("calibration", "peak_rss_mb", Kind::U64),
    ("calibration", "checkout_mb", Kind::U64),
    ("calibration", "build_artifacts_mb", Kind::U64),
    ("calibration", "cow_supported", Kind::Bool),
    ("calibration", "exclusive", Kind::Bool),
    ("calibration", "exclusivity_reason", Kind::Str),
    ("calibration", "parallel_scaling_ratio", Kind::F64),
    ("profile", "pinned", Kind::Bool),
    ("profile", "landing_mode", Kind::Str),
    ("profile", "publish_policy", Kind::Str),
    ("profile", "union_mode", Kind::Str),
    ("profile", "ssi", Kind::Str),
    ("profile", "shard_queue", Kind::Str),
    ("profile", "eager_workers", Kind::Bool),
    ("profile", "static_routing", Kind::Bool),
    ("profile", "max_concurrent_agents", Kind::U64),
    ("profile", "max_concurrent_builds", Kind::U64),
    ("profile", "gate_lanes", Kind::U64),
    ("profile", "train_max_batch", Kind::U64),
    ("profile", "preserve_tmpdir", Kind::Bool),
    ("slots", "root", Kind::Str),
    ("slots", "worker_slots", Kind::U64),
    ("slots", "build_slots", Kind::U64),
    ("slots", "disk_floor_gb", Kind::F64),
    ("slots", "max_total_disk_gb", Kind::F64),
    ("broker", "self_check", Kind::Str),
    ("broker", "max_self_check_queue", Kind::U64),
    ("broker", "heavy_commands", Kind::StrArray),
    ("protect", "mode", Kind::Str),
    ("protect", "assertion_balance", Kind::Bool),
    ("protect", "mutation_gate", Kind::Str),
    ("protect", "mutation_budget", Kind::U64),
    ("protect", "mutation_min_kill", Kind::U64),
    ("protect", "mutation_timeout_s", Kind::U64),
    ("protect", "interaction_guard", Kind::Str),
    ("cache", "shared_root", Kind::Str),
    ("cache", "swiftpm_packages_dir", Kind::Str),
    ("cache", "xcode_compilation_cache", Kind::Bool),
    ("cache", "sccache", Kind::Bool),
    ("git", "author_name", Kind::Str),
    ("git", "author_email", Kind::Str),
    ("git", "commit_subject_suffix", Kind::Str),
    ("git", "incremental_publish", Kind::Bool),
    ("worker", "preamble", Kind::Str),
    ("worker", "notes", Kind::Bool),
    ("worker", "collaboration", Kind::Str),
    ("worker", "plan_reviewer", Kind::Str),
    ("worker", "max_spawn", Kind::U64),
    ("worker", "max_budget_usd", Kind::F64),
    ("sandbox", "mode", Kind::Str),
    ("sandbox", "gate_network", Kind::Bool),
    ("sandbox", "worker_network", Kind::Bool),
    ("sandbox", "cpu_quota_pct", Kind::U64),
    ("sandbox", "memory_max_mb", Kind::U64),
];

/// Tables of free-form `NAME = "value"` environment entries.
const ENV_TABLES: [&str; 2] = ["cache.env", "worker.env"];

fn key_label(table: &str, key: &str) -> String {
    if table.is_empty() {
        key.to_owned()
    } else {
        format!("[{table}] {key}")
    }
}

/// Check the keys of one configuration file. A known key whose value has the
/// wrong type, or an unknown spelling where only a few are accepted, is an
/// error naming the table, key and value: a silently ignored value would fall
/// back to a default that can be weaker than what was asked for. Returns the
/// unknown keys found in known tables, which are ignored, so the caller can
/// warn about them.
fn check_doc(doc: &TomlDoc) -> Result<Vec<String>, String> {
    if doc.get_bool("worker", "notes") == Some(true) {
        return Err("[worker] notes = true was removed. Use collaboration = \"messages\" or \"adaptive\" in [worker] to share notes".to_owned());
    }
    let mut unknown = Vec::new();
    for section in doc.sections() {
        let table = section.name.as_str();
        if ENV_TABLES.contains(&table) {
            for (key, value) in &section.entries {
                if value.as_str().is_none() {
                    return Err(format!(
                        "{} must be a string, found {}",
                        key_label(table, key),
                        value.to_toml_string()
                    ));
                }
            }
            continue;
        }
        if let Some(name) = table.strip_prefix("sidecars.") {
            if name.trim().is_empty() {
                return Err("[sidecars.<name>] requires a non-empty sidecar name".to_owned());
            }
            for (key, value) in &section.entries {
                match (key.as_str(), value) {
                    ("kind", TomlVal::Str(s)) => {
                        if s.parse::<crate::sidecar::SidecarKind>().is_err() {
                            return Err(format!(
                                "{} = {} is not recognized: expected sqlite, postgres, redis or kafka",
                                key_label(table, key),
                                value.to_toml_string()
                            ));
                        }
                    }
                    ("kind", _) => {
                        return Err(format!(
                            "{} must be a string, found {}",
                            key_label(table, key),
                            value.to_toml_string()
                        ));
                    }
                    ("template" | "init_sql", TomlVal::Str(_)) => {}
                    ("template" | "init_sql", _) => {
                        return Err(format!(
                            "{} must be a string path, found {}",
                            key_label(table, key),
                            value.to_toml_string()
                        ));
                    }
                    _ => unknown.push(key_label(table, key)),
                }
            }
            continue;
        }
        if let Some(model) = table.strip_prefix("pricing.") {
            if model.trim().is_empty() {
                return Err("[pricing.<model>] requires a non-empty model name".to_owned());
            }
            for (key, value) in &section.entries {
                if !matches!(
                    key.as_str(),
                    "input_per_m" | "cached_per_m" | "output_per_m"
                ) {
                    unknown.push(key_label(table, key));
                    continue;
                }
                if !value.as_f64().is_some_and(|n| n.is_finite() && n >= 0.0) {
                    return Err(format!(
                        "{} must be a non-negative number, found {}",
                        key_label(table, key),
                        value.to_toml_string()
                    ));
                }
            }
            continue;
        }
        let known_table = KNOWN_KEYS.iter().any(|(t, _, _)| *t == table);
        for (key, value) in &section.entries {
            let Some((_, _, kind)) = KNOWN_KEYS.iter().find(|(t, k, _)| *t == table && k == key)
            else {
                if known_table {
                    unknown.push(key_label(table, key));
                }
                continue;
            };
            if !kind.accepts(value) {
                return Err(format!(
                    "{} must be {}, found {}",
                    key_label(table, key),
                    kind.expected(),
                    value.to_toml_string()
                ));
            }
            let spelling = |accepted: bool, expected: &str| {
                if accepted {
                    Ok(())
                } else {
                    Err(format!(
                        "{} = {} is not recognized: expected {expected}",
                        key_label(table, key),
                        value.to_toml_string()
                    ))
                }
            };
            match (table, key.as_str(), value) {
                ("", "schema_version", TomlVal::Int(n)) => {
                    spelling(u32::try_from(*n).is_ok(), "a non-negative 32-bit integer")?
                }
                ("protect", "mode", TomlVal::Str(s)) => spelling(
                    s.parse::<crate::ProtectMode>().is_ok(),
                    "lines, semantic, strict or identity",
                )?,
                ("profile", "publish_policy", TomlVal::Str(s)) => spelling(
                    swarm_core::policy::PublishPolicy::parse(s).is_ok(),
                    "ff-clean, stage-ref or detach-blocked",
                )?,
                ("profile", "landing_mode", TomlVal::Str(s)) => spelling(
                    matches!(s.as_str(), "land" | "train" | "tiered-train"),
                    "land, train or tiered-train",
                )?,
                ("profile", "union_mode", TomlVal::Str(s)) => spelling(
                    matches!(
                        s.trim().to_ascii_lowercase().as_str(),
                        "off" | "all" | "append-only" | "structural"
                    ),
                    "off, all, append-only or structural",
                )?,
                ("profile", "ssi", TomlVal::Str(s)) => spelling(
                    s.parse::<crate::semantic::SsiMode>().is_ok(),
                    "off, escalate or strict",
                )?,
                ("profile", "shard_queue", TomlVal::Str(s)) => {
                    if !matches!(s.trim().to_ascii_lowercase().as_str(), "off" | "false" | "") {
                        return Err(format!("[profile] shard_queue = {s:?} was removed. Use ordinary scheduling or --gate-lanes"));
                    }
                }
                ("protect", "mutation_gate", TomlVal::Str(s)) => spelling(
                    s.parse::<swarm_core::policy::MutationMode>().is_ok(),
                    "off, report or enforce",
                )?,
                ("protect", "interaction_guard", TomlVal::Str(s)) => spelling(
                    s.parse::<crate::interaction::InteractionGuardMode>()
                        .is_ok(),
                    "off, report or enforce",
                )?,
                ("protect", "mutation_min_kill", TomlVal::Int(n)) => {
                    spelling((0..=100).contains(n), "an integer between 0 and 100")?
                }
                ("protect", "mutation_timeout_s", TomlVal::Int(0)) => {
                    spelling(false, "an integer of at least 1")?;
                }
                ("worker", "max_budget_usd", val) => {
                    let ok = val.as_f64().is_some_and(|n| n.is_finite() && n > 0.0);
                    spelling(ok, "a positive number")?;
                }
                ("broker", "self_check", TomlVal::Str(s)) => spelling(
                    swarm_coord::SelfCheckPolicy::from_str_name(s).is_some(),
                    "allow, fast-only or shed",
                )?,
                ("profile", "max_concurrent_agents", TomlVal::Int(0)) => {
                    spelling(false, "an integer of at least 1")?;
                }
                ("sandbox", "mode", TomlVal::Str(s)) => spelling(
                    s.parse::<crate::sandbox::SandboxMode>().is_ok(),
                    "auto, on, off, gvisor or firecracker",
                )?,
                ("sandbox", "cpu_quota_pct", TomlVal::Int(0)) => {
                    spelling(false, "an integer of at least 1")?;
                }
                ("sandbox", "memory_max_mb", TomlVal::Int(0)) => {
                    spelling(false, "an integer of at least 1")?;
                }
                _ => {}
            }
        }
    }
    Ok(unknown)
}

/// Say once per process that `file` holds keys Swarmspace does not read. They
/// stay a warning so a file written for another version still loads.
fn warn_unknown_keys(file: &str, keys: &[String]) {
    static SEEN: std::sync::Mutex<std::collections::BTreeSet<String>> =
        std::sync::Mutex::new(std::collections::BTreeSet::new());
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    for key in keys {
        if seen.insert(format!("{file}\n{key}")) {
            eprintln!("swarm: warning: {file}: unknown key {key} is ignored");
        }
    }
}

impl SwarmConfig {
    /// Load `<repo>/swarm.toml` overlaid by `<repo>/.swarm/local.toml`.
    /// Returns `Ok(None)` if neither file exists.
    pub fn load_for_repo(repo: &Path) -> io::Result<Option<Self>> {
        let base_path = repo.join(REPO_CONFIG_FILE);
        let local_path = repo.join(LOCAL_CONFIG_FILE);
        Self::load_layered(
            base_path.is_file().then_some(base_path.as_path()),
            local_path.is_file().then_some(local_path.as_path()),
        )
    }

    /// Load an optional base config file overlaid by an optional local override file.
    pub fn load_layered(base: Option<&Path>, local: Option<&Path>) -> io::Result<Option<Self>> {
        if base.is_none() && local.is_none() {
            return Ok(None);
        }
        let mut merged = TomlDoc::new();
        for p in [base, local].into_iter().flatten() {
            let text = fs::read_to_string(p).map_err(|e| {
                io::Error::new(e.kind(), format!("cannot read {}: {e}", p.display()))
            })?;
            let doc = TomlDoc::parse(&text).map_err(|e| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("invalid TOML in {}: {e}", p.display()),
                )
            })?;
            // Checked per file, before the merge, so the message names the
            // file that holds the bad value.
            let unknown = check_doc(&doc).map_err(|e| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("invalid configuration in {}: {e}", p.display()),
                )
            })?;
            warn_unknown_keys(&p.display().to_string(), &unknown);
            merged.merge_from(&doc);
        }
        Ok(Some(Self::from_toml_doc(&merged)))
    }

    /// Parse a single TOML string into a [`SwarmConfig`]. A known key with a
    /// value of the wrong type or an unknown spelling is an error.
    pub fn from_toml_str(content: &str) -> Result<Self, String> {
        let doc = TomlDoc::parse(content)?;
        check_doc(&doc)?;
        Ok(Self::from_toml_doc(&doc))
    }

    /// Populate a [`SwarmConfig`] from a parsed [`TomlDoc`], applying defaults for omitted keys.
    pub fn from_toml_doc(doc: &TomlDoc) -> Self {
        let mut cfg = Self::default();

        if let Some(v) = doc.get_u64("", "schema_version") {
            cfg.schema_version = u32::try_from(v).unwrap_or(SCHEMA_VERSION);
        }

        // [repo]
        if let Some(s) = doc.get_str("repo", "id") {
            cfg.repo.id = s.to_owned();
        }
        if let Some(s) = doc.get_str("repo", "ecosystem") {
            cfg.repo.ecosystem = s.to_owned();
        }
        if let Some(s) = doc.get_str("repo", "toolchain_fingerprint") {
            cfg.repo.toolchain_fingerprint = s.to_owned();
        }

        // [gate]
        if let Some(s) = doc.get_str("gate", "full_cmd") {
            cfg.gate.full_cmd = Some(s.to_owned());
        }
        if let Some(s) = doc.get_str("gate", "fast_cmd") {
            cfg.gate.fast_cmd = Some(s.to_owned());
        }
        if let Some(v) = doc.get_u64("gate", "timeout_s") {
            cfg.gate.timeout_s = v;
        }
        if let Some(v) = doc.get_u64("gate", "fast_timeout_s") {
            cfg.gate.fast_timeout_s = v;
        }
        if let Some(arr) = doc.get_str_array("gate", "always_full") {
            cfg.gate.always_full = arr.to_vec();
        }
        if let Some(s) = doc.get_str("gate", "check_cmd") {
            cfg.gate.check_cmd = Some(s.to_owned());
        }
        if let Some(v) = doc.get_u64("gate", "flake_retries") {
            cfg.gate.flake_retries = v.min(5) as u32;
        }
        if let Some(s) = doc.get_str("gate", "flake_rerun_cmd") {
            cfg.gate.flake_rerun_cmd = Some(s.to_owned());
        }
        if let Some(s) = doc.get_str("gate", "wrapper") {
            if !s.trim().is_empty() {
                cfg.gate.wrapper = Some(s.trim().to_owned());
            }
        }
        if let Some(v) = doc.get_bool("gate", "reuse_landed_baseline") {
            cfg.gate.reuse_landed_baseline = v;
        }

        // [calibration]
        if let Some(v) = doc.get_u64("calibration", "calibrated_at_unix") {
            cfg.calibration.calibrated_at_unix = v;
        }
        if let Some(s) = doc.get_str("calibration", "base_sha") {
            cfg.calibration.base_sha = s.to_owned();
        }
        if let Some(s) = doc.get_str("calibration", "host_fingerprint") {
            cfg.calibration.host_fingerprint = s.to_owned();
        }
        if let Some(v) = doc.get_u64("calibration", "stale_after_days") {
            cfg.calibration.stale_after_days = v;
        }
        if let Some(v) = doc.get_u64("calibration", "stale_after_commits") {
            cfg.calibration.stale_after_commits = v;
        }
        if let Some(v) = doc.get_f64("calibration", "cold_s") {
            cfg.calibration.cold_s = v;
        }
        if let Some(v) = doc.get_f64("calibration", "warm_s") {
            cfg.calibration.warm_s = v;
        }
        if let Some(v) = doc.get_f64("calibration", "noop_s") {
            cfg.calibration.noop_s = v;
        }
        if let Some(v) = doc.get_f64("calibration", "fast_warm_s") {
            cfg.calibration.fast_warm_s = Some(v);
        }
        if let Some(v) = doc.get_f64("calibration", "warm_cv") {
            cfg.calibration.warm_cv = v;
        }
        if let Some(v) = doc.get_u64("calibration", "peak_rss_mb") {
            cfg.calibration.peak_rss_mb = v;
        }
        if let Some(v) = doc.get_u64("calibration", "checkout_mb") {
            cfg.calibration.checkout_mb = v;
        }
        if let Some(v) = doc.get_u64("calibration", "build_artifacts_mb") {
            cfg.calibration.build_artifacts_mb = v;
        }
        if let Some(v) = doc.get_bool("calibration", "cow_supported") {
            cfg.calibration.cow_supported = v;
        }
        if let Some(v) = doc.get_bool("calibration", "exclusive") {
            cfg.calibration.exclusive = v;
        }
        if let Some(s) = doc.get_str("calibration", "exclusivity_reason") {
            cfg.calibration.exclusivity_reason = s.to_owned();
        }
        if let Some(v) = doc.get_f64("calibration", "parallel_scaling_ratio") {
            cfg.calibration.parallel_scaling_ratio = Some(v);
        }

        // [profile]
        if let Some(v) = doc.get_bool("profile", "pinned") {
            cfg.profile.pinned = v;
        }
        if let Some(s) = doc.get_str("profile", "landing_mode") {
            cfg.profile.landing_mode = s.to_owned();
        }
        if let Some(s) = doc.get_str("profile", "publish_policy") {
            cfg.profile.publish_policy = s.to_owned();
        }
        if let Some(s) = doc.get_str("profile", "union_mode") {
            cfg.profile.union_mode = Some(s.to_owned());
        }
        if let Some(s) = doc.get_str("profile", "ssi") {
            cfg.profile.ssi = s.to_owned();
        }
        if let Some(v) = doc.get_bool("profile", "eager_workers") {
            cfg.profile.eager_workers = v;
        }
        if let Some(v) = doc.get_bool("profile", "static_routing") {
            cfg.profile.static_routing = v;
        }
        if let Some(v) = doc.get_u64("profile", "max_concurrent_agents") {
            cfg.profile.max_concurrent_agents = v as usize;
        }
        if let Some(v) = doc.get_u64("profile", "max_concurrent_builds") {
            cfg.profile.max_concurrent_builds = v as usize;
        }
        if let Some(v) = doc.get_u64("profile", "gate_lanes") {
            cfg.profile.gate_lanes = v as usize;
        }
        if let Some(v) = doc.get_u64("profile", "train_max_batch") {
            cfg.profile.train_max_batch = v as usize;
        }
        if let Some(v) = doc.get_bool("profile", "preserve_tmpdir") {
            cfg.profile.preserve_tmpdir = v;
        }

        // [slots]
        if let Some(s) = doc.get_str("slots", "root") {
            cfg.slots.root = s.to_owned();
        }
        if let Some(v) = doc.get_u64("slots", "worker_slots") {
            cfg.slots.worker_slots = v as usize;
        }
        if let Some(v) = doc.get_u64("slots", "build_slots") {
            cfg.slots.build_slots = v as usize;
        }
        if let Some(v) = doc.get_f64("slots", "disk_floor_gb") {
            cfg.slots.disk_floor_gb = v;
        }
        if let Some(v) = doc.get_f64("slots", "max_total_disk_gb") {
            cfg.slots.max_total_disk_gb = v;
        }

        // [broker]
        if let Some(s) = doc.get_str("broker", "self_check") {
            cfg.broker.self_check = s.to_owned();
        }
        if let Some(v) = doc.get_u64("broker", "max_self_check_queue") {
            cfg.broker.max_self_check_queue = v as usize;
        }
        if let Some(arr) = doc.get_str_array("broker", "heavy_commands") {
            cfg.broker.heavy_commands = arr.to_vec();
        }

        // [protect]
        if let Some(s) = doc.get_str("protect", "mode") {
            cfg.protect.mode = s.to_owned();
            cfg.protect.mode_explicit = true;
        }
        if let Some(v) = doc.get_bool("protect", "assertion_balance") {
            cfg.protect.assertion_balance = v;
        }
        if let Some(s) = doc.get_str("protect", "mutation_gate") {
            cfg.protect.mutation_gate = s.to_owned();
        }
        if let Some(v) = doc.get_u64("protect", "mutation_budget") {
            cfg.protect.mutation_budget = v as usize;
        }
        if let Some(v) = doc.get_u64("protect", "mutation_min_kill") {
            cfg.protect.mutation_min_kill = v.min(100) as u8;
        }
        if let Some(v) = doc.get_u64("protect", "mutation_timeout_s") {
            if v > 0 {
                cfg.protect.mutation_timeout_s = Some(v);
            }
        }
        if let Some(s) = doc.get_str("protect", "interaction_guard") {
            cfg.protect.interaction_guard = s.to_owned();
        }

        // [cache] & [cache.env]
        if let Some(s) = doc.get_str("cache", "shared_root") {
            cfg.cache.shared_root = s.to_owned();
        }
        if let Some(s) = doc.get_str("cache", "swiftpm_packages_dir") {
            cfg.cache.swiftpm_packages_dir = Some(s.to_owned());
        }
        if let Some(v) = doc.get_bool("cache", "xcode_compilation_cache") {
            cfg.cache.xcode_compilation_cache = v;
        }
        if let Some(v) = doc.get_bool("cache", "sccache") {
            cfg.cache.sccache = v;
        }
        if let Some(entries) = doc.table("cache.env") {
            for (k, v) in entries {
                if let Some(s) = v.as_str() {
                    cfg.cache.env.insert(k.clone(), s.to_owned());
                }
            }
        }

        // [git]
        if let Some(s) = doc.get_str("git", "author_name") {
            cfg.git.author_name = Some(s.to_owned());
        }
        if let Some(s) = doc.get_str("git", "author_email") {
            cfg.git.author_email = Some(s.to_owned());
        }
        if let Some(s) = doc.get_str("git", "commit_subject_suffix") {
            cfg.git.commit_subject_suffix = Some(s.to_owned());
        }
        if let Some(v) = doc.get_bool("git", "incremental_publish") {
            cfg.git.incremental_publish = v;
        }

        // [worker] & [worker.env]
        cfg.worker.collaboration = doc.get_str("worker", "collaboration").map(str::to_owned);
        cfg.worker.plan_reviewer = doc.get_str("worker", "plan_reviewer").map(str::to_owned);
        if let Some(s) = doc.get_str("worker", "preamble") {
            cfg.worker.preamble = Some(s.to_owned());
        }
        if let Some(v) = doc.get_u64("worker", "max_spawn") {
            cfg.worker.max_spawn = v.min(64) as usize;
            cfg.worker.max_spawn_explicit = true;
        }
        if let Some(v) = doc.get_f64("worker", "max_budget_usd") {
            if v.is_finite() && v > 0.0 {
                cfg.worker.max_budget_usd = Some(v);
            }
        }
        if let Some(entries) = doc.table("worker.env") {
            for (k, v) in entries {
                if let Some(s) = v.as_str() {
                    cfg.worker.env.insert(k.clone(), s.to_owned());
                }
            }
        }

        // [sandbox]
        if let Some(s) = doc.get_str("sandbox", "mode") {
            cfg.sandbox.mode = s.to_owned();
        }
        if let Some(v) = doc.get_bool("sandbox", "gate_network") {
            cfg.sandbox.gate_network = v;
        }
        if let Some(v) = doc.get_bool("sandbox", "worker_network") {
            cfg.sandbox.worker_network = v;
        }
        if let Some(v) = doc.get_u64("sandbox", "cpu_quota_pct") {
            if v > 0 {
                cfg.sandbox.cpu_quota_pct = Some(v.min(u32::MAX as u64) as u32);
            }
        }
        if let Some(v) = doc.get_u64("sandbox", "memory_max_mb") {
            if v > 0 {
                cfg.sandbox.memory_max_mb = Some(v);
            }
        }

        // [sidecars.<name>]
        for section in doc.sections() {
            let Some(name) = section.name.strip_prefix("sidecars.") else {
                continue;
            };
            let name = name.trim();
            if name.is_empty() {
                continue;
            }
            let kind = doc
                .get_str(&section.name, "kind")
                .unwrap_or("sqlite")
                .to_owned();
            let template = doc.get_str(&section.name, "template").map(str::to_owned);
            let init_sql = doc.get_str(&section.name, "init_sql").map(str::to_owned);
            cfg.sidecars.insert(
                name.to_owned(),
                SidecarTableConfig {
                    kind,
                    template,
                    init_sql,
                },
            );
        }

        // [pricing.<model>]
        for section in doc.sections() {
            let Some(model) = section.name.strip_prefix("pricing.") else {
                continue;
            };
            let model = model.trim();
            if model.is_empty() {
                continue;
            }
            let input_per_m = doc
                .get_f64(&section.name, "input_per_m")
                .filter(|n| n.is_finite() && *n >= 0.0)
                .unwrap_or(0.0);
            let cached_per_m = doc
                .get_f64(&section.name, "cached_per_m")
                .filter(|n| n.is_finite() && *n >= 0.0)
                .unwrap_or(input_per_m * 0.1);
            let output_per_m = doc
                .get_f64(&section.name, "output_per_m")
                .filter(|n| n.is_finite() && *n >= 0.0)
                .unwrap_or(0.0);
            cfg.pricing.insert(
                model.to_ascii_lowercase(),
                PricingRateConfig {
                    input_per_m,
                    cached_per_m,
                    output_per_m,
                },
            );
        }

        cfg
    }

    /// Write all fields of this config into `doc`, preserving existing section
    /// ordering and any unrecognized custom user sections or keys.
    pub fn apply_to_doc(&self, doc: &mut TomlDoc) {
        doc.set(
            "",
            "schema_version",
            TomlVal::Int(self.schema_version as i64),
        );

        // [repo]
        doc.set("repo", "id", TomlVal::Str(self.repo.id.clone()));
        doc.set(
            "repo",
            "ecosystem",
            TomlVal::Str(self.repo.ecosystem.clone()),
        );
        doc.set(
            "repo",
            "toolchain_fingerprint",
            TomlVal::Str(self.repo.toolchain_fingerprint.clone()),
        );

        // [gate]
        if let Some(ref cmd) = self.gate.full_cmd {
            doc.set("gate", "full_cmd", TomlVal::Str(cmd.clone()));
        }
        if let Some(ref cmd) = self.gate.fast_cmd {
            doc.set("gate", "fast_cmd", TomlVal::Str(cmd.clone()));
        } else {
            doc.remove("gate", "fast_cmd");
        }
        if let Some(ref cmd) = self.gate.check_cmd {
            doc.set("gate", "check_cmd", TomlVal::Str(cmd.clone()));
        }
        if self.gate.flake_retries > 0 {
            doc.set(
                "gate",
                "flake_retries",
                TomlVal::Int(i64::from(self.gate.flake_retries)),
            );
        }
        if let Some(ref cmd) = self.gate.flake_rerun_cmd {
            doc.set("gate", "flake_rerun_cmd", TomlVal::Str(cmd.clone()));
        }
        if let Some(ref wrapper) = self.gate.wrapper {
            doc.set("gate", "wrapper", TomlVal::Str(wrapper.clone()));
        }
        if self.gate.reuse_landed_baseline {
            doc.set("gate", "reuse_landed_baseline", TomlVal::Bool(true));
        }
        doc.set(
            "gate",
            "timeout_s",
            TomlVal::Int(self.gate.timeout_s as i64),
        );
        doc.set(
            "gate",
            "fast_timeout_s",
            TomlVal::Int(self.gate.fast_timeout_s as i64),
        );
        doc.set(
            "gate",
            "always_full",
            TomlVal::StrArray(self.gate.always_full.clone()),
        );

        // [calibration]
        doc.set(
            "calibration",
            "calibrated_at_unix",
            TomlVal::Int(self.calibration.calibrated_at_unix as i64),
        );
        doc.set(
            "calibration",
            "base_sha",
            TomlVal::Str(self.calibration.base_sha.clone()),
        );
        doc.set(
            "calibration",
            "host_fingerprint",
            TomlVal::Str(self.calibration.host_fingerprint.clone()),
        );
        doc.set(
            "calibration",
            "stale_after_days",
            TomlVal::Int(self.calibration.stale_after_days as i64),
        );
        doc.set(
            "calibration",
            "stale_after_commits",
            TomlVal::Int(self.calibration.stale_after_commits as i64),
        );
        doc.set(
            "calibration",
            "cold_s",
            TomlVal::Float(self.calibration.cold_s),
        );
        doc.set(
            "calibration",
            "warm_s",
            TomlVal::Float(self.calibration.warm_s),
        );
        doc.set(
            "calibration",
            "noop_s",
            TomlVal::Float(self.calibration.noop_s),
        );
        if let Some(fast_s) = self.calibration.fast_warm_s {
            doc.set("calibration", "fast_warm_s", TomlVal::Float(fast_s));
        }
        doc.set(
            "calibration",
            "warm_cv",
            TomlVal::Float(self.calibration.warm_cv),
        );
        doc.set(
            "calibration",
            "peak_rss_mb",
            TomlVal::Int(self.calibration.peak_rss_mb as i64),
        );
        doc.set(
            "calibration",
            "checkout_mb",
            TomlVal::Int(self.calibration.checkout_mb as i64),
        );
        doc.set(
            "calibration",
            "build_artifacts_mb",
            TomlVal::Int(self.calibration.build_artifacts_mb as i64),
        );
        doc.set(
            "calibration",
            "cow_supported",
            TomlVal::Bool(self.calibration.cow_supported),
        );
        doc.set(
            "calibration",
            "exclusive",
            TomlVal::Bool(self.calibration.exclusive),
        );
        doc.set(
            "calibration",
            "exclusivity_reason",
            TomlVal::Str(self.calibration.exclusivity_reason.clone()),
        );
        if let Some(ratio) = self.calibration.parallel_scaling_ratio {
            doc.set(
                "calibration",
                "parallel_scaling_ratio",
                TomlVal::Float(ratio),
            );
        }

        // [profile]
        doc.set("profile", "pinned", TomlVal::Bool(self.profile.pinned));
        doc.set(
            "profile",
            "landing_mode",
            TomlVal::Str(self.profile.landing_mode.clone()),
        );
        doc.set(
            "profile",
            "publish_policy",
            TomlVal::Str(self.profile.publish_policy.clone()),
        );
        if let Some(ref union_mode) = self.profile.union_mode {
            doc.set("profile", "union_mode", TomlVal::Str(union_mode.clone()));
        }
        if !self.profile.ssi.eq_ignore_ascii_case("off") && !self.profile.ssi.is_empty() {
            doc.set("profile", "ssi", TomlVal::Str(self.profile.ssi.clone()));
        }
        if self.profile.eager_workers {
            doc.set("profile", "eager_workers", TomlVal::Bool(true));
        }
        if self.profile.static_routing {
            doc.set("profile", "static_routing", TomlVal::Bool(true));
        }
        doc.set(
            "profile",
            "max_concurrent_agents",
            TomlVal::Int(self.profile.max_concurrent_agents as i64),
        );
        doc.set(
            "profile",
            "max_concurrent_builds",
            TomlVal::Int(self.profile.max_concurrent_builds as i64),
        );
        doc.set(
            "profile",
            "gate_lanes",
            TomlVal::Int(self.profile.gate_lanes as i64),
        );
        doc.set(
            "profile",
            "train_max_batch",
            TomlVal::Int(self.profile.train_max_batch as i64),
        );
        doc.set(
            "profile",
            "preserve_tmpdir",
            TomlVal::Bool(self.profile.preserve_tmpdir),
        );

        // [slots]
        doc.set("slots", "root", TomlVal::Str(self.slots.root.clone()));
        doc.set(
            "slots",
            "worker_slots",
            TomlVal::Int(self.slots.worker_slots as i64),
        );
        doc.set(
            "slots",
            "build_slots",
            TomlVal::Int(self.slots.build_slots as i64),
        );
        doc.set(
            "slots",
            "disk_floor_gb",
            TomlVal::Float(self.slots.disk_floor_gb),
        );
        doc.set(
            "slots",
            "max_total_disk_gb",
            TomlVal::Float(self.slots.max_total_disk_gb),
        );

        // [broker]
        doc.set(
            "broker",
            "self_check",
            TomlVal::Str(self.broker.self_check.clone()),
        );
        doc.set(
            "broker",
            "max_self_check_queue",
            TomlVal::Int(self.broker.max_self_check_queue as i64),
        );
        doc.set(
            "broker",
            "heavy_commands",
            TomlVal::StrArray(self.broker.heavy_commands.clone()),
        );

        // [protect]
        doc.set("protect", "mode", TomlVal::Str(self.protect.mode.clone()));
        doc.set(
            "protect",
            "assertion_balance",
            TomlVal::Bool(self.protect.assertion_balance),
        );
        if !self.protect.mutation_gate.eq_ignore_ascii_case("off")
            && !self.protect.mutation_gate.is_empty()
        {
            doc.set(
                "protect",
                "mutation_gate",
                TomlVal::Str(self.protect.mutation_gate.clone()),
            );
        }
        if !self.protect.interaction_guard.eq_ignore_ascii_case("off")
            && !self.protect.interaction_guard.is_empty()
        {
            doc.set(
                "protect",
                "interaction_guard",
                TomlVal::Str(self.protect.interaction_guard.clone()),
            );
        }
        if self.protect.mutation_budget != swarm_core::policy::DEFAULT_MUTATION_BUDGET {
            doc.set(
                "protect",
                "mutation_budget",
                TomlVal::Int(self.protect.mutation_budget as i64),
            );
        }
        if self.protect.mutation_min_kill != swarm_core::policy::DEFAULT_MIN_KILL_PCT {
            doc.set(
                "protect",
                "mutation_min_kill",
                TomlVal::Int(i64::from(self.protect.mutation_min_kill)),
            );
        }
        if let Some(timeout_s) = self.protect.mutation_timeout_s {
            doc.set(
                "protect",
                "mutation_timeout_s",
                TomlVal::Int(timeout_s as i64),
            );
        }

        // [cache] & [cache.env]
        doc.set(
            "cache",
            "shared_root",
            TomlVal::Str(self.cache.shared_root.clone()),
        );
        if let Some(ref spm) = self.cache.swiftpm_packages_dir {
            doc.set("cache", "swiftpm_packages_dir", TomlVal::Str(spm.clone()));
        }
        doc.set(
            "cache",
            "xcode_compilation_cache",
            TomlVal::Bool(self.cache.xcode_compilation_cache),
        );
        doc.set("cache", "sccache", TomlVal::Bool(self.cache.sccache));
        for (k, v) in &self.cache.env {
            doc.set("cache.env", k.clone(), TomlVal::Str(v.clone()));
        }

        // [git]
        if !self.git.is_default() {
            if let Some(ref name) = self.git.author_name {
                doc.set("git", "author_name", TomlVal::Str(name.clone()));
            }
            if let Some(ref email) = self.git.author_email {
                doc.set("git", "author_email", TomlVal::Str(email.clone()));
            }
            if let Some(ref suffix) = self.git.commit_subject_suffix {
                doc.set("git", "commit_subject_suffix", TomlVal::Str(suffix.clone()));
            }
            if self.git.incremental_publish {
                doc.set("git", "incremental_publish", TomlVal::Bool(true));
            }
        }

        // [worker] & [worker.env]
        if !self.worker.is_default() {
            if let Some(mode) = &self.worker.collaboration {
                doc.set("worker", "collaboration", TomlVal::Str(mode.clone()));
            }
            if let Some(ref preamble) = self.worker.preamble {
                doc.set("worker", "preamble", TomlVal::Str(preamble.clone()));
            }
            if let Some(reviewer) = &self.worker.plan_reviewer {
                doc.set("worker", "plan_reviewer", TomlVal::Str(reviewer.clone()));
            }
            if self.worker.max_spawn_explicit || self.worker.max_spawn > 0 {
                doc.set(
                    "worker",
                    "max_spawn",
                    TomlVal::Int(self.worker.max_spawn as i64),
                );
            }
            if let Some(budget) = self.worker.max_budget_usd {
                doc.set("worker", "max_budget_usd", TomlVal::Float(budget));
            }
            for (k, v) in &self.worker.env {
                doc.set("worker.env", k.clone(), TomlVal::Str(v.clone()));
            }
        }

        // [sandbox]
        if !self.sandbox.is_default() {
            doc.set("sandbox", "mode", TomlVal::Str(self.sandbox.mode.clone()));
            doc.set(
                "sandbox",
                "gate_network",
                TomlVal::Bool(self.sandbox.gate_network),
            );
            doc.set(
                "sandbox",
                "worker_network",
                TomlVal::Bool(self.sandbox.worker_network),
            );
            if let Some(cpu) = self.sandbox.cpu_quota_pct {
                doc.set("sandbox", "cpu_quota_pct", TomlVal::Int(i64::from(cpu)));
            }
            if let Some(mem) = self.sandbox.memory_max_mb {
                doc.set("sandbox", "memory_max_mb", TomlVal::Int(mem as i64));
            }
        }

        // [sidecars.<name>]
        for (name, sc) in &self.sidecars {
            let table = format!("sidecars.{name}");
            doc.set(&table, "kind", TomlVal::Str(sc.kind.clone()));
            if let Some(ref tpl) = sc.template {
                doc.set(&table, "template", TomlVal::Str(tpl.clone()));
            }
            if let Some(ref sql) = sc.init_sql {
                doc.set(&table, "init_sql", TomlVal::Str(sql.clone()));
            }
        }

        for (model, rate) in &self.pricing {
            // Loading canonicalizes model names. Reuse the original spelling on save.
            let table = doc
                .sections()
                .iter()
                .find(|section| {
                    section
                        .name
                        .strip_prefix("pricing.")
                        .is_some_and(|name| name.trim().eq_ignore_ascii_case(model))
                })
                .map(|section| section.name.clone())
                .unwrap_or_else(|| format!("pricing.{model}"));
            doc.set(&table, "input_per_m", TomlVal::Float(rate.input_per_m));
            doc.set(&table, "cached_per_m", TomlVal::Float(rate.cached_per_m));
            doc.set(&table, "output_per_m", TomlVal::Float(rate.output_per_m));
        }
    }

    /// Render this config as a fresh [`TomlDoc`].
    pub fn to_toml_doc(&self) -> TomlDoc {
        let mut doc = TomlDoc::new();
        self.apply_to_doc(&mut doc);
        doc
    }

    /// Render this config to TOML text.
    pub fn to_toml_string(&self) -> String {
        self.to_toml_doc().to_toml_string()
    }

    /// Atomically save this config to `path`, preserving any pre-existing custom
    /// sections and section ordering already present in `path`.
    pub fn save_to_path(&self, path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let mut doc = match fs::read_to_string(path) {
            Ok(existing) => TomlDoc::parse(&existing).map_err(|e| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("invalid TOML in {}: {e}", path.display()),
                )
            })?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => TomlDoc::new(),
            Err(e) => {
                return Err(io::Error::new(
                    e.kind(),
                    format!("cannot read {}: {e}", path.display()),
                ))
            }
        };
        self.apply_to_doc(&mut doc);
        let rendered = doc.to_toml_string();

        let tmp = path.with_extension(format!("toml.{}.tmp", std::process::id()));
        fs::write(&tmp, rendered)?;
        fs::rename(&tmp, path)?;
        Ok(())
    }

    /// Expand `{slot_dir}` and `{cache_dir}` placeholders in `[worker.env]` and
    /// `[cache.env]`, and wire `cache.swiftpm_packages_dir` and
    /// `cache.xcode_compilation_cache` into the returned environment map.
    pub fn expand_cache_env(&self, slot_dir: &Path, cache_dir: &Path) -> BTreeMap<String, String> {
        let slot_s = slot_dir.to_string_lossy();
        let cache_s = cache_dir.to_string_lossy();
        let expand = |v: &str| {
            v.replace("{slot_dir}", &slot_s)
                .replace("{cache_dir}", &cache_s)
        };
        let mut env = BTreeMap::new();
        for (k, v) in &self.worker.env {
            env.insert(k.clone(), expand(v));
        }
        if let Some(ref spm) = self.cache.swiftpm_packages_dir {
            let trimmed = spm.trim();
            if !trimmed.is_empty() {
                let expanded = expand_swarm_path(&expand(trimmed));
                env.insert(
                    "SWARM_SPMS_DIR".to_owned(),
                    expanded.to_string_lossy().into_owned(),
                );
            }
        }
        if self.cache.xcode_compilation_cache {
            env.insert(
                "COMPILATION_CACHE_ENABLE_CACHING".to_owned(),
                "YES".to_owned(),
            );
            env.insert(
                "SWARM_COMPILATION_CACHE_DIR".to_owned(),
                cache_dir
                    .join("CompilationCache")
                    .to_string_lossy()
                    .into_owned(),
            );
        }
        for (k, v) in &self.cache.env {
            env.insert(k.clone(), expand(v));
        }
        env
    }

    /// Resolve the base slots directory (parent of `<repo-id>/`), honoring
    /// `SWARM_HOME` for default `~/.swarm/...` paths while preserving explicit
    /// custom non-default paths (such as those pinned in `.swarm/local.toml`).
    pub fn resolve_slots_base_root(&self, repo_id: &str) -> PathBuf {
        let raw = self.slots.root.trim();
        if raw.is_empty() {
            return SlotPool::default_slots_base_root();
        }
        let expanded = expand_swarm_path(raw);
        strip_repo_id_suffix(expanded, repo_id)
    }

    /// Resolve the shared cache root directory for `repo_id`, honoring
    /// `SWARM_HOME` for default `~/.swarm/...` paths while preserving explicit
    /// custom non-default paths.
    pub fn resolve_cache_root(&self, repo_id: &str) -> PathBuf {
        let raw = self.cache.shared_root.trim();
        if raw.is_empty() {
            return SlotPool::default_cache_root(repo_id);
        }
        expand_swarm_path(raw)
    }
}

fn strip_repo_id_suffix(path: PathBuf, repo_id: &str) -> PathBuf {
    if path.file_name().and_then(|n| n.to_str()) == Some(repo_id) {
        path.parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or(path)
    } else {
        path
    }
}

/// Deterministic repository identifier `<slug>-<sha256[..8]>` derived from the
/// canonical repository path.
pub fn repo_id_for(repo: &Path) -> String {
    let canonical = repo
        .canonicalize()
        .or_else(|_| std::path::absolute(repo))
        .unwrap_or_else(|_| repo.to_path_buf());

    let raw_name = canonical
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("repo");
    let slug = sanitize_slug(raw_name);
    let digest = sha256_hex(canonical.to_string_lossy().as_bytes());
    format!("{slug}-{}", &digest[..8])
}

/// Resolve a configured Swarmspace path (`slots.root`, `cache.shared_root`, etc.).
///
/// When `SWARM_HOME` is explicitly set and non-empty, default `~/.swarm/...`
/// paths resolve under `$SWARM_HOME/...` so portable `swarm.toml` files
/// consistently honor `SWARM_HOME`. Custom non-default paths (for example
/// `/Volumes/SSD/slots` or `~/my-slots` pinned in `.swarm/local.toml`) are
/// preserved untouched.
pub fn expand_swarm_path(path: &str) -> PathBuf {
    let swarm_home = std::env::var("SWARM_HOME").ok();
    let home = std::env::var("HOME").ok();
    expand_swarm_path_with(path, swarm_home.as_deref(), home.as_deref())
}

/// Pure helper backing [`expand_swarm_path`] for deterministic unit testing.
pub fn expand_swarm_path_with(path: &str, swarm_home: Option<&str>, home: Option<&str>) -> PathBuf {
    let trimmed = path.trim();
    if let Some(sh) = swarm_home.map(str::trim).filter(|s| !s.is_empty()) {
        if trimmed == "~/.swarm" {
            return PathBuf::from(sh);
        }
        if let Some(rest) = trimmed.strip_prefix("~/.swarm/") {
            return PathBuf::from(sh).join(rest);
        }
    }
    if let Some(rest) = trimmed.strip_prefix("~/") {
        if let Some(h) = home.filter(|s| !s.is_empty()) {
            return PathBuf::from(h).join(rest);
        }
    }
    PathBuf::from(trimmed)
}

/// Derive a full [`SwarmConfig`] from measured calibration data, respecting the
/// #13 disk-budget resolution (`build_slots = 1` and `self_check = "shed"` when
/// `exclusive && free_disk_gb < 50.0`; `disk_floor_gb` is `input.disk_floor_gb`).
///
/// If `existing` is supplied and has `profile.pinned == true`, the user's
/// `[profile]` section is preserved untouched while `[calibration]`, `[repo]`,
/// and `[gate]` are updated.
pub fn derive_from_calibration(
    existing: Option<&SwarmConfig>,
    input: &CalibrationInput,
) -> SwarmConfig {
    let mut cfg = existing.cloned().unwrap_or_default();
    cfg.schema_version = SCHEMA_VERSION;

    // [repo]
    cfg.repo.id = input.repo_id.clone();
    cfg.repo.ecosystem = input.ecosystem.clone();
    cfg.repo.toolchain_fingerprint = input.toolchain_fingerprint.clone();

    // [gate]
    cfg.gate.full_cmd = Some(input.full_cmd.clone());
    cfg.gate.fast_cmd = input.fast_cmd.clone();
    cfg.gate.timeout_s = ((input.cold_s * 1.5).max(input.warm_s * 3.0).ceil() as u64).max(60);
    cfg.gate.fast_timeout_s = derive_fast_timeout_s(input.fast_warm_s, input.warm_s);
    if cfg.gate.always_full.is_empty() {
        cfg.gate.always_full = default_always_full(&input.ecosystem);
    }

    // [calibration]
    cfg.calibration.calibrated_at_unix = input.calibrated_at_unix;
    cfg.calibration.base_sha = input.base_sha.clone();
    cfg.calibration.host_fingerprint = input.host_fingerprint.clone();
    cfg.calibration.cold_s = input.cold_s;
    cfg.calibration.warm_s = input.warm_s;
    cfg.calibration.noop_s = input.noop_s;
    cfg.calibration.fast_warm_s = input.fast_warm_s;
    cfg.calibration.warm_cv = input.warm_cv;
    cfg.calibration.peak_rss_mb = input.peak_rss_mb;
    cfg.calibration.checkout_mb = input.checkout_mb;
    cfg.calibration.build_artifacts_mb = input.build_artifacts_mb;
    cfg.calibration.cow_supported = input.cow_supported;
    cfg.calibration.exclusive = input.exclusive;
    cfg.calibration.exclusivity_reason = input.exclusivity_reason.clone();
    cfg.calibration.parallel_scaling_ratio = input.parallel_scaling_ratio;

    // Core concurrency & disk math.
    let cores = input.cores.max(1);
    let max_concurrent_builds = if input.exclusive {
        1
    } else {
        let ram_cap = if input.peak_rss_mb > 0 {
            ((0.70 * input.total_ram_mb as f64) / input.peak_rss_mb as f64).floor() as usize
        } else {
            4
        };
        (cores / 2).max(1).min(ram_cap.max(1)).clamp(1, 4)
    };

    let gate_lanes = if input.exclusive || input.parallel_scaling_ratio.is_some_and(|r| r >= 1.35) {
        1
    } else {
        max_concurrent_builds.clamp(1, 2)
    };

    let worker_slots = (cores / 2 + 1).clamp(2, 8);
    let disk_floor_gb = input.disk_floor_gb;
    let usable_disk_gb = (input.free_disk_gb - disk_floor_gb).max(0.0);

    // #13 Conflict #5 resolution: on `exclusive && free_disk_gb < 50.0`,
    // force `build_slots = 1` (`gate/` only) and `self_check = "shed"`.
    let tight_exclusive = input.exclusive && input.free_disk_gb < 50.0;
    let build_slots = if tight_exclusive {
        1
    } else {
        let build_gb = (input.build_artifacts_mb as f64 / 1024.0).max(0.25);
        let disk_cap = (usable_disk_gb / build_gb).floor() as usize;
        disk_cap.clamp(1, max_concurrent_builds + 1)
    };

    let landing_mode = if let Some(fast_s) = input.fast_warm_s {
        if fast_s * 2.0 <= input.warm_s || (input.exclusive && fast_s <= input.warm_s * 0.85) {
            "tiered-train"
        } else if input.warm_s >= 15.0 || input.exclusive {
            "train"
        } else {
            "land"
        }
    } else if input.warm_s >= 15.0 || input.exclusive {
        "train"
    } else {
        "land"
    };

    let train_max_batch = if landing_mode == "land" {
        1
    } else {
        let raw = (input.warm_s / 30.0).ceil() as usize;
        raw.clamp(if input.exclusive { 2 } else { 1 }, 8)
    };

    // [profile] (only overwrite when not pinned by user)
    if !cfg.profile.pinned {
        cfg.profile.landing_mode = landing_mode.to_owned();
        cfg.profile.publish_policy = "ff-clean".to_owned();
        cfg.profile.max_concurrent_agents = worker_slots;
        cfg.profile.max_concurrent_builds = max_concurrent_builds;
        cfg.profile.gate_lanes = gate_lanes;
        cfg.profile.train_max_batch = train_max_batch;
        cfg.profile.preserve_tmpdir = cfg!(target_os = "macos") || input.ecosystem == "xcode";
    }

    // [slots]
    cfg.slots.root = input
        .slots_root_override
        .clone()
        .unwrap_or_else(|| format!("~/.swarm/slots/{}", input.repo_id));
    cfg.slots.worker_slots = worker_slots;
    cfg.slots.build_slots = build_slots;
    cfg.slots.disk_floor_gb = disk_floor_gb;
    cfg.slots.max_total_disk_gb = if usable_disk_gb >= 8.0 {
        usable_disk_gb.min(24.0)
    } else {
        8.0
    };

    // [broker]
    cfg.broker.self_check = if tight_exclusive {
        "shed".to_owned()
    } else if input.exclusive {
        "fast-only".to_owned()
    } else {
        "allow".to_owned()
    };
    cfg.broker.max_self_check_queue = if tight_exclusive { 0 } else { 2 };
    if cfg.broker.heavy_commands.is_empty() {
        cfg.broker.heavy_commands = default_heavy_commands(&input.ecosystem);
    }

    // [protect]
    if cfg.protect.mode.is_empty() {
        cfg.protect.mode = "identity".to_owned();
    }

    // [cache] & [cache.env]
    let shared_root = input
        .cache_root_override
        .clone()
        .unwrap_or_else(|| format!("~/.swarm/cache/{}", input.repo_id));
    cfg.cache.shared_root = shared_root.clone();
    // Per #13 critique #2: do NOT auto-enable experimental Xcode CAS in MVP.
    cfg.cache.xcode_compilation_cache = false;
    cfg.cache.sccache =
        input.sccache_available && matches!(input.ecosystem.as_str(), "cargo") && worker_slots > 1;
    if matches!(input.ecosystem.as_str(), "xcode" | "swiftpm") {
        cfg.cache.swiftpm_packages_dir = Some(format!("{shared_root}/SourcePackages"));
    }

    cfg.cache
        .env
        .entry("SWARM_DERIVED_DATA".to_owned())
        .or_insert_with(|| "{slot_dir}/derived".to_owned());
    match input.ecosystem.as_str() {
        "xcode" | "swiftpm" => {
            cfg.cache
                .env
                .entry("SWARM_SPMS_DIR".to_owned())
                .or_insert_with(|| "{cache_dir}/SourcePackages".to_owned());
        }
        "cargo" => {
            cfg.cache
                .env
                .entry("CARGO_TARGET_DIR".to_owned())
                .or_insert_with(|| "{slot_dir}/derived".to_owned());
            if cfg.cache.sccache {
                cfg.cache
                    .env
                    .entry("RUSTC_WRAPPER".to_owned())
                    .or_insert_with(|| "sccache".to_owned());
                cfg.cache
                    .env
                    .entry("CARGO_INCREMENTAL".to_owned())
                    .or_insert_with(|| "0".to_owned());
            } else if existing.is_some_and(|prev| prev.cache.sccache)
                && cfg.cache.env.get("RUSTC_WRAPPER").map(String::as_str) == Some("sccache")
            {
                cfg.cache.env.remove("RUSTC_WRAPPER");
            }
        }
        _ => {}
    }

    cfg
}

/// Compute `gate.fast_timeout_s` with a safety floor when a narrowing `fast_cmd`
/// ran zero targets on a single-file probe (`fast_warm_s < 5.0`) on a slow repo
/// (`warm_s >= 60.0`), preventing multi-target fast trains from spuriously timing
/// out at 30s.
pub fn derive_fast_timeout_s(fast_warm_s: Option<f64>, warm_s: f64) -> u64 {
    let slow_floor = ((warm_s * 0.6).ceil() as u64).max(180);
    match fast_warm_s {
        Some(f) => {
            let base = ((f * 3.0).ceil() as u64).max(30);
            if f < 5.0 && warm_s >= 60.0 {
                base.max(slow_floor)
            } else {
                base
            }
        }
        None => {
            if warm_s >= 60.0 {
                slow_floor
            } else {
                90
            }
        }
    }
}

fn default_always_full(ecosystem: &str) -> Vec<String> {
    match ecosystem {
        "xcode" | "swiftpm" => vec![
            "**/Package.swift".to_owned(),
            "**/Package.resolved".to_owned(),
            "**/*.xcodeproj/project.pbxproj".to_owned(),
            "**/*.xcworkspace/**".to_owned(),
            "**/*.xcconfig".to_owned(),
            "**/*.xctestplan".to_owned(),
            "**/.swift-format".to_owned(),
            "**/Info.plist".to_owned(),
            "**/*.entitlements".to_owned(),
            "swarm.toml".to_owned(),
        ],
        "cargo" => vec!["Cargo.toml".to_owned(), "Cargo.lock".to_owned()],
        "node" => vec![
            "package.json".to_owned(),
            "package-lock.json".to_owned(),
            "pnpm-lock.yaml".to_owned(),
            "yarn.lock".to_owned(),
        ],
        "python" => vec![
            "pyproject.toml".to_owned(),
            "requirements.txt".to_owned(),
            "uv.lock".to_owned(),
        ],
        "go" => vec!["go.mod".to_owned(), "go.sum".to_owned()],
        _ => Vec::new(),
    }
}

fn default_heavy_commands(ecosystem: &str) -> Vec<String> {
    match ecosystem {
        "xcode" | "swiftpm" => vec![
            "xcodebuild".to_owned(),
            "swift".to_owned(),
            "swiftc".to_owned(),
            "xcrun".to_owned(),
        ],
        "cargo" => vec!["cargo".to_owned(), "rustc".to_owned()],
        "node" => vec![
            "npm".to_owned(),
            "pnpm".to_owned(),
            "yarn".to_owned(),
            "tsc".to_owned(),
        ],
        "python" => vec!["pytest".to_owned()],
        "go" => vec!["go".to_owned()],
        _ => Vec::new(),
    }
}

fn sanitize_slug(name: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        "repo".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// State root shared by the server and dashboard.
pub fn mcp_data_dir() -> std::path::PathBuf {
    if let Ok(dir) = std::env::var("SWARM_MCP_DATA_DIR") {
        if !dir.trim().is_empty() {
            return std::path::PathBuf::from(dir);
        }
    }
    let root = expand_swarm_path("~/.swarm/mcp");
    // Fail closed at startup if home could not be resolved.
    if root.is_absolute() {
        root
    } else {
        std::path::PathBuf::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "swarm-config-{label}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn swift_xcode_input() -> CalibrationInput {
        CalibrationInput {
            repo_id: "sample-app-a1b2c3d4".to_owned(),
            ecosystem: "xcode".to_owned(),
            toolchain_fingerprint: "xcode-16.2".to_owned(),
            full_cmd: "scripts/verify full".to_owned(),
            fast_cmd: Some("scripts/verify fast".to_owned()),
            calibrated_at_unix: 1_765_397_721,
            base_sha: "deadbeef".to_owned(),
            host_fingerprint: "aarch64-macos-10c-16gb".to_owned(),
            cores: 10,
            total_ram_mb: 16_384,
            free_disk_gb: 37.3,
            cold_s: 312.4,
            warm_s: 48.2,
            noop_s: 19.6,
            fast_warm_s: Some(24.1),
            warm_cv: 0.08,
            peak_rss_mb: 6840,
            checkout_mb: 420,
            build_artifacts_mb: 6150,
            cow_supported: true,
            exclusive: true,
            exclusivity_reason: "xcode_low_ram_or_slow_cold".to_owned(),
            parallel_scaling_ratio: None,
            sccache_available: false,
            slots_root_override: None,
            cache_root_override: None,
            disk_floor_gb: 8.0,
        }
    }

    #[test]
    fn derivation_honors_conflict_13_tight_disk_exclusive_math() {
        let cfg = derive_from_calibration(None, &swift_xcode_input());
        assert_eq!(cfg.slots.build_slots, 1);
        assert_eq!(cfg.slots.worker_slots, 6);
        assert_eq!(cfg.slots.disk_floor_gb, 8.0);
        assert_eq!(cfg.broker.self_check, "shed");
        assert_eq!(cfg.broker.max_self_check_queue, 0);
        assert_eq!(cfg.profile.landing_mode, "tiered-train");
        assert_eq!(cfg.profile.max_concurrent_builds, 1);
        assert_eq!(cfg.profile.gate_lanes, 1);
        assert!(cfg.profile.preserve_tmpdir);
        assert!(!cfg.cache.xcode_compilation_cache);
        assert_eq!(
            cfg.cache.env.get("SWARM_DERIVED_DATA").map(String::as_str),
            Some("{slot_dir}/derived")
        );
        assert_eq!(
            cfg.cache.env.get("SWARM_SPMS_DIR").map(String::as_str),
            Some("{cache_dir}/SourcePackages")
        );
    }

    #[test]
    fn derivation_for_parallel_fast_cargo_repo_enables_parallel_lanes_and_land_mode() {
        let input = CalibrationInput {
            repo_id: "fast-rust-12345678".to_owned(),
            ecosystem: "cargo".to_owned(),
            toolchain_fingerprint: "rustc-1.87.0".to_owned(),
            full_cmd: "cargo test".to_owned(),
            fast_cmd: None,
            calibrated_at_unix: 100,
            base_sha: "abc".to_owned(),
            host_fingerprint: "x86_64-linux-16c-64gb".to_owned(),
            cores: 16,
            total_ram_mb: 65_536,
            free_disk_gb: 200.0,
            cold_s: 12.0,
            warm_s: 1.5,
            noop_s: 0.4,
            fast_warm_s: None,
            warm_cv: 0.05,
            peak_rss_mb: 1024,
            checkout_mb: 50,
            build_artifacts_mb: 512,
            cow_supported: false,
            exclusive: false,
            exclusivity_reason: "parallel_ok".to_owned(),
            parallel_scaling_ratio: Some(1.12),
            sccache_available: true,
            slots_root_override: None,
            cache_root_override: None,
            disk_floor_gb: 8.0,
        };
        let cfg = derive_from_calibration(None, &input);
        assert_eq!(cfg.profile.landing_mode, "land");
        assert_eq!(cfg.profile.max_concurrent_builds, 4);
        assert_eq!(cfg.profile.gate_lanes, 2);
        assert_eq!(cfg.slots.build_slots, 5);
        assert_eq!(cfg.broker.self_check, "allow");
        assert!(cfg.cache.sccache);
        assert_eq!(
            cfg.cache.env.get("RUSTC_WRAPPER").map(String::as_str),
            Some("sccache")
        );
    }

    #[test]
    fn cargo_recalibration_removes_only_the_generated_sccache_wrapper() {
        let mut input = CalibrationInput {
            ecosystem: "cargo".to_owned(),
            sccache_available: true,
            ..swift_xcode_input()
        };
        let mut previous = derive_from_calibration(None, &input);
        assert_eq!(previous.cache.env["RUSTC_WRAPPER"], "sccache");

        input.sccache_available = false;
        let current = derive_from_calibration(Some(&previous), &input);
        assert!(!current.cache.sccache);
        let env = current.expand_cache_env(Path::new("slot"), Path::new("cache"));
        assert!(!env.contains_key("RUSTC_WRAPPER"));

        previous
            .cache
            .env
            .insert("RUSTC_WRAPPER".to_owned(), "custom-wrapper".to_owned());
        let current = derive_from_calibration(Some(&previous), &input);
        assert_eq!(current.cache.env["RUSTC_WRAPPER"], "custom-wrapper");
    }

    #[test]
    fn pinned_profile_is_preserved_across_recalibration() {
        let mut existing = derive_from_calibration(None, &swift_xcode_input());
        existing.profile.pinned = true;
        existing.profile.max_concurrent_agents = 3;
        existing.profile.landing_mode = "train".to_owned();

        let updated = derive_from_calibration(Some(&existing), &swift_xcode_input());
        assert!(updated.profile.pinned);
        assert_eq!(updated.profile.max_concurrent_agents, 3);
        assert_eq!(updated.profile.landing_mode, "train");
    }

    #[test]
    fn toml_roundtrip_local_overlay_and_section_preserving_save() {
        let tmp = TempDir::new("roundtrip");
        let base_cfg = derive_from_calibration(None, &swift_xcode_input());
        let repo_toml = tmp.0.join(REPO_CONFIG_FILE);

        // Pre-seed a custom user section to confirm save_to_path preserves it!
        fs::write(&repo_toml, "[custom]\nowner = \"team-ios\"\n").unwrap();
        base_cfg.save_to_path(&repo_toml).unwrap();

        let raw = fs::read_to_string(&repo_toml).unwrap();
        assert!(raw.contains("[custom]"), "{raw}");
        assert!(raw.contains("owner = \"team-ios\""), "{raw}");

        // Roundtrip parse matches base_cfg exactly.
        let reparsed = SwarmConfig::from_toml_str(&raw).unwrap();
        assert_eq!(reparsed, base_cfg);

        // Write `.swarm/local.toml` overriding slots and broker.
        let local_toml = tmp.0.join(LOCAL_CONFIG_FILE);
        fs::create_dir_all(local_toml.parent().unwrap()).unwrap();
        fs::write(
            &local_toml,
            "[slots]\nworker_slots = 4\nbuild_slots = 2\n[broker]\nself_check = \"fast-only\"\n",
        )
        .unwrap();

        let loaded = SwarmConfig::load_for_repo(&tmp.0).unwrap().unwrap();
        assert_eq!(loaded.slots.worker_slots, 4);
        assert_eq!(loaded.slots.build_slots, 2);
        assert_eq!(loaded.broker.self_check, "fast-only");
        // Non-overridden fields still come from swarm.toml.
        assert_eq!(loaded.repo.id, "sample-app-a1b2c3d4");
        assert_eq!(loaded.gate.full_cmd.as_deref(), Some("scripts/verify full"));
    }

    #[test]
    fn recalibration_replaces_then_clears_saved_fast_command() {
        let tmp = TempDir::new("fast-command");
        let path = tmp.0.join(REPO_CONFIG_FILE);
        let mut input = swift_xcode_input();
        let mut cfg = derive_from_calibration(None, &input);
        cfg.save_to_path(&path).unwrap();

        for command in [Some("scripts/verify quick"), None] {
            input.fast_cmd = command.map(str::to_owned);
            cfg = derive_from_calibration(Some(&cfg), &input);
            cfg.save_to_path(&path).unwrap();
            let loaded = SwarmConfig::load_for_repo(&tmp.0).unwrap().unwrap();
            assert_eq!(loaded.gate.fast_cmd.as_deref(), command);
            assert_eq!(
                loaded.gate.full_cmd.as_deref(),
                Some(input.full_cmd.as_str())
            );
        }
    }

    #[test]
    fn save_to_path_refuses_malformed_existing_file_and_leaves_it_unchanged() {
        let tmp = TempDir::new("malformed-save");
        let path = tmp.0.join(REPO_CONFIG_FILE);
        let original = "# team notes\n[worker]\ntimeout_s = \n[custom]\nowner = \"team-ios\"\n";
        fs::write(&path, original).unwrap();

        let cfg = derive_from_calibration(None, &swift_xcode_input());
        let err = cfg.save_to_path(&path).unwrap_err();

        assert_eq!(err.kind(), io::ErrorKind::InvalidData, "{err}");
        assert!(
            err.to_string()
                .contains(&format!("invalid TOML in {}", path.display())),
            "{err}"
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
    }

    #[test]
    fn repo_id_for_is_deterministic_and_slugified() {
        let tmp = TempDir::new("Sample App!!");
        let id1 = repo_id_for(&tmp.0);
        let id2 = repo_id_for(&tmp.0);
        assert_eq!(id1, id2);
        let (slug, hash) = id1.rsplit_once('-').unwrap();
        assert!(slug.starts_with("swarm-config-sample-app"), "{id1}");
        assert_eq!(hash.len(), 8);
        assert!(hash.bytes().all(|b| b.is_ascii_hexdigit()));
    }

    #[test]
    fn xcode_and_swiftpm_derivation_populates_heavy_commands_always_full_and_spm_cache() {
        for eco in ["xcode", "swiftpm"] {
            let mut input = swift_xcode_input();
            input.ecosystem = eco.to_owned();
            // Simulate upgrading a previously misclassified "generic" config that already
            // had SWARM_DERIVED_DATA in [cache.env].
            let mut existing = SwarmConfig::default();
            existing.repo.ecosystem = "generic".to_owned();
            existing.cache.env.insert(
                "SWARM_DERIVED_DATA".to_owned(),
                "{slot_dir}/derived".to_owned(),
            );

            let cfg = derive_from_calibration(Some(&existing), &input);
            assert_eq!(
                cfg.broker.heavy_commands,
                vec!["xcodebuild", "swift", "swiftc", "xcrun"],
                "ecosystem={eco}"
            );
            for pat in [
                "**/Package.swift",
                "**/Package.resolved",
                "**/*.xcodeproj/project.pbxproj",
                "**/*.xcworkspace/**",
                "**/*.xcconfig",
                "**/*.xctestplan",
                "**/.swift-format",
                "swarm.toml",
            ] {
                assert!(
                    cfg.gate.always_full.iter().any(|p| p == pat),
                    "missing {pat} in always_full for {eco}: {:?}",
                    cfg.gate.always_full
                );
            }
            assert_eq!(
                cfg.cache.swiftpm_packages_dir.as_deref(),
                Some("~/.swarm/cache/sample-app-a1b2c3d4/SourcePackages")
            );
            assert_eq!(
                cfg.cache.env.get("SWARM_SPMS_DIR").map(String::as_str),
                Some("{cache_dir}/SourcePackages")
            );
        }
    }

    #[test]
    fn fast_timeout_s_enforces_slow_repo_floor_when_narrow_probe_is_trivial() {
        // Swift/Xcode pilot: fast_warm_s = 1.26s (< 5.0) while warm_s = 261.94s (>= 60.0).
        // ceil(261.94 * 0.6) = 158 -> floor max(158, 180) = 180.
        assert_eq!(derive_fast_timeout_s(Some(1.26), 261.94), 180);

        // Very slow warm repo: ceil(400 * 0.6) = 240 > 180 -> 240.
        assert_eq!(derive_fast_timeout_s(Some(2.0), 400.0), 240);

        // Real non-trivial fast measurement is NOT artificially inflated.
        assert_eq!(derive_fast_timeout_s(Some(24.1), 48.2), 73);
        assert_eq!(derive_fast_timeout_s(Some(20.0), 200.0), 60);

        // Fast repos (< 60s warm) keep the 30s floor.
        assert_eq!(derive_fast_timeout_s(Some(0.5), 5.0), 30);

        // Missing fast_warm_s (e.g. Stage 2c timed out) still respects slow repo floor.
        assert_eq!(derive_fast_timeout_s(None, 261.94), 180);
        assert_eq!(derive_fast_timeout_s(None, 10.0), 90);
    }

    #[test]
    fn swarm_home_resolves_default_paths_without_clobbering_pinned_local_overrides() {
        assert_eq!(
            expand_swarm_path_with(
                "~/.swarm/slots/pd-1234",
                Some("/Volumes/Projects SSD/swarm-home"),
                Some("/Users/dev"),
            ),
            PathBuf::from("/Volumes/Projects SSD/swarm-home/slots/pd-1234")
        );
        assert_eq!(
            expand_swarm_path_with(
                "~/.swarm/cache/pd-1234",
                Some("/Volumes/Projects SSD/swarm-home"),
                Some("/Users/dev"),
            ),
            PathBuf::from("/Volumes/Projects SSD/swarm-home/cache/pd-1234")
        );
        // Without SWARM_HOME, defaults expand against HOME.
        assert_eq!(
            expand_swarm_path_with("~/.swarm/slots/pd-1234", None, Some("/Users/dev")),
            PathBuf::from("/Users/dev/.swarm/slots/pd-1234")
        );
        // Explicit custom paths (e.g. pinned in .swarm/local.toml) are NOT overridden by SWARM_HOME.
        assert_eq!(
            expand_swarm_path_with(
                "/Volumes/FastNVMe/custom-slots/pd-1234",
                Some("/Volumes/Projects SSD/swarm-home"),
                Some("/Users/dev"),
            ),
            PathBuf::from("/Volumes/FastNVMe/custom-slots/pd-1234")
        );
        assert_eq!(
            expand_swarm_path_with(
                "~/custom-slots/pd-1234",
                Some("/Volumes/Projects SSD/swarm-home"),
                Some("/Users/dev"),
            ),
            PathBuf::from("/Users/dev/custom-slots/pd-1234")
        );
    }

    #[test]
    fn git_worker_and_xcode_cache_config_roundtrip_and_expand() {
        let raw = r#"
schema_version = 1

[git]
author_name = "inherit"
author_email = "inherit"
commit_subject_suffix = "[ci skip]"
incremental_publish = true

[worker]
preamble = "Read AGENTS.md and use scripts/verify fast."

[worker.env]
PD_BUILD_JOBS = "8"
PD_GATE_BUILD = "1"

[cache]
swiftpm_packages_dir = "{cache_dir}/SourcePackages"
xcode_compilation_cache = true
"#;
        let cfg = SwarmConfig::from_toml_str(raw).unwrap();
        assert_eq!(cfg.git.author_name.as_deref(), Some("inherit"));
        assert_eq!(cfg.git.commit_subject_suffix.as_deref(), Some("[ci skip]"));
        assert!(cfg.git.incremental_publish);
        assert_eq!(
            cfg.worker.preamble.as_deref(),
            Some("Read AGENTS.md and use scripts/verify fast.")
        );
        assert_eq!(
            cfg.worker.env.get("PD_BUILD_JOBS").map(String::as_str),
            Some("8")
        );

        // Round-trip through TOML serialization.
        let rendered = cfg.to_toml_string();
        let reparsed = SwarmConfig::from_toml_str(&rendered).unwrap();
        assert_eq!(reparsed.git, cfg.git);
        assert_eq!(reparsed.worker, cfg.worker);

        // Cache + worker env expansion wires swiftpm_packages_dir and xcode_compilation_cache.
        let env = cfg.expand_cache_env(Path::new("/tmp/slot"), Path::new("/tmp/cache"));
        assert_eq!(env.get("PD_BUILD_JOBS").map(String::as_str), Some("8"));
        assert_eq!(
            env.get("SWARM_SPMS_DIR").map(String::as_str),
            Some("/tmp/cache/SourcePackages")
        );
        assert_eq!(
            env.get("COMPILATION_CACHE_ENABLE_CACHING")
                .map(String::as_str),
            Some("YES")
        );
        assert_eq!(
            env.get("SWARM_COMPILATION_CACHE_DIR").map(String::as_str),
            Some("/tmp/cache/CompilationCache")
        );

        // CommitStyle suffix appends once to subject line only.
        let style = CommitStyle {
            author_name: Some("Deren".into()),
            author_email: Some("deren@example.com".into()),
            subject_suffix: Some("[ci skip]".into()),
        };
        assert_eq!(
            style.apply_to_message("swarm(agent-1): Add test\n\nSwarm-Task: agent-1\n"),
            "swarm(agent-1): Add test [ci skip]\n\nSwarm-Task: agent-1\n"
        );
        assert_eq!(
            style.apply_to_message("swarm(agent-1): Add test [ci skip]\n\nBody"),
            "swarm(agent-1): Add test [ci skip]\n\nBody"
        );
    }

    #[test]
    fn standalone_notes_configuration_requires_migration() {
        let error = SwarmConfig::from_toml_str("[worker]\nnotes = true\n").unwrap_err();
        assert!(error.contains("[worker] notes = true"), "{error}");
        assert!(error.contains("collaboration = \"messages\""), "{error}");
        assert!(error.contains("\"adaptive\""), "{error}");
        let disabled = SwarmConfig::from_toml_str("[worker]\nnotes = false\n").unwrap();
        assert_eq!(disabled, SwarmConfig::from_toml_str("").unwrap());
        assert!(SwarmConfig::from_toml_str("[worker]\nnotes = \"false\"\n").is_err());

        let dir = TempDir::new("legacy-notes");
        let base = dir.0.join("swarm.toml");
        let local = dir.0.join("local.toml");
        fs::write(&base, "[worker]\nnotes = true\n").unwrap();
        fs::write(&local, "[worker]\nnotes = false\n").unwrap();
        let error = SwarmConfig::load_layered(Some(&base), Some(&local))
            .unwrap_err()
            .to_string();
        assert!(error.contains(&base.display().to_string()), "{error}");
        assert!(error.contains("collaboration"), "{error}");
    }

    #[test]
    fn a_mistyped_value_is_an_error_naming_table_key_and_value() {
        for (raw, wanted) in [
            (
                "[gate]\ntimeout_s = \"900\"\n",
                "[gate] timeout_s must be a non-negative integer, found \"900\"",
            ),
            ("[gate]\ntimeout_s = 900.0\n", "[gate] timeout_s must be"),
            (
                "[gate]\nfull_cmd = [\"cargo\", \"test\"]\n",
                "[gate] full_cmd must be a string",
            ),
            ("[protect]\nassertion_balance = \"no\"\n", "true or false"),
            ("schema_version = \"1\"\n", "schema_version must be"),
            (
                "[worker.env]\nJOBS = 8\n",
                "[worker.env] JOBS must be a string",
            ),
            (
                "[protect]\nmode = \"sematic\"\n",
                "[protect] mode = \"sematic\" is not recognized",
            ),
            (
                "[profile]\npublish_policy = \"stage\"\n",
                "[profile] publish_policy = \"stage\" is not recognized",
            ),
            ("[profile]\nlanding_mode = \"trains\"\n", "tiered-train"),
            (
                "[broker]\nself_check = \"deny\"\n",
                "allow, fast-only or shed",
            ),
            (
                "[profile]\nmax_concurrent_agents = 0\n",
                "[profile] max_concurrent_agents = 0 is not recognized",
            ),
        ] {
            let err = SwarmConfig::from_toml_str(raw).unwrap_err();
            assert!(err.contains(wanted), "{raw}: {err}");
        }
        // Accepted spellings and an integer where a number is wanted still load.
        let cfg = SwarmConfig::from_toml_str(
            "[protect]\nmode = \"Semantic\"\n[profile]\npublish_policy = \"stage_ref\"\n\
             landing_mode = \"train\"\n[broker]\nself_check = \"fast-only\"\n\
             [slots]\ndisk_floor_gb = 0\n",
        )
        .unwrap();
        assert_eq!(cfg.protect.mode, "Semantic");
        assert_eq!(cfg.slots.disk_floor_gb, 0.0);
    }

    #[test]
    fn a_layered_load_names_the_file_with_the_bad_value() {
        let dir = TempDir::new("mistyped");
        let base = dir.0.join("swarm.toml");
        let local = dir.0.join("local.toml");
        fs::write(&base, "[gate]\ntimeout_s = 600\n").unwrap();
        fs::write(&local, "[protect]\nmode = \"sematic\"\n").unwrap();
        let err = SwarmConfig::load_layered(Some(&base), Some(&local)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        let text = err.to_string();
        assert!(text.contains(&local.display().to_string()), "{text}");
        assert!(text.contains("[protect] mode"), "{text}");
        assert!(!text.contains("swarm.toml"), "{text}");

        fs::write(&local, "[gate]\ntimeout_s = 900\n").unwrap();
        let cfg = SwarmConfig::load_layered(Some(&base), Some(&local))
            .unwrap()
            .unwrap();
        assert_eq!(cfg.gate.timeout_s, 900);
    }

    #[test]
    fn removed_shard_queue_config_accepts_disabled_and_rejects_active() {
        for value in ["off", "false", ""] {
            let raw = format!("[profile]\nshard_queue = {value:?}\n");
            assert!(SwarmConfig::from_toml_str(&raw).is_ok(), "{value}");
        }
        for value in ["auto", "module", "on"] {
            let raw = format!("[profile]\nshard_queue = {value:?}\n");
            let err = SwarmConfig::from_toml_str(&raw).unwrap_err();
            assert!(
                err.contains("[profile] shard_queue") && err.contains("--gate-lanes"),
                "{err}"
            );
        }
    }

    #[test]
    fn unknown_keys_are_reported_but_still_load() {
        let doc =
            TomlDoc::parse("[gate]\ntimout_s = 900\nfull_cmd = \"true\"\n[hooks]\nanything = 1\n")
                .unwrap();
        assert_eq!(check_doc(&doc).unwrap(), ["[gate] timout_s"]);
        assert_eq!(SwarmConfig::from_toml_doc(&doc).gate.timeout_s, 300);
    }

    #[test]
    fn p2_parsers_config_preserves_pricing_precision_and_strings() {
        let raw = r#"[pricing."Model.2"]
input_per_m = 0.123456789
output_per_m = 4.5
[worker]
max_spawn = 0
preamble = "a\n\"b\\c"
[worker.env]
"some.key" = "a#b"
[slots]
disk_floor_gb = 12.34567
[calibration]
warm_cv = 0.123456
[sidecars."db.local"]
kind = "sqlite"
init_sql = 'path #1'
"#;
        let cfg = SwarmConfig::from_toml_str(raw).unwrap();
        let rendered = cfg.to_toml_string();
        assert!(rendered.contains(r#"[pricing."model.2"]"#));
        assert_eq!(SwarmConfig::from_toml_str(&rendered).unwrap(), cfg);
        let mut doc = TomlDoc::parse(raw).unwrap();
        cfg.apply_to_doc(&mut doc);
        assert_eq!(
            doc.sections()
                .iter()
                .filter(|s| s.name.starts_with("pricing."))
                .count(),
            1
        );
        assert!(SwarmConfig::from_toml_str("schema_version = 4294967296").is_err());
    }

    #[test]
    fn every_key_the_config_writes_is_known_and_valid() {
        let mut v03 = SwarmConfig::default();
        v03.profile.union_mode = Some("structural".to_owned());
        v03.profile.ssi = "escalate".to_owned();
        v03.profile.eager_workers = true;
        v03.profile.static_routing = true;
        v03.gate.reuse_landed_baseline = true;
        v03.protect.mutation_gate = "enforce".to_owned();
        v03.protect.mutation_budget = 12;
        v03.protect.mutation_min_kill = 90;
        for cfg in [
            SwarmConfig::default(),
            derive_from_calibration(None, &swift_xcode_input()),
            v03.clone(),
        ] {
            let rendered = cfg.to_toml_string();
            let doc = TomlDoc::parse(&rendered).unwrap();
            assert_eq!(check_doc(&doc), Ok(Vec::new()));
            assert_eq!(SwarmConfig::from_toml_str(&rendered).unwrap(), cfg);
        }
        for (raw, wanted) in [
            (
                "[profile]\nunion_mode = \"magic\"\n",
                "[profile] union_mode = \"magic\" is not recognized",
            ),
            (
                "[profile]\nssi = \"always\"\n",
                "[profile] ssi = \"always\" is not recognized",
            ),
            (
                "[profile]\neager_workers = \"yes\"\n",
                "[profile] eager_workers must be true or false",
            ),
            (
                "[profile]\nstatic_routing = 1\n",
                "[profile] static_routing must be true or false",
            ),
            (
                "[gate]\nreuse_landed_baseline = \"yes\"\n",
                "[gate] reuse_landed_baseline must be true or false",
            ),
            (
                "[protect]\nmutation_gate = \"strict\"\n",
                "[protect] mutation_gate = \"strict\" is not recognized",
            ),
            (
                "[protect]\nmutation_budget = \"8\"\n",
                "[protect] mutation_budget must be a non-negative integer",
            ),
            (
                "[protect]\nmutation_min_kill = 101\n",
                "[protect] mutation_min_kill = 101 is not recognized",
            ),
        ] {
            let err = SwarmConfig::from_toml_str(raw).unwrap_err();
            assert!(err.contains(wanted), "{raw}: {err}");
        }
    }
}
