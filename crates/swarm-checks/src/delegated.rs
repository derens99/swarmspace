//! Delegated affected-tests contract (Pillar 6.2).
//!
//! Enables language-agnostic gate delegation (e.g. `scripts/verify fast` /
//! `scripts/verify full` for Xcode, Bazel, Gradle, Cargo, or custom repos):
//! - Zero-dependency glob matcher (`glob_matches` supporting `*`, `**`, `?`).
//! - `DelegatedGateConfig` and `select_gate_command` with automatic gate-script
//!   self-guard (`always_full` auto-inclusion), empty-diff fallback, and
//!   `max_changed_files` cap.
//! - Standardized environment builder (`build_delegated_env`) with 32 KB
//!   `SWARM_CHANGED_FILES` cap + `SWARM_CHANGED_FILES_TRUNCATED=1` and full
//!   `SWARM_CHANGED_FILES_FILE` handoff.
//! - Dedicated exit code [`ESCALATE_FULL_EXIT_CODE`] (`86`) strictly distinct
//!   from broker SHED (`75`).
//! - `GateCache`-sound [`cone_fingerprint_for`] (sorted `changed_files` for
//!   `fast`, empty for `full` — intentionally omitting `base_sha`).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::io;
use std::path::Path;

/// Exit code emitted by a delegated `fast_cmd` script to signal
/// *"cannot safely narrow; escalate immediately to `full_cmd`"*.
///
/// Strictly distinct from `75` (`EX_TEMPFAIL`), which is reserved exclusively
/// for build-broker SHED backoff.
pub const ESCALATE_FULL_EXIT_CODE: i32 = 86;

/// Maximum byte length of the `SWARM_CHANGED_FILES` environment variable before
/// truncating on a line boundary and setting `SWARM_CHANGED_FILES_TRUNCATED=1`.
pub const MAX_CHANGED_FILES_ENV_BYTES: usize = 32 * 1024;

/// Default maximum number of changed files eligible for a narrowed `fast_cmd`.
pub const DEFAULT_MAX_CHANGED_FILES: usize = 40;

/// Built-in cross-ecosystem manifest/build-graph patterns that always force a
/// full gate run (using `**/` so nested iOS/SwiftPM packages and monorepo
/// manifests are matched too).
pub const DEFAULT_ALWAYS_FULL: &[&str] = &[
    "**/Package.swift",
    "**/Package.resolved",
    "**/*.xcodeproj/project.pbxproj",
    "**/*.xcworkspace/**",
    "**/*.xcconfig",
    "**/*.xctestplan",
    "**/.swift-format",
    "**/Info.plist",
    "**/*.entitlements",
    "Cargo.toml",
    "Cargo.lock",
    "rust-toolchain",
    "rust-toolchain.toml",
    ".cargo/**",
    "pyproject.toml",
    "package.json",
    "go.mod",
    "go.sum",
    "swarm.toml",
    "scripts/verify",
    "scripts/verify.*",
];

/// Gate verification tier communicated to delegated scripts via `SWARM_TIER`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DelegatedTier {
    Baseline,
    Fast,
    Full,
    Train,
}

impl DelegatedTier {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Baseline => "baseline",
            Self::Fast => "fast",
            Self::Full => "full",
            Self::Train => "train",
        }
    }
}

impl fmt::Display for DelegatedTier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Configuration for delegated fast/full gate selection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DelegatedGateConfig {
    pub full_cmd: String,
    pub fast_cmd: Option<String>,
    pub always_full: Vec<String>,
    pub max_changed_files: usize,
    pub pass_changed_on_stdin: bool,
}

impl DelegatedGateConfig {
    /// Construct a config with `full_cmd` and standard `DEFAULT_ALWAYS_FULL`
    /// triggers and `DEFAULT_MAX_CHANGED_FILES`.
    pub fn new(full_cmd: impl Into<String>) -> Self {
        Self {
            full_cmd: full_cmd.into(),
            fast_cmd: None,
            always_full: DEFAULT_ALWAYS_FULL
                .iter()
                .map(|s| (*s).to_owned())
                .collect(),
            max_changed_files: DEFAULT_MAX_CHANGED_FILES,
            pass_changed_on_stdin: false,
        }
    }

    pub fn with_fast_cmd(mut self, fast_cmd: impl Into<String>) -> Self {
        let cmd = fast_cmd.into();
        self.fast_cmd = (!cmd.trim().is_empty()).then_some(cmd);
        self
    }

