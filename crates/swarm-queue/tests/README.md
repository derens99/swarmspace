# swarm-queue integration tests

These tests spawn the real `swarm` run loop with real git. Some have wall-clock
bounds, so do not run two test suites at once on one machine. Set `SWARM_HOME`
to a temporary directory; never use the developer's real `~/.swarm`.

Several files are named after the development phase that added them. They are
kept as they are for now. **New tests should go in behaviour-named files**
(for example `publication.rs`), not in a phase-named one.

| File | Behaviour covered |
| --- | --- |
| `foundation.rs` | Core queue regressions: warm ignored caches survive worker sync, batch ordering of signature mutations, land timeouts, isolated object store, append-only union, causal trailers and O(1) blame bisection in batches. |
| `wave2_runtime.rs` | Task dependencies (start from landed work, blocked downstream tasks, cycles), per-worker ports and database, and `--max-cost-usd` limits. |
| `wave4_runtime.rs` | Gate cache sharing, `--sync-trunk` rebase and retest, saved run flags, killed workers, requested rescues, CAS replay. |
| `v02_integration.rs` | v0.2.0 features end to end: calibration into persistent warm slots, tiered fast/full trains and quarantine, `identity` test protection, `ff-clean` and stage-ref publishing onto a checked-out `main`, delegated fast command escalation, worker preamble and `allow_test_changes`. |
| `scale_modules.rs` | Library-level tests of the coordination modules: warm CoW checkpoints and Cargo path rebasing, gate pool lanes, hedge monitor. |
| `assist.rs` | Worker assists: check tier, flake reruns, acceptance checks (serial, batch, train, watermark replay), notes and run memory, `.swarm/spawn`, `.swarm/blocked-on`, preflight output location. |
| `integrity.rs` | `--protect` modes (semantic, strict) and coverage non-erosion. |
| `run_start_errors.rs` | Errors before any task starts name what was wrong: a runner that cannot be found or started, a test command failing on the starting commit, a repository with no commits, an unreadable configuration file. |
| `observability.rs` | Event stream and visualization output. |
| `tiered_publication.rs` | Interruption and error handling for tiered runs: only the verified prefix is published or staged. |
| `landing_races_and_evictions.rs` | What is recorded when landings interact: batch landings in the event log, `.swarm/land` after a landing outside the gate lanes, train riders that conflict with a co-rider that never lands, the two submissions of a hedged task, a failed rescue, and dependents of a task that full verification removed. |
