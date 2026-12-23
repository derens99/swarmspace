---
name: effort-router-and-readiness
accept: cargo test --locked -p swarm-queue --lib effort:: 2>&1 | grep -q 'test result: ok. [1-9]'
---

Implement zero-token adaptive effort tiering and vague-goal readiness pre-flight
in a new module `crates/swarm-queue/src/effort.rs` and export `pub mod effort;`
in `crates/swarm-queue/src/lib.rs` (placed alphabetically between
`pub mod delegated;` and `pub mod events;`).

Requirements (std-only Rust 1.87, zero external crates):
1. Adaptive Effort Tiering:
   - `#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)] pub enum EffortTier { Low, Medium, High }` with `pub fn as_str(self) -> &'static str` (`"low"`, `"medium"`, `"high"`).
   - `#[derive(Clone, Debug, Default, PartialEq, Eq)] pub struct EffortInput { pub target_files: Vec<String>, pub coupling_score_pct: u8, pub hot_conflict_hits: u32, pub is_retry: bool, pub is_docs_or_config_only: bool, pub symbol_fan_in: usize }`
   - `#[derive(Clone, Debug, PartialEq, Eq)] pub struct EffortDecision { pub tier: EffortTier, pub score: u32, pub reasons: Vec<String> }`
   - Implement `pub fn recommend_effort(input: &EffortInput) -> EffortDecision`:
     - Purely deterministic scoring with clear human-readable `reasons`:
       - If `is_retry` -> strong boost toward `High` (at least `Medium`, and `High` if any coupling/conflict/multi-file signal is present).
       - If `is_docs_or_config_only && !is_retry && target_files.len() <= 2 && hot_conflict_hits == 0` -> `Low`.
       - High coupling (`coupling_score_pct >= 60`), hot conflict history (`hot_conflict_hits >= 2`), broad scope (`target_files.len() >= 4`), or high `symbol_fan_in >= 6` -> push toward `High`.
       - Otherwise `Medium`.
   - Implement `pub fn recommend_effort_for_task(target_files: &[String], coupling_score_pct: u8, memory_dir: Option<&Path>, is_retry: bool) -> EffortDecision` which classifies docs/config-only paths (`.md`, `.txt`, `.toml`, `.json`, `.yaml`, `.yml` outside `Cargo.toml`/`package.json`) and reads hot conflict counts from `crate::assist::MemorySummary::load`.
   - Implement `EffortDecision::to_json(&self) -> String` (using `crate::events::json_escape`).
2. Vague-Goal Readiness Pre-flight:
   - `#[derive(Clone, Debug, PartialEq, Eq)] pub struct GoalReadiness { pub ready: bool, pub ambiguity_score: u8, pub warnings: Vec<String>, pub suggestions: Vec<String> }`
   - Implement `pub fn assess_goal_readiness(goal: &str, has_final_check: bool, has_policy: bool, mentioned_files: &[String]) -> GoalReadiness`:
     - Flags overly open-ended / underspecified goals (e.g., short prompts dominated by vague verbs like `"optimize"`, `"refine"`, `"improve"`, `"clean up"`, `"refactor"`, `"fix bugs"`, `"polish"` with no concrete files, no code/flag/symbol tokens, and no `--final-check` or policy).
     - Concrete goals (mentioning specific files, flags, functions, endpoints, or paired with `--final-check` / policy) return `ready: true` with low `ambiguity_score`.
     - Provides concise, actionable `warnings` and `suggestions` (e.g., suggest adding `--final-check` or naming target files/acceptance criteria).
   - Implement `GoalReadiness::to_json(&self) -> String`.
3. Add thorough unit tests in `crates/swarm-queue/src/effort.rs` covering docs-only `Low`, normal `Medium`, coupled/conflict/broad/retry `High`, vague vs. concrete goals, and JSON serialization.

Do not modify or rename any existing tests. Do not run the full test suite;
run `cargo fmt --all`, `sh .swarm/check`, and `sh .swarm/accept` before `sh .swarm/land`.
