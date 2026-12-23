---
name: wire-loop-detector-land-failures
accept: cargo test --locked -p swarm-queue --lib run::scheduler::tests::land_loop_watchdog 2>&1 | grep -q 'test result: ok. [1-9]'
---

Wire `LoopDetector` from the `repair_digest` module into `.swarm/land` refusal handling in `crates/swarm-queue/src/run/scheduler.rs`.

Edit ONLY `crates/swarm-queue/src/run/scheduler.rs`. Read `crates/swarm-queue/src/repair_digest.rs` for `LoopDetector` and `extract_failure_digest`, and do not edit it. Use std-only Rust 1.87 with zero external crates.

Requirements:
1. Add `pub land_loops: std::collections::HashMap<usize, crate::repair_digest::LoopDetector>` to `LoopState` (initialized empty in `LoopState::new`).
2. Add a helper `fn record_land_rejection_loop(loops: &mut std::collections::HashMap<usize, crate::repair_digest::LoopDetector>, task: usize, reply: &str) -> bool`:
   - Return `false` immediately for non-failure/control replies: `"moved"`, `"done"`, `"empty"`, `"landed"`, `"error"`.
   - Build a normalized signature via `crate::repair_digest::extract_failure_digest(reply, 4, 512).render_repair_brief(512)` (falling back to `reply.trim()` if empty).
   - Call `loops.entry(task).or_insert_with(|| crate::repair_digest::LoopDetector::new(3)).record_failure("land", 1, &signature)`.
3. Wire this into `handle_land_request` in `crates/swarm-queue/src/run/scheduler.rs`:
   - On `Ok(Landing::Landed(_))` (when the worker wins the race and lands), clear its detector via `ls.land_loops.remove(&request.task)`.
   - On `Ok(Landing::Refused(mut reply))` and on the `SsiMode::Strict` refusal path, call `record_land_rejection_loop(&mut ls.land_loops, request.task, &reply)`. When it returns `true`, log a warning to stderr (`eprintln!("swarm: {worker_id}: identical land failure repeated; loop watchdog triggered")`) and append `"\n[loop watchdog] Identical failure repeated; change approach or stop rather than repeating the same edit."` to `reply` (preserving the first line of `reply` so `.swarm/land`'s response parsing stays unchanged).
4. Add unit tests in `crates/swarm-queue/src/run/scheduler.rs` (`mod tests`) named `land_loop_watchdog_*` covering:
   - control replies (`moved`, `done`, `empty`, `landed`, `error`) never trip the detector;
   - 1-2 identical failures or distinct failures do not trip;
   - 3 identical refusal payloads trip the detector;
   - removing the task entry resets tracking.

Do not modify or rename any existing tests. Do not run the full test suite;
run `cargo fmt --all`, `sh .swarm/check`, and `sh .swarm/accept` before `sh .swarm/land`.
