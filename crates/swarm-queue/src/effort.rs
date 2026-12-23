//! Deterministic zero-token effort tiering and goal-readiness pre-flight.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::Path;

pub use swarm_core::effort::EffortTier;

/// Static and historical inputs used by [`recommend_effort`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EffortInput {
    pub target_files: Vec<String>,
    pub coupling_score_pct: u8,
    pub hot_conflict_hits: u32,
    pub is_retry: bool,
    pub is_docs_or_config_only: bool,
    pub symbol_fan_in: usize,
}

/// Effort tier recommendation with human-readable reasons.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EffortDecision {
    pub tier: EffortTier,
    pub score: u32,
    pub reasons: Vec<String>,
}

impl EffortDecision {
    /// Serialize the decision as compact JSON.
    pub fn to_json(&self) -> String {
        format!(
            "{{\"tier\":\"{}\",\"score\":{},\"reasons\":[{}]}}",
            self.tier.as_str(),
            self.score,
            self.reasons
                .iter()
                .map(|s| format!("\"{}\"", crate::json::json_escape(s)))
                .collect::<Vec<_>>()
                .join(",")
        )
    }
}

/// Deterministically choose `Low`, `Medium`, or `High` effort from static signals.
pub fn recommend_effort(input: &EffortInput) -> EffortDecision {
    let mut reasons = Vec::new();
    let mut score: u32 = 0;

    if input.is_retry {
        reasons.push("retry after failure needs higher reasoning effort".into());
        score += 4;
    }
    if input.coupling_score_pct >= 60 {
        reasons.push(format!(
            "high static coupling ({}%)",
            input.coupling_score_pct
        ));
        score += 3;
    }
    if input.hot_conflict_hits >= 2 {
        reasons.push(format!(
            "historical conflict hotspot ({} hits)",
            input.hot_conflict_hits
        ));
        score += 3;
    }
    if input.target_files.len() >= 4 {
        reasons.push(format!(
            "broad multi-file scope ({} files)",
            input.target_files.len()
        ));
        score += 3;
    }
    if input.symbol_fan_in >= 6 {
        reasons.push(format!("high symbol fan-in ({})", input.symbol_fan_in));
        score += 3;
    }

    let any_coupling_or_multi = input.coupling_score_pct > 0
        || input.hot_conflict_hits > 0
        || input.target_files.len() > 1
        || input.symbol_fan_in > 0;

    let tier = if input.is_retry {
        if score >= 7 || any_coupling_or_multi {
            EffortTier::High
        } else {
            EffortTier::Medium
        }
    } else if input.is_docs_or_config_only
        && !input.target_files.is_empty()
        && input.target_files.len() <= 2
        && input.hot_conflict_hits == 0
        && input.coupling_score_pct < 40
    {
        reasons.push("small docs/config-only scope".into());
        EffortTier::Low
    } else if score >= 3 {
        EffortTier::High
    } else {
        reasons.push("ordinary task scope".into());
        score = score.max(1);
        EffortTier::Medium
    };

    EffortDecision {
        tier,
        score,
        reasons,
    }
}

/// Classify a task's files (and optional repository run memory) into an effort tier.
pub fn recommend_effort_for_task(
    files: &[String],
    coupling_score_pct: u8,
    memory_dir: Option<&Path>,
    is_retry: bool,
) -> EffortDecision {
    let docs_only = !files.is_empty()
        && files.iter().all(|f| {
            let name = f.rsplit('/').next().unwrap_or(f);
            !matches!(
                name,
                "Cargo.toml" | "package.json" | "pyproject.toml" | "go.mod" | "Package.swift"
            ) && [".md", ".txt", ".toml", ".json", ".yaml", ".yml"]
                .iter()
                .any(|ext| name.ends_with(ext))
        });
    let hot_conflict_hits = memory_dir
        .map(|dir| {
            crate::assist::MemorySummary::load(dir)
                .conflict_files
                .iter()
                .filter(|(f, n)| *n >= 2 && files.contains(f))
                .map(|(_, n)| *n)
                .sum()
        })
        .unwrap_or(0);
    let mut decision = recommend_effort(&EffortInput {
        target_files: files.to_vec(),
        coupling_score_pct,
        hot_conflict_hits,
        is_retry,
        is_docs_or_config_only: docs_only,
        symbol_fan_in: 0,
    });
    if decision.tier < EffortTier::High {
        if let Some(dir) = memory_dir {
            if let Some(mod_key) = module_key_for_files(files) {
                let stats = brief_calibration_stats(dir, &mod_key);
                if stats.attempts >= 2 && stats.first_pass_ok * 2 < stats.attempts {
                    decision.score += 3;
                    decision.tier = EffortTier::High;
                    decision.reasons.push(format!(
                        "module `{mod_key}` historical brief calibration ({}/{} first-pass)",
                        stats.first_pass_ok, stats.attempts
                    ));
                }
            }
        }
    }
    decision
}

