---
name: sync-docs-and-plugin-rules
depends_on: [wire-loop-detector-land-failures, wire-scope-drift-watchdog, wire-dynamic-effort-dispatch]
accept: grep -q 'swarm_init' plugins/antigravity/rules/AGENTS.md && grep -q 'swarm_verify' plugins/antigravity/rules/AGENTS.md && ! grep -q '15 public tools' CHANGELOG.md && grep -q 'Task frontmatter.*effort' README.md && grep -Eq 'LoopDetector|loop watchdog' docs/status.md && sh scripts/sync-plugin-skills.sh --check
---

Synchronize plugin rules, changelog, status docs, README, and plugin skills with the latest zero-token orchestration wiring.

Edit ONLY `plugins/antigravity/rules/AGENTS.md`, `CHANGELOG.md`, `docs/status.md`, `README.md`, and `plugins/claude-code/skills/swarmspace/SKILL.md` (then run `sh scripts/sync-plugin-skills.sh` to update the `antigravity` and `codex` skill copies).

Requirements:
1. `plugins/antigravity/rules/AGENTS.md`: add `swarm_init` and `swarm_verify` to the listed Swarmspace MCP tools so all 16 public tools are named.
2. `CHANGELOG.md`: fix the stale `Changed` bullet (`15 public tools` -> `16 public tools`, naming both `swarm_verify` and `swarm_init`), and note the new `effort:` task frontmatter key, automatic retry effort escalation, `.swarm/land` `LoopDetector` watchdog, and `check_scope_drift` submission wiring under `[Unreleased]`.
3. `docs/status.md`: update the top zero-token orchestration section to note that `LoopDetector` (`.swarm/land` repeated-failure watchdog), `check_scope_drift` (scoped submission ownership), and `effort:` frontmatter / retry effort escalation are now wired into `swarm-queue`, and note that the 869-test count under `Current test count` predates the 2026-12-16 zero-token wave (do NOT run the full test suite or invent a new total).
4. `README.md`: add `effort` to the `Task frontmatter` list (`name`, `depends_on`, `model`, `effort`, `runner`, `budget_usd`, `accept`, `allow_test_changes`) and briefly mention retry effort escalation and the `.swarm/land` loop watchdog.
5. `plugins/claude-code/skills/swarmspace/SKILL.md`: mention `effort` in the task frontmatter / task spec guidance, then run `sh scripts/sync-plugin-skills.sh` and verify `sh scripts/sync-plugin-skills.sh --check` exits 0.

Do not edit any Rust files or tests. Run `sh .swarm/accept` before `sh .swarm/land`.
