Add `--timeout <seconds>` to `swarm run`, among the flags that come before the
task files. A runner process still running after that many seconds is killed.
Its task is recorded as `worker_failed` in `results.tsv`, with the reason in
its `worker-error.log`, and the other tasks continue. A missing or
non-numeric value is a usage error with exit status 2. Add a test in
`crates/swarm-cli/tests/cli.rs` using a task that sleeps.

Run `cargo fmt --all`, then `cargo clippy --all-targets -- -D warnings` and
`cargo test --all`, and leave them passing. Add no dependencies. If you change
the command line, update the usage text in `crates/swarm-cli/src/main.rs` and
the README. Do not commit.