/// Summary of historical brief calibration observations for one module key.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BriefCalibrationStats {
    pub attempts: u32,
    pub first_pass_ok: u32,
    pub repaired: u32,
}

/// Derive a stable module key from target file paths for brief calibration.
pub fn module_key_for_files(files: &[String]) -> Option<String> {
    let first = files.first()?;
    let parts: Vec<&str> = first.split('/').collect();
    if parts.len() >= 3
        && matches!(
            parts[0],
            "crates" | "packages" | "apps" | "libs" | "Sources"
        )
    {
        Some(format!("{}/{}", parts[0], parts[1]))
    } else if parts.len() >= 2 {
        Some(parts[0].to_owned())
    } else {
        Some(first.clone())
    }
}

/// Append one brief & effort outcome observation to `<memory_dir>/brief_calibration.tsv`.
pub fn record_brief_calibration(
    memory_dir: &Path,
    module_key: &str,
    tier: EffortTier,
    context_bytes: usize,
    first_pass_ok: bool,
    repaired: bool,
) -> io::Result<()> {
    if module_key.trim().is_empty() {
        return Ok(());
    }
    fs::create_dir_all(memory_dir)?;
    let path = memory_dir.join("brief_calibration.tsv");
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    let clean_mod = module_key.replace(['\t', '\n', '\r'], " ");
    writeln!(
        file,
        "{}\t{}\t{}\t{}\t{}",
        clean_mod,
        tier.as_str(),
        context_bytes,
        u8::from(first_pass_ok),
        u8::from(repaired)
    )
}

/// Read historical brief calibration statistics for `module_key`.
pub fn brief_calibration_stats(memory_dir: &Path, module_key: &str) -> BriefCalibrationStats {
    let Ok(text) = fs::read_to_string(memory_dir.join("brief_calibration.tsv")) else {
        return BriefCalibrationStats::default();
    };
    let mut stats = BriefCalibrationStats::default();
    for line in text.lines() {
        let mut parts = line.split('\t');
        let (Some(m), Some(_tier), Some(_bytes), Some(first), Some(rep)) = (
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
        ) else {
            continue;
        };
        if m == module_key {
            stats.attempts += 1;
            if first.trim() == "1" {
                stats.first_pass_ok += 1;
            }
            if rep.trim() == "1" {
                stats.repaired += 1;
            }
        }
    }
    stats
}

/// Infer the model flag value from a runner argv if present.
pub fn infer_model_from_runner(runner: &[String]) -> Option<String> {
    let mut iter = runner.iter();
    while let Some(arg) = iter.next() {
        if arg == "--model" || arg == "-m" {
            if let Some(v) = iter.next() {
                return Some(v.clone());
            }
        } else if let Some(v) = arg.strip_prefix("--model=") {
            return Some(v.to_owned());
        } else if let Some(v) = arg.strip_prefix("model=") {
            return Some(v.trim_matches('"').to_owned());
        }
    }
    None
}

/// Infer an explicit effort tier from a runner argv if present.
pub fn infer_effort_from_runner(runner: &[String]) -> Option<EffortTier> {
    let parse = |s: &str| match s.trim_matches('"').to_ascii_lowercase().as_str() {
        "low" => Some(EffortTier::Low),
        "medium" => Some(EffortTier::Medium),
        "high" | "xhigh" | "max" => Some(EffortTier::High),
        _ => None,
    };
    let mut iter = runner.iter();
    while let Some(arg) = iter.next() {
        if arg == "--effort" {
            if let Some(v) = iter.next() {
                return parse(v);
            }
        } else if let Some(v) = arg.strip_prefix("--effort=") {
            return parse(v);
        } else if let Some(v) = arg.strip_prefix("model_reasoning_effort=") {
            return parse(v);
        } else if let Some(v) = arg.strip_prefix("--config=model_reasoning_effort=") {
            return parse(v);
        }
    }
    None
}

pub(crate) fn needs_planned_effort(runner: &[String]) -> bool {
    if crate::dag::needs_codex_effort(runner) {
        return true;
    }
    runner.first().is_some_and(|program| {
        Path::new(program)
            .file_name()
            .is_some_and(|name| name == "claude")
    }) && runner
        .iter()
        .take_while(|arg| *arg != "--")
        .any(|arg| arg == "-p" || arg == "--print")
        && !runner
            .iter()
            .any(|arg| arg == "--effort" || arg.starts_with("--effort="))
}

/// Apply a tier only to direct headless Claude or Codex commands without overrides.
pub fn apply_effort_to_runner_argv(runner: &mut Vec<String>, tier: EffortTier) -> bool {
    if !needs_planned_effort(runner) {
        return false;
    }
    if crate::dag::needs_codex_effort(runner) {
        return crate::dag::apply_planned_codex_effort(runner, tier.as_str());
    }
    runner.splice(1..1, ["--effort".to_owned(), tier.as_str().to_owned()]);
    true
}

