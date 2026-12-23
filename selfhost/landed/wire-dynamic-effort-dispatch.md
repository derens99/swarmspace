---
name: wire-dynamic-effort-dispatch
accept: cargo test --locked -p swarm-queue --lib effort_override 2>&1 | grep -q 'test result: ok. [1-9]'
---

Wire `effort:` task frontmatter and automatic retry effort escalation using the `effort` module into `crates/swarm-queue/src/dag.rs` and `crates/swarm-queue/src/run/mod.rs`.

Edit ONLY `crates/swarm-queue/src/dag.rs` and `crates/swarm-queue/src/run/mod.rs`. Read `crates/swarm-queue/src/effort.rs` for `EffortTier` and `recommend_effort_for_task`, and do not edit it. Use std-only Rust 1.87 with zero external crates.

Requirements:
1. In `crates/swarm-queue/src/dag.rs`:
   - Add `pub effort: Option<String>` to `TaskMeta` (defaults to `None`).
   - Add `"effort"` to `FRONTMATTER_KEYS` (updating the array length from 7 to 8).
   - Parse `"effort"` in `parse_block`, lowercasing and accepting `"low" | "medium" | "high" | "xhigh" | "max"` (ignoring invalid values, matching existing frontmatter conventions).
   - Add `pub fn apply_effort_override(runner: &mut Vec<String>, effort: &str)` and call it inside `apply_task_runner_override` whenever `meta.effort` is `Some(effort)` (and `meta.runner` is not set):
     - Update existing `--effort <val>` or `--effort=<val>` in place;
     - Or update existing Codex `model_reasoning_effort=...` arg in place (`model_reasoning_effort="<effort>"`);
     - Or if the runner invokes `claude` (matching the existing `file_name()` check), splice `["--effort", effort]` before a trailing `"-"` or at the end;
     - Leave arbitrary custom/scripted runners untouched.
   - Add `pub fn escalate_effort_on_retry(runner: &mut Vec<String>, recommended: crate::effort::EffortTier)` that inspects the runner's current effort (`--effort <v>`, `--effort=<v>`, or `model_reasoning_effort=<v>`) and ONLY upgrades it (never downgrades — e.g., `low` -> `medium`/`high`, `medium` -> `high`, leaving `high`/`xhigh`/`max` or unknown runners unchanged).
2. In `crates/swarm-queue/src/run/mod.rs`:
   - When building `task_runners` (around `apply_task_runner_override`), when `resume.is_some()` and a task has `meta.runner.is_none()` and `meta.effort.is_none()`, compute target files via `crate::plan::mentioned_tracked_files(&repo, task_body).unwrap_or_default()` (from `user_inputs[idx]`), call `crate::effort::recommend_effort_for_task(&files, 0, options.assist.memory_dir.as_deref(), true)`, and call `dag::escalate_effort_on_retry(&mut task_runners[idx], decision.tier)`.
3. Add unit tests in `crates/swarm-queue/src/dag.rs` (`mod tests`) containing `effort_override` in their names covering:
   - parsing `effort: low|medium|high` in task frontmatter (and ignoring invalid values, plus `unknown_frontmatter_keys` accepting `effort`);
   - `apply_task_runner_override` applying `effort` to Claude (`--effort`, `--effort=`, bare `claude`), Codex (`model_reasoning_effort="medium"`), and leaving custom runners untouched;
   - `escalate_effort_on_retry` upgrading `low -> high` and `medium -> high`, while never downgrading `high -> medium` or `max -> high`.

Do not modify or rename any existing tests. Do not run the full test suite;
run `cargo fmt --all`, `sh .swarm/check`, and `sh .swarm/accept` before `sh .swarm/land`.