    /// Collect repo-relative script paths referenced by `fast_cmd` and
    /// `full_cmd` so workers modifying the gate script itself always trigger
    /// `full_cmd`.
    pub fn auto_protected_scripts(&self) -> Vec<String> {
        let mut scripts = BTreeSet::new();
        if let Some(p) = extract_repo_script_path(&self.full_cmd) {
            scripts.insert(p);
        }
        if let Some(ref fast) = self.fast_cmd {
            if let Some(p) = extract_repo_script_path(fast) {
                scripts.insert(p);
            }
        }
        scripts.into_iter().collect()
    }
}

impl Default for DelegatedGateConfig {
    fn default() -> Self {
        Self::new(String::new())
    }
}

/// Result of [`select_gate_command`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectedGate {
    /// Shell command to execute.
    pub command: String,
    /// Effective tier after applying fallback/escalation rules.
    pub effective_tier: DelegatedTier,
    /// True if `Fast` was requested but forced to `full_cmd`.
    pub forced_full: bool,
    /// Human-readable explanation for logs and events.
    pub reason: String,
    /// The `always_full` pattern (or auto-protected script path) that triggered
    /// fallback, if any.
    pub matched_trigger: Option<String>,
    /// Whether the caller should pipe `changed_files` to the gate's stdin.
    pub pass_changed_on_stdin: bool,
}

/// Returns true when a `fast_cmd` exit code requests immediate escalation to
/// `full_cmd` (exit code `86`, distinct from broker SHED `75`).
pub fn is_escalation_exit_code(exit_code: Option<i32>) -> bool {
    exit_code == Some(ESCALATE_FULL_EXIT_CODE)
}

/// Select the command and effective tier for a gate run.
///
/// Automatically protects any repo-relative script invoked by `fast_cmd` or
/// `full_cmd` (e.g. `scripts/verify`) by adding it to the effective `always_full`
/// set so a worker editing the verification script cannot bypass `full_cmd`.
pub fn select_gate_command(
    cfg: &DelegatedGateConfig,
    tier: DelegatedTier,
    changed_files: &[String],
) -> SelectedGate {
    if tier != DelegatedTier::Fast {
        return SelectedGate {
            command: cfg.full_cmd.clone(),
            effective_tier: tier,
            forced_full: false,
            reason: format!("tier {} uses full_cmd", tier.as_str()),
            matched_trigger: None,
            pass_changed_on_stdin: cfg.pass_changed_on_stdin,
        };
    }

    let Some(fast_cmd) = cfg.fast_cmd.as_deref().filter(|s| !s.trim().is_empty()) else {
        return SelectedGate {
            command: cfg.full_cmd.clone(),
            effective_tier: DelegatedTier::Full,
            forced_full: true,
            reason: "no fast_cmd configured".to_owned(),
            matched_trigger: None,
            pass_changed_on_stdin: cfg.pass_changed_on_stdin,
        };
    };

    if changed_files.is_empty() {
        return SelectedGate {
            command: cfg.full_cmd.clone(),
            effective_tier: DelegatedTier::Full,
            forced_full: true,
            reason: "no changed files; forcing full_cmd".to_owned(),
            matched_trigger: None,
            pass_changed_on_stdin: cfg.pass_changed_on_stdin,
        };
    }

    if cfg.max_changed_files > 0 && changed_files.len() > cfg.max_changed_files {
        return SelectedGate {
            command: cfg.full_cmd.clone(),
            effective_tier: DelegatedTier::Full,
            forced_full: true,
            reason: format!(
                "{} changed files exceeds max_changed_files ({})",
                changed_files.len(),
                cfg.max_changed_files
            ),
            matched_trigger: None,
            pass_changed_on_stdin: cfg.pass_changed_on_stdin,
        };
    }

    // Build effective always_full triggers: configured patterns + auto-protected
    // gate script paths (self-guard).
    let auto_scripts = cfg.auto_protected_scripts();
    for file in changed_files {
        let norm_file = normalize_rel_path(file);
        for script in &auto_scripts {
            if glob_matches(script, norm_file) {
                return SelectedGate {
                    command: cfg.full_cmd.clone(),
                    effective_tier: DelegatedTier::Full,
                    forced_full: true,
                    reason: format!("gate script modified ({norm_file}); forcing full_cmd"),
                    matched_trigger: Some(script.clone()),
                    pass_changed_on_stdin: cfg.pass_changed_on_stdin,
                };
            }
        }
        for pattern in &cfg.always_full {
            if glob_matches(pattern, norm_file) {
                return SelectedGate {
                    command: cfg.full_cmd.clone(),
                    effective_tier: DelegatedTier::Full,
                    forced_full: true,
                    reason: format!(
                        "changed file '{norm_file}' matches always_full pattern '{pattern}'"
                    ),
                    matched_trigger: Some(pattern.clone()),
                    pass_changed_on_stdin: cfg.pass_changed_on_stdin,
                };
            }
        }
    }

    SelectedGate {
        command: fast_cmd.to_owned(),
        effective_tier: DelegatedTier::Fast,
        forced_full: false,
        reason: format!(
            "delegated fast_cmd for {} changed file(s)",
            changed_files.len()
        ),
        matched_trigger: None,
        pass_changed_on_stdin: cfg.pass_changed_on_stdin,
    }
}