#[test]
fn p2_features_effort_preserves_overrides_and_custom_runners() {
    for args in [
        &["wrapper", "claude", "-p"][..],
        &["claude", "-p", "--effort=future"],
        &["claude", "--", "-p"],
        &["codex", "exec", "-cmodel_reasoning_effort=low"],
    ] {
        let mut argv = args.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let original = argv.clone();
        assert!(!apply_effort_to_runner_argv(&mut argv, EffortTier::High));
        assert_eq!(argv, original);
    }
    for args in [["/bin/claude", "-p", "-"], ["codex", "exec", "-"]] {
        let mut argv = args.map(str::to_owned).to_vec();
        assert!(apply_effort_to_runner_argv(&mut argv, EffortTier::Low));
        assert_eq!(infer_effort_from_runner(&argv), Some(EffortTier::Low));
        assert_eq!(argv.last().unwrap(), "-");
        assert!(!apply_effort_to_runner_argv(&mut argv, EffortTier::High));
    }
}

/// Result of checking whether a goal prompt is specific enough to verify cleanly.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GoalReadiness {
    pub ready: bool,
    pub ambiguity_score: u8,
    pub warnings: Vec<String>,
    pub suggestions: Vec<String>,
}

impl GoalReadiness {
    /// Serialize the readiness assessment as compact JSON.
    pub fn to_json(&self) -> String {
        let arr = |v: &[String]| {
            v.iter()
                .map(|s| format!("\"{}\"", crate::json::json_escape(s)))
                .collect::<Vec<_>>()
                .join(",")
        };
        format!(
            "{{\"ready\":{},\"ambiguity_score\":{},\"warnings\":[{}],\"suggestions\":[{}]}}",
            self.ready,
            self.ambiguity_score,
            arr(&self.warnings),
            arr(&self.suggestions)
        )
    }
}

const CONCRETE_EXTENSIONS: &[&str] = &[
    ".rs", ".py", ".ts", ".tsx", ".js", ".jsx", ".go", ".swift", ".c", ".h", ".cpp", ".java",
    ".rb", ".sh", ".md", ".toml", ".json", ".yaml", ".yml", ".sql", ".css", ".html",
];

const VAGUE_VERBS: &[&str] = &[
    "optimize", "refine", "improve", "clean", "cleanup", "refactor", "polish", "enhance",
    "perfect", "fix", "better", "faster", "bugs",
];

const STOP_AND_GENERIC_WORDS: &[&str] = &[
    "a",
    "an",
    "and",
    "all",
    "app",
    "architecture",
    "code",
    "codebase",
    "everything",
    "for",
    "in",
    "it",
    "make",
    "my",
    "of",
    "on",
    "project",
    "repo",
    "repository",
    "some",
    "stuff",
    "the",
    "things",
    "this",
    "to",
    "up",
    "with",
];

fn has_code_identifier(word: &str) -> bool {
    let trimmed = word.trim_matches(|c: char| !c.is_alphanumeric() && c != '_');
    if trimmed.len() < 3 {
        return false;
    }
    let has_snake = trimmed.contains('_') && trimmed.chars().any(|c| c.is_ascii_alphabetic());
    let has_camel = trimmed.chars().next().is_some_and(|c| c.is_lowercase())
        && trimmed.chars().any(|c| c.is_uppercase());
    has_snake || has_camel
}

