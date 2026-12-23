---
name: wire-scope-drift-watchdog
accept: cargo test --locked -p swarm-queue --lib run::submission::tests::scope_drift 2>&1 | grep -q 'test result: ok. [1-9]'
---

Wire `check_scope_drift` and `ScopeDriftReport` from the `repair_digest` module into scoped submission ownership enforcement in `crates/swarm-queue/src/run/submission.rs`.

Edit ONLY `crates/swarm-queue/src/run/submission.rs`. Read `crates/swarm-queue/src/repair_digest.rs` for `check_scope_drift` and `ScopeDriftReport`, and do not edit it. Use std-only Rust 1.87 with zero external crates.

Requirements:
1. Add helper `pub(crate) fn detect_submission_scope_drift(owned: &[String], touched: &[String]) -> crate::repair_digest::ScopeDriftReport` delegating to `crate::repair_digest::check_scope_drift(owned, touched)`.
2. Update `prepare(...)` in `crates/swarm-queue/src/run/submission.rs` to classify the changed `files` using `detect_submission_scope_drift(owned, &touched)` instead of the ad-hoc `filter(|file| !owned.iter().any(|p| p == file))`:
   - Collect the touched paths from `files` into a `Vec<String>` and call `detect_submission_scope_drift(owned, &touched)`.
   - When `!drift.drifted`, return `commit` as before.
   - When `drift.drifted`, reset `drift.out_of_scope` paths from the shadow index, reject with the existing error message (`"agent-{} edited only another worker's files: {:?}"`) if the resulting tree matches `base` (no in-scope changes remain), and keep the existing stderr notice (`"swarm: agent-{} excluded edits owned by another task: {:?}"`) so all existing behavior and tests remain preserved.
3. Add a `#[cfg(test)] mod tests` block in `crates/swarm-queue/src/run/submission.rs` with unit tests prefixed `scope_drift_*` covering:
   - exact owned file matches (including `./`-prefixed touched paths);
   - directory prefix ownership (`src/`);
   - mixed in-scope and out-of-scope edits (`drifted == true`, correct partitioning);
   - empty touched list (`drifted == false`).

Do not modify or rename any existing tests. Do not run the full test suite;
run `cargo fmt --all`, `sh .swarm/check`, and `sh .swarm/accept` before `sh .swarm/land`.
