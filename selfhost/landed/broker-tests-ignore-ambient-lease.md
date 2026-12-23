---
name: broker-tests-ignore-ambient-lease
accept: SWARM_HEAVY_TOKEN_HELD=1 SWARM_BUILD_PRIORITY=gate_full SWARM_WORKER_ID=gate SWARM_RUN_ID=outer cargo test --locked -p swarm-queue --lib broker:: 2>&1 | grep -q 'test result: ok. [1-9]'
---
Swarmspace's own test suite fails when it runs as the gate of a `swarm run` that uses the build broker, so Swarmspace cannot gate itself with the broker on. The gate starts the test command with `SWARM_HEAVY_TOKEN_HELD=1` and `SWARM_BROKER_SOCK` set (crates/swarm-queue/src/run/gate.rs). `run_heavy_command` in crates/swarm-queue/src/broker.rs reads `SWARM_HEAVY_TOKEN_HELD` from the process environment and, when it is `1`, runs the command without contacting the broker. The unit test `broker::tests::uds_shed_returns_exit_75_from_run_heavy_command` binds its own broker and expects exit 75, but under a brokered gate it gets 0:

```
thread 'broker::tests::uds_shed_returns_exit_75_from_run_heavy_command' panicked at crates/swarm-queue/src/broker.rs:2378:9:
assertion `left == right` failed
  left: 0
 right: 75
```

Reproduce with `SWARM_HEAVY_TOKEN_HELD=1 cargo test --locked -p swarm-queue --lib broker::`.

Fix it by making the ambient lease an input instead of a hidden read:

- Add a field to `HeavyCommandOptions` (for example `token_held: bool`) that says whether the caller already holds a broker token. `HeavyCommandOptions::default()` fills it from `SWARM_HEAVY_TOKEN_HELD` exactly as `run_heavy_command` reads it today, so the `swarm heavy` command line and the shims behave as before. `run_heavy_command` uses the field and no longer reads that variable itself.
- In the test module of broker.rs, every test that builds `HeavyCommandOptions` and means to talk to its own broker sets the field to `false` explicitly, and also sets `priority`, `worker`, `run_id` and `shims_dir` explicitly where it relies on them, so none of `SWARM_HEAVY_TOKEN_HELD`, `SWARM_BUILD_PRIORITY`, `SWARM_WORKER_ID`, `SWARM_RUN_ID` and `SWARM_SHIMS_DIR` in the ambient environment can change a test's outcome. Do not use `std::env::set_var` or `remove_var` in tests: tests run in parallel threads.
- Add a unit test whose name contains `token_held` showing both sides: with the field `true` the command runs without a broker (a socket path that does not exist, `auto_spawn: false`, exit status of the command returned), and with it `false` the same call fails to connect with an error.
- Update every other place that constructs `HeavyCommandOptions` (search the workspace) so it compiles and keeps today's behaviour.

Then check the whole broker test module both ways: `cargo test --locked -p swarm-queue --lib broker::` and the accept command, which sets the gate's variables.

Follow the conventions in the repository instructions file (zero external crates, errors name what was wrong). Do not run the whole test suite yourself: the merge queue runs it. Run `cargo fmt --all` and `cargo clippy --all-targets --locked -- -D warnings`, then `sh .swarm/accept`. Add one line under "Unreleased / Fixed" in CHANGELOG.md. Keep the change small and focused on this task; other agents are changing nearby files (CHANGELOG.md) at the same time, so do not reformat or reorder text you are not changing.
