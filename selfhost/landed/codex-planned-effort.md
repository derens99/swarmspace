---
name: codex-planned-effort
accept_first: true
accept: out=$(cargo test --locked -p swarm-queue --lib run::tests::codex_initial_effort_uses_plan -- --exact 2>&1) && printf '%s\n' "$out" | grep -Fx 'test run::tests::codex_initial_effort_uses_plan ... ok' || { printf '%s\n' "$out"; exit 1; }; out=$(cargo test --locked -p swarm-queue --lib run::tests::codex_initial_effort_respects_overrides -- --exact 2>&1) && printf '%s\n' "$out" | grep -Fx 'test run::tests::codex_initial_effort_respects_overrides ... ok' || { printf '%s\n' "$out"; exit 1; }
---

Apply the planner's recommended effort on initial Codex exec dispatch.
Edit only crates/swarm-queue/src/run/mod.rs and crates/swarm-queue/src/dag.rs.
For a real codex executable (including absolute paths) running exec without
explicit effort, use plan::analyze_plan on the original user task paths once
for the run. Match by original task index. Inject -c model_reasoning_effort="tier"
before the trailing stdin dash. Use the same recommendation on resume if no
level exists and retain current retry escalation. Planning failure must be
nonfatal. Do not apply auto-selection to custom runners, spawned tasks or
explicit task runner overrides. Preserve explicit CLI config (including
--config=...), explicit effort: frontmatter (which should work even if the
default Codex runner lacks an effort argument) and existing Claude behavior.
Unit-test the dispatch helper for high and low tiers and explicit overrides.

Add these exact new test names, in their indicated modules:
- run::tests::codex_initial_effort_uses_plan
- run::tests::codex_initial_effort_respects_overrides

Only edit the files assigned above. Other workers own the other tasks and the
coordinator will update documentation. Use std only. No commits or subagents.
Run cargo fmt --all after editing. The coordinator will run the tests serially
so do not run Cargo tests or .swarm/accept yourself. Check your diff against
all requirements, including the new tests, before finishing.