/// Assess whether `goal` has concrete targets/checks or is overly vague.
pub fn assess_goal_readiness(
    goal: &str,
    has_final_check: bool,
    has_policy: bool,
    files: &[String],
) -> GoalReadiness {
    let trimmed = goal.trim();
    if trimmed.is_empty() {
        return GoalReadiness {
            ready: false,
            ambiguity_score: 100,
            warnings: vec!["Goal is empty.".into()],
            suggestions: vec![
                "Describe a concrete change, name target files, or supply --final-check.".into(),
            ],
        };
    }

    let has_explicit_cue = !files.is_empty()
        || has_final_check
        || has_policy
        || trimmed.contains('/')
        || trimmed.contains("--")
        || trimmed.contains("::")
        || trimmed.contains('`')
        || CONCRETE_EXTENSIONS.iter().any(|ext| trimmed.contains(ext))
        || trimmed.split_whitespace().any(has_code_identifier);

    let words: Vec<String> = trimmed
        .split_whitespace()
        .map(|w| {
            w.trim_matches(|c: char| !c.is_alphanumeric() && c != '_' && c != '-')
                .to_ascii_lowercase()
        })
        .filter(|w| !w.is_empty())
        .collect();

    let vague_count = words
        .iter()
        .filter(|w| VAGUE_VERBS.contains(&w.as_str()))
        .count();
    let concrete_domain_words = words
        .iter()
        .filter(|w| {
            !VAGUE_VERBS.contains(&w.as_str()) && !STOP_AND_GENERIC_WORDS.contains(&w.as_str())
        })
        .count();

    let (ready, ambiguity_score) = if has_explicit_cue {
        (true, 10)
    } else if words.len() >= 5 && concrete_domain_words >= 3 && vague_count <= 1 {
        (true, 25)
    } else if vague_count > 0 && concrete_domain_words <= 1 {
        (false, 85)
    } else if words.len() < 4 {
        (false, 75)
    } else if vague_count >= 2 && concrete_domain_words <= 2 {
        (false, 80)
    } else {
        (true, 35)
    };

    if ready {
        GoalReadiness {
            ready: true,
            ambiguity_score,
            warnings: Vec::new(),
            suggestions: Vec::new(),
        }
    } else {
        GoalReadiness {
            ready: false,
            ambiguity_score,
            warnings: vec!["Goal is open-ended and lacks concrete targets or verification.".into()],
            suggestions: vec![
                "Name target files, symbols, or concrete acceptance criteria, or add --final-check."
                    .into(),
            ],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effort_tiers_classify_low_medium_high() {
        let low = recommend_effort(&EffortInput {
            target_files: vec!["README.md".into()],
            is_docs_or_config_only: true,
            ..Default::default()
        });
        assert_eq!(low.tier, EffortTier::Low);

        let med = recommend_effort(&EffortInput {
            target_files: vec!["src/lib.rs".into()],
            ..Default::default()
        });
        assert_eq!(med.tier, EffortTier::Medium);
        assert!(med.to_json().contains("\"tier\":\"medium\""));

        let empty = recommend_effort_for_task(&[], 0, None, false);
        assert_eq!(
            empty.tier,
            EffortTier::Medium,
            "empty target_files must not be misclassified as docs-only Low"
        );

        let retry_single = recommend_effort_for_task(&["src/lib.rs".into()], 0, None, true);
        assert_eq!(retry_single.tier, EffortTier::Medium);

        let high = recommend_effort(&EffortInput {
            target_files: vec!["src/lib.rs".into()],
            coupling_score_pct: 65,
            is_retry: true,
            ..Default::default()
        });
        assert_eq!(high.tier, EffortTier::High);
    }

    #[test]
    fn goal_readiness_flags_vague_and_allows_concrete() {
        for vague_prompt in [
            "",
            "optimize",
            "optimize the codebase",
            "refine the codebase",
            "improve things",
            "clean up",
        ] {
            let r = assess_goal_readiness(vague_prompt, false, false, &[]);
            assert!(!r.ready, "expected vague for {vague_prompt:?}");
            assert!(!r.warnings.is_empty());
        }
        assert!(assess_goal_readiness("optimize", false, false, &[])
            .to_json()
            .contains("\"ready\":false"));

        for concrete_prompt in [
            "Add --json flag to src/main.rs",
            "Add CSV export and document it",
            "Fix login timeout in auth module and add unit tests",
            "Update `ContextPack` in context_pack.rs",
        ] {
            let r = assess_goal_readiness(concrete_prompt, false, false, &[]);
            assert!(r.ready, "expected ready for {concrete_prompt:?}: {r:?}");
            assert!(r.warnings.is_empty());
        }

        // Adding --final-check makes even a short goal verifiable.
        assert!(assess_goal_readiness("optimize", true, false, &[]).ready);
    }

    #[test]
    fn brief_calibration_escalates_effort_and_budget_scales_with_model() {
        let mem = std::env::temp_dir().join(format!("swarm-effort-cal-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&mem);
        std::fs::create_dir_all(&mem).unwrap();

        for _ in 0..3 {
            record_brief_calibration(
                &mem,
                "crates/billing",
                EffortTier::Medium,
                4096,
                false,
                true,
            )
            .unwrap();
        }
        let stats = brief_calibration_stats(&mem, "crates/billing");
        assert_eq!(stats.attempts, 3);
        assert_eq!(stats.first_pass_ok, 0);

        let rec =
            recommend_effort_for_task(&["crates/billing/src/lib.rs".into()], 0, Some(&mem), false);
        assert_eq!(
            rec.tier,
            EffortTier::High,
            "low empirical pass rate should escalate tier"
        );
        let low_ctx = crate::context_pack::ContextPackOptions::for_effort_and_model(
            EffortTier::Low,
            Some("haiku"),
        );
        let high_ctx = crate::context_pack::ContextPackOptions::for_effort_and_model(
            EffortTier::High,
            Some("opus"),
        );
        assert!(high_ctx.max_bytes > low_ctx.max_bytes);
        let _ = std::fs::remove_dir_all(&mem);
    }
}
