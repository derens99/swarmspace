---
name: goal-session-calibrated-runtime
accept: cargo test --locked -p swarm-queue --lib goal_session::tests::calibrated_run_options 2>&1 | grep -q 'test result: ok. [1-9]'
---

Wire calibrated `swarm.toml` runtime acceleration (warm slots, build broker,
gate cache, resource governor, disk floor, exclusive gate, max builds,
`preserve_tmpdir`, flake retries, and `swarm_config`) into policy-driven goal
sessions in `crates/swarm-queue/src/goal_session.rs`.

Edit ONLY `crates/swarm-queue/src/goal_session.rs`. Zero external crates.

Requirements:
1. Extract a pure helper function inside `crates/swarm-queue/src/goal_session.rs`:
   `fn apply_calibrated_config<'a>(mut opts: RunOptions<'a>, cfg: Option<SwarmConfig>, repo: &Path) -> RunOptions<'a>`
   (or equivalent clean helper called from `Session::run`) that populates `opts`
   from `cfg` when `swarm.toml` is present:
   - `gate_cache = true`
   - `use_slots = true`
   - `use_broker = true`
   - `use_governor = true`
   - `exclusive_gate = cfg.calibration.exclusive`
   - `max_builds = Some(cfg.profile.max_concurrent_builds)`
   - `disk_floor_gb = Some(cfg.slots.disk_floor_gb)`
   - `preserve_tmpdir = cfg.profile.preserve_tmpdir`
   - `assist = crate::assist::AssistSettings::from_config(repo, Some(&cfg)).options()`
     (preserving `check_cmd` and `flake_retries` from `swarm.toml` while
     keeping `notes = false` and `max_spawn = 0` so scoped goal policies cannot
     spawn unapproved tasks).
   - `swarm_config = Some(cfg)`
2. Preserve all existing goal-session safety invariants unconditionally:
   - Never set `publish_policy` (goal sessions always publish to their private
     review branch only).
   - Never set `fast_test`, `affected_tests`, `train`, `land`, or `batch`
     (goal sessions always run full gates and keep serial integration so
     component-level salvage and policy checks remain intact).
   - When `cfg` is `None`, leave `opts` with the exact same defaults as before
     (no slots, no broker, no gate cache).
3. Call this helper in `Session::run` when constructing `opts`.
4. Add unit tests under `#[cfg(test)] mod tests` in
   `crates/swarm-queue/src/goal_session.rs` named starting with
   `calibrated_run_options_` verifying:
   - With `cfg = None`, `use_slots`, `use_broker`, `use_governor`, `gate_cache`,
     `train`, `publish_policy`, and `fast_test` stay off/None.
   - With a calibrated `SwarmConfig`, `use_slots`, `use_broker`, `use_governor`,
     `gate_cache`, `exclusive_gate`, `max_builds`, `disk_floor_gb`,
     `preserve_tmpdir`, and `swarm_config` are applied, while `publish_policy`,
     `fast_test`, `affected_tests`, `train`, `land`, `batch`, and dynamic
     `max_spawn` remain disabled.

Do not modify or rename any existing tests. Do not run the full test suite;
run `cargo fmt --all`, `sh .swarm/check`, and `sh .swarm/accept` before `sh .swarm/land`.