/// Extract a leading repo-relative script path from a shell command string
/// (e.g. `scripts/verify fast`, `./scripts/verify.sh --fast`,
/// `sh scripts/verify fast`, `ENV=1 bash scripts/verify`).
pub fn extract_repo_script_path(cmd: &str) -> Option<String> {
    const SHELL_LAUNCHERS: &[&str] = &[
        "sh", "bash", "zsh", "dash", "env", "python", "python3", "ruby", "node", "perl", "exec",
    ];
    let mut tokens = cmd.split_whitespace().peekable();
    while let Some(tok) = tokens.next() {
        // Stop at shell combinators.
        if matches!(tok, "&&" | "||" | ";" | "|") {
            return None;
        }
        // Skip inline environment variable assignments (`FOO=bar`).
        if tok.contains('=') && !tok.starts_with('/') && !tok.starts_with("./") {
            continue;
        }
        let cleaned = tok.trim_matches(['"', '\'']);
        if SHELL_LAUNCHERS.contains(&cleaned) {
            // Skip short launcher flags such as `sh -e` or `bash -euo pipefail`.
            while let Some(next) = tokens.peek() {
                if next.starts_with('-') {
                    let flag = tokens.next().unwrap();
                    if flag == "-o" {
                        let _ = tokens.next();
                    }
                } else {
                    break;
                }
            }
            continue;
        }
        return normalize_candidate_script(cleaned);
    }
    None
}

fn normalize_candidate_script(token: &str) -> Option<String> {
    if token.is_empty() || token.starts_with('/') || token.starts_with('-') {
        return None;
    }
    // Must look like a repo-relative path (contains `/` or starts with `./`).
    if !token.contains('/') {
        return None;
    }
    let norm = normalize_rel_path(token);
    if norm.is_empty() || norm.split('/').any(|part| part == "..") {
        return None;
    }
    Some(norm.to_owned())
}

fn normalize_rel_path(path: &str) -> &str {
    let mut p = path.trim();
    while let Some(stripped) = p.strip_prefix("./") {
        p = stripped;
    }
    p
}

/// Inputs for [`build_delegated_env`].
#[derive(Clone, Debug)]
pub struct DelegatedEnvInputs<'a> {
    pub tier: DelegatedTier,
    pub base_sha: &'a str,
    pub candidate_sha: &'a str,
    pub changed_files: &'a [String],
    pub changed_files_file: Option<&'a Path>,
    pub test_manifest: Option<&'a Path>,
    pub result_bundle: Option<&'a Path>,
}

