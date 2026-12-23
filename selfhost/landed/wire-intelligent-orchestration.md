---
name: wire-intelligent-orchestration
depends_on: [init-repo-autodetect, context-pack-repomap, effort-router-and-readiness, repair-digest-and-scope-watchdog]
accept: cargo test --locked -p swarm-cli --test init_and_readiness 2>&1 | grep -q 'test result: ok. [1-9]'
---

Wire the four Wave-1 deterministic intelligence modules (`init`, `context_pack`,
`effort`, `repair_digest`) into `swarm-cli`, `swarm-queue`, and docs:

1. `swarm init` CLI command (`crates/swarm-cli/src/main.rs`):
   - Add `swarm init [<repo>] [--calibrate] [--json]` to `USAGE`, help dispatch, and command routing.
   - Calls `swarm_queue::init::detect_repo_init(&repo)`.
   - Prints `plan.to_json()` when `--json` is passed, else `plan.render_summary()`.
   - When `--calibrate` is passed: if `plan.full_test_cmd` is `Some(cmd)`, invoke `swarm_queue::calibrate::calibrate_repo` with `CalibrateOptions::new(&repo, cmd)` (setting `fast_cmd` if detected); if `None`, return a clear user-facing error naming the missing test command.
2. Readiness check & smart default routing in `swarm goal` (`crates/swarm-cli/src/main.rs`):
   - Before invoking a planner or worker in `swarm goal`, call `swarm_queue::effort::assess_goal_readiness` and if `!readiness.ready`, print concise readiness warnings and suggestions to stderr (non-blocking).
   - Add `--no-auto-route` flag to `swarm goal` (keeping `--auto-route` accepted for compatibility). When `--no-auto-route` is NOT passed and the goal names multiple tracked files (and `max_tasks > 1`), enable zero-token `auto_route` automatically by default.
3. Worker prompt context pack (`crates/swarm-queue/src/assist.rs` and `crates/swarm-queue/src/run/worker.rs`):
   - Add `pub context_pack: Option<&'a str>` to `PromptContext<'a>` (defaulting cleanly in existing call sites) and append it inside `render_prompt_section` when `Some(block)` and non-empty.
   - In `crates/swarm-queue/src/run/worker.rs`, when building a worker prompt for a task that mentions tracked target files, build a `ContextPack` with `context_pack::build_context_pack` and pass its rendered block (capped at 4096 bytes) via `PromptContext.context_pack`.
4. Surgical failure digest on repair/rescue (`crates/swarm-queue/src/run/worker.rs` or `crates/swarm-queue/src/run/gate.rs` where failure excerpts are formatted for retries):
   - Use `repair_digest::extract_failure_digest` + `render_repair_brief(3072)` when formatting failure logs for repair prompts so workers receive concise structured diagnostics instead of raw logs.
5. Documentation & skills:
   - Document `swarm init` and default auto-routing in `README.md` and `plugins/claude-code/skills/swarmspace/SKILL.md`, then run `sh scripts/sync-plugin-skills.sh` so all plugin skill copies stay in sync.
6. Integration tests:
   - Create `crates/swarm-cli/tests/init_and_readiness.rs` testing `swarm init --help`, `swarm init <temp-cargo-repo> --json` (asserting valid JSON with `"ecosystem":"cargo"`), and `swarm goal "optimize" <temp-repo>` readiness warning output on stderr (setting `SWARM_HOME` to a temp dir).

Do not modify or rename any existing tests. Do not run the full test suite;
run `cargo fmt --all`, `sh .swarm/check`, and `sh .swarm/accept` before `sh .swarm/land`.
