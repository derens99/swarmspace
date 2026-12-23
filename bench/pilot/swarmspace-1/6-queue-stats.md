Add two fields to the `# published` line that `swarm run` writes to
`results.tsv`, placed just before `landed_per_hour`: `agent_s_total=`, the sum
of `agent_s` over all task rows, and `queue_s_max=`, the largest `queue_s` of
any task row, both with three decimals. Add a test in
`crates/swarm-cli/tests/cli.rs`.

Run `cargo fmt --all`, then `cargo clippy --all-targets -- -D warnings` and
`cargo test --all`, and leave them passing. Add no dependencies. If you change
the command line, update the usage text in `crates/swarm-cli/src/main.rs` and
the README. Do not commit.