/// Build the standardized `SWARM_*` environment variables for a delegated gate
/// execution.
///
/// - Populates `SWARM_TIER`, `SWARM_BASE_SHA`, `SWARM_CANDIDATE_SHA`.
/// - Populates `SWARM_CHANGED_FILES` capped at [`MAX_CHANGED_FILES_ENV_BYTES`]
///   (32 KB) on a clean line boundary; when truncated, also sets
///   `SWARM_CHANGED_FILES_TRUNCATED=1`.
/// - Populates `SWARM_CHANGED_FILES_FILE`, `SWARM_TEST_MANIFEST`, and
///   `SWARM_RESULT_BUNDLE` when paths are provided.
pub fn build_delegated_env(inputs: &DelegatedEnvInputs<'_>) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    env.insert("SWARM_TIER".to_owned(), inputs.tier.as_str().to_owned());
    env.insert("SWARM_BASE_SHA".to_owned(), inputs.base_sha.to_owned());
    env.insert(
        "SWARM_CANDIDATE_SHA".to_owned(),
        inputs.candidate_sha.to_owned(),
    );

    let (changed_env, truncated) =
        format_changed_files_capped(inputs.changed_files, MAX_CHANGED_FILES_ENV_BYTES);
    env.insert("SWARM_CHANGED_FILES".to_owned(), changed_env);
    if truncated {
        env.insert("SWARM_CHANGED_FILES_TRUNCATED".to_owned(), "1".to_owned());
    }

    if let Some(path) = inputs.changed_files_file {
        env.insert(
            "SWARM_CHANGED_FILES_FILE".to_owned(),
            path.to_string_lossy().into_owned(),
        );
    }
    if let Some(path) = inputs.test_manifest {
        env.insert(
            "SWARM_TEST_MANIFEST".to_owned(),
            path.to_string_lossy().into_owned(),
        );
    }
    if let Some(path) = inputs.result_bundle {
        env.insert(
            "SWARM_RESULT_BUNDLE".to_owned(),
            path.to_string_lossy().into_owned(),
        );
    }

    env
}

/// Write the complete, untruncated newline-separated `changed_files` list to
/// `path` (for `SWARM_CHANGED_FILES_FILE`).
pub fn write_changed_files_file(path: &Path, changed_files: &[String]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let mut buf = String::new();
    for file in changed_files {
        buf.push_str(normalize_rel_path(file));
        buf.push('\n');
    }
    // The file may sit beside a test log in an agent directory, which a
    // worker can write: whatever is at the path is replaced, never followed.
    swarm_workspace::nofollow::write_no_follow(path, buf)
}

fn format_changed_files_capped(changed_files: &[String], max_bytes: usize) -> (String, bool) {
    let mut out = String::new();
    let mut truncated = false;
    for file in changed_files {
        let norm = normalize_rel_path(file);
        let needed = norm.len() + usize::from(!out.is_empty());
        if out.len() + needed > max_bytes {
            truncated = true;
            break;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(norm);
    }
    (out, truncated)
}

/// Compute the `GateCache` cone fingerprint for `(tier, changed_files)`.
///
/// Per cross-pillar resolution:
/// - For [`DelegatedTier::Fast`]: deduplicated, sorted repo-relative
///   `changed_files` joined by `"\n"` — **intentionally WITHOUT `base_sha`**
///   so identical trees tested with the same affected cone share cache verdicts
///   across moving bases and train isolation lookups.
/// - For [`DelegatedTier::Full`], [`DelegatedTier::Baseline`], and
///   [`DelegatedTier::Train`]: empty string `""`.
pub fn cone_fingerprint_for(tier: DelegatedTier, changed_files: &[String]) -> String {
    match tier {
        DelegatedTier::Fast => {
            let unique: BTreeSet<&str> = changed_files
                .iter()
                .map(|p| normalize_rel_path(p))
                .filter(|p| !p.is_empty())
                .collect();
            unique.into_iter().collect::<Vec<_>>().join("\n")
        }
        DelegatedTier::Baseline | DelegatedTier::Full | DelegatedTier::Train => String::new(),
    }
}

// ---------------------------------------------------------------------------
// Zero-dependency glob matcher (`*`, `**`, `?`)
// ---------------------------------------------------------------------------

/// Match `path` against `pattern` supporting:
/// - `*`: matches zero or more non-`/` characters within a single segment.
/// - `?`: matches any single non-`/` character.
/// - `**`: matches zero or more path segments (`**/a`, `a/**/b`, `**`), and at
///   a trailing `/**` matches one or more descendant segments (`dir/**`).
pub fn glob_matches(pattern: &str, path: &str) -> bool {
    let pat = normalize_rel_path(pattern);
    let path = normalize_rel_path(path);
    if pat.is_empty() {
        return path.is_empty();
    }
    if pat == "**" {
        return true;
    }

    let p_segs: Vec<&str> = pat.split('/').collect();
    let s_segs: Vec<&str> = path.split('/').collect();
    let p_len = p_segs.len();
    let s_len = s_segs.len();

    // dp[i][j] = whether p_segs[i..] matches s_segs[j..].
    let mut dp = vec![vec![false; s_len + 1]; p_len + 1];
    dp[p_len][s_len] = true;

    for i in (0..p_len).rev() {
        let is_globstar = p_segs[i] == "**";
        let is_trailing_globstar = is_globstar && i == p_len - 1 && p_len > 1;
        for j in (0..=s_len).rev() {
            dp[i][j] = if is_globstar {
                if is_trailing_globstar {
                    // Trailing `prefix/**` matches one or more segments beneath `prefix`.
                    j < s_len && (dp[i + 1][j + 1] || dp[i][j + 1])
                } else {
                    // Leading `**/...` or middle `.../**/...` matches 0 or more segments.
                    dp[i + 1][j] || (j < s_len && dp[i][j + 1])
                }
            } else if j < s_len && segment_matches(p_segs[i], s_segs[j]) {
                dp[i + 1][j + 1]
            } else {
                false
            };
        }
    }

    dp[0][0]
}

fn segment_matches(pat: &str, seg: &str) -> bool {
    let p: Vec<char> = pat.chars().collect();
    let s: Vec<char> = seg.chars().collect();
    let mut dp = vec![vec![false; s.len() + 1]; p.len() + 1];
    dp[p.len()][s.len()] = true;

    for i in (0..p.len()).rev() {
        for j in (0..=s.len()).rev() {
            dp[i][j] = match p[i] {
                '*' => dp[i + 1][j] || (j < s.len() && dp[i][j + 1]),
                '?' => j < s.len() && dp[i + 1][j + 1],
                c => j < s.len() && s[j] == c && dp[i + 1][j + 1],
            };
        }
    }

    dp[0][0]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    #[test]
    fn glob_matcher_handles_stars_globstars_and_question_marks() {
        assert!(glob_matches("Package.swift", "Package.swift"));
        assert!(glob_matches("Package.swift", "./Package.swift"));
        assert!(!glob_matches("Package.swift", "sub/Package.swift"));

        assert!(glob_matches(
            "*.xcodeproj/project.pbxproj",
            "SampleApp.xcodeproj/project.pbxproj"
        ));
        assert!(!glob_matches(
            "*.xcodeproj/project.pbxproj",
            "nested/SampleApp.xcodeproj/project.pbxproj"
        ));

        assert!(glob_matches(
            "*.xcworkspace/**",
            "SampleApp.xcworkspace/contents.xcworkspacedata"
        ));
        assert!(glob_matches(
            "*.xcworkspace/**",
            "SampleApp.xcworkspace/xcshareddata/IDEWorkspaceChecks.plist"
        ));
        assert!(!glob_matches("*.xcworkspace/**", "SampleApp.xcworkspace"));

        assert!(glob_matches("**/*.pbxproj", "project.pbxproj"));
        assert!(glob_matches(
            "**/*.pbxproj",
            "App.xcodeproj/project.pbxproj"
        ));
        assert!(glob_matches("a/**/b", "a/b"));
        assert!(glob_matches("a/**/b", "a/x/y/b"));
        assert!(!glob_matches("a/**/b", "a/x/y/c"));

        assert!(glob_matches("scripts/verify.*", "scripts/verify.sh"));
        assert!(!glob_matches("scripts/verify.*", "scripts/verify"));

        assert!(glob_matches("test_?.py", "test_1.py"));
        assert!(!glob_matches("test_?.py", "test_12.py"));
        assert!(glob_matches("**", "anything/at/all.swift"));
    }

    #[test]
    fn select_gate_command_enforces_self_guard_always_full_and_limits() {
        let mut cfg =
            DelegatedGateConfig::new("scripts/verify full").with_fast_cmd("./scripts/verify fast");
        cfg.max_changed_files = 3;

        // Normal fast run on Swift source files.
        let fast = select_gate_command(
            &cfg,
            DelegatedTier::Fast,
            &["Sources/Cap.swift".into(), "Tests/CapTests.swift".into()],
        );
        assert_eq!(fast.effective_tier, DelegatedTier::Fast);
        assert!(!fast.forced_full);
        assert_eq!(fast.command, "./scripts/verify fast");

        // Editing the gate script itself forces full_cmd even if always_full is cleared!
        let mut bare_cfg = DelegatedGateConfig {
            full_cmd: "bash scripts/custom-gate.sh full".into(),
            fast_cmd: Some("bash scripts/custom-gate.sh fast".into()),
            always_full: Vec::new(),
            max_changed_files: 40,
            pass_changed_on_stdin: false,
        };
        let self_guard = select_gate_command(
            &bare_cfg,
            DelegatedTier::Fast,
            &["scripts/custom-gate.sh".into()],
        );
        assert_eq!(self_guard.effective_tier, DelegatedTier::Full);
        assert!(self_guard.forced_full);
        assert_eq!(self_guard.command, "bash scripts/custom-gate.sh full");
        assert_eq!(
            self_guard.matched_trigger.as_deref(),
            Some("scripts/custom-gate.sh")
        );

        // Editing project.pbxproj (root or nested under ios/) matches always_full.
        let pbx = select_gate_command(
            &cfg,
            DelegatedTier::Fast,
            &["SampleApp.xcodeproj/project.pbxproj".into()],
        );
        assert_eq!(pbx.effective_tier, DelegatedTier::Full);
        assert!(pbx.forced_full);
        assert_eq!(
            pbx.matched_trigger.as_deref(),
            Some("**/*.xcodeproj/project.pbxproj")
        );

        let nested_pkg = select_gate_command(
            &cfg,
            DelegatedTier::Fast,
            &["ios/Packages/SampleApp/Package.swift".into()],
        );
        assert_eq!(nested_pkg.effective_tier, DelegatedTier::Full);
        assert!(nested_pkg.forced_full);
        assert_eq!(
            nested_pkg.matched_trigger.as_deref(),
            Some("**/Package.swift")
        );

        let nested_pbx = select_gate_command(
            &cfg,
            DelegatedTier::Fast,
            &["ios/SampleApp.xcodeproj/project.pbxproj".into()],
        );
        assert_eq!(nested_pbx.effective_tier, DelegatedTier::Full);
        assert!(nested_pbx.forced_full);

        let xctestplan = select_gate_command(
            &cfg,
            DelegatedTier::Fast,
            &["ios/SampleAppCloud.xctestplan".into()],
        );
        assert_eq!(xctestplan.effective_tier, DelegatedTier::Full);
        assert!(xctestplan.forced_full);

        // Empty changed_files forces full_cmd.
        let empty = select_gate_command(&cfg, DelegatedTier::Fast, &[]);
        assert!(empty.forced_full);
        assert_eq!(empty.command, "scripts/verify full");

        // Exceeding max_changed_files forces full_cmd.
        let too_many = select_gate_command(
            &cfg,
            DelegatedTier::Fast,
            &[
                "Sources/A.swift".into(),
                "Sources/B.swift".into(),
                "Sources/C.swift".into(),
                "Sources/D.swift".into(),
            ],
        );
        assert!(too_many.forced_full);
        assert_eq!(too_many.effective_tier, DelegatedTier::Full);

        // Baseline / Full / Train never downgrade to fast_cmd.
        bare_cfg.pass_changed_on_stdin = true;
        let baseline = select_gate_command(
            &bare_cfg,
            DelegatedTier::Baseline,
            &["Sources/A.swift".into()],
        );
        assert_eq!(baseline.effective_tier, DelegatedTier::Baseline);
        assert!(!baseline.forced_full);
        assert!(baseline.pass_changed_on_stdin);
    }

    #[test]
    fn escalation_exit_code_is_86_and_distinct_from_broker_shed_75() {
        assert_eq!(ESCALATE_FULL_EXIT_CODE, 86);
        assert!(is_escalation_exit_code(Some(86)));
        assert!(!is_escalation_exit_code(Some(75)));
        assert!(!is_escalation_exit_code(Some(0)));
        assert!(!is_escalation_exit_code(Some(1)));
        assert!(!is_escalation_exit_code(None));
    }

    #[test]
    fn build_delegated_env_populates_vars_and_caps_at_32kb() {
        let small = vec![
            "./Sources/A.swift".to_owned(),
            "Tests/ATests.swift".to_owned(),
        ];
        let env = build_delegated_env(&DelegatedEnvInputs {
            tier: DelegatedTier::Fast,
            base_sha: "base111",
            candidate_sha: "cand222",
            changed_files: &small,
            changed_files_file: Some(Path::new("/tmp/changed.txt")),
            test_manifest: Some(Path::new("/tmp/manifest.jsonl")),
            result_bundle: Some(Path::new("/tmp/run.xcresult")),
        });
        assert_eq!(env.get("SWARM_TIER").map(String::as_str), Some("fast"));
        assert_eq!(
            env.get("SWARM_BASE_SHA").map(String::as_str),
            Some("base111")
        );
        assert_eq!(
            env.get("SWARM_CANDIDATE_SHA").map(String::as_str),
            Some("cand222")
        );
        assert_eq!(
            env.get("SWARM_CHANGED_FILES").map(String::as_str),
            Some("Sources/A.swift\nTests/ATests.swift")
        );
        assert!(!env.contains_key("SWARM_CHANGED_FILES_TRUNCATED"));
        assert_eq!(
            env.get("SWARM_CHANGED_FILES_FILE").map(String::as_str),
            Some("/tmp/changed.txt")
        );
        assert_eq!(
            env.get("SWARM_TEST_MANIFEST").map(String::as_str),
            Some("/tmp/manifest.jsonl")
        );
        assert_eq!(
            env.get("SWARM_RESULT_BUNDLE").map(String::as_str),
            Some("/tmp/run.xcresult")
        );

        // Huge diff exceeding 32 KB sets SWARM_CHANGED_FILES_TRUNCATED=1 and
        // caps SWARM_CHANGED_FILES cleanly on a line boundary <= 32 KB.
        let huge: Vec<String> = (0..1000)
            .map(|i| format!("Sources/Features/Module{i:04}/VeryLongComponentName{i:04}.swift"))
            .collect();
        let big_env = build_delegated_env(&DelegatedEnvInputs {
            tier: DelegatedTier::Fast,
            base_sha: "base111",
            candidate_sha: "cand222",
            changed_files: &huge,
            changed_files_file: Some(Path::new("/tmp/all-changed.txt")),
            test_manifest: None,
            result_bundle: None,
        });
        let val = big_env.get("SWARM_CHANGED_FILES").unwrap();
        assert!(val.len() <= MAX_CHANGED_FILES_ENV_BYTES);
        assert_eq!(
            big_env
                .get("SWARM_CHANGED_FILES_TRUNCATED")
                .map(String::as_str),
            Some("1")
        );
        assert!(val.lines().all(|line| line.ends_with(".swift")));

        // Verify write_changed_files_file writes the complete untruncated list.
        static NONCE: AtomicU64 = AtomicU64::new(0);
        let tmp: PathBuf = std::env::temp_dir().join(format!(
            "swarm-delegated-changed-{}-{}.txt",
            std::process::id(),
            NONCE.fetch_add(1, Ordering::Relaxed)
        ));
        write_changed_files_file(&tmp, &huge).unwrap();
        let disk = fs::read_to_string(&tmp).unwrap();
        let _ = fs::remove_file(&tmp);
        assert_eq!(disk.lines().count(), 1000);
    }

    #[test]
    fn cone_fingerprint_is_sorted_changed_files_for_fast_and_empty_for_full() {
        let files = vec![
            "./Sources/Z.swift".to_owned(),
            "Sources/A.swift".to_owned(),
            "Sources/A.swift".to_owned(),
        ];
        assert_eq!(
            cone_fingerprint_for(DelegatedTier::Fast, &files),
            "Sources/A.swift\nSources/Z.swift"
        );
        assert_eq!(cone_fingerprint_for(DelegatedTier::Full, &files), "");
        assert_eq!(cone_fingerprint_for(DelegatedTier::Baseline, &files), "");
        assert_eq!(cone_fingerprint_for(DelegatedTier::Train, &files), "");
    }

    #[test]
    fn extract_repo_script_path_handles_launchers_and_ignores_plain_commands() {
        assert_eq!(
            extract_repo_script_path("scripts/verify fast").as_deref(),
            Some("scripts/verify")
        );
        assert_eq!(
            extract_repo_script_path("./scripts/verify.sh --fast").as_deref(),
            Some("scripts/verify.sh")
        );
        assert_eq!(
            extract_repo_script_path("FOO=1 sh -e ./tools/gate.sh fast").as_deref(),
            Some("tools/gate.sh")
        );
        assert_eq!(extract_repo_script_path("cargo test --all"), None);
        assert_eq!(extract_repo_script_path("/usr/local/bin/verify fast"), None);
    }
}
