Make `swarm run` write `summary.json` in the run directory when it publishes
the branch, next to `results.tsv`. It holds one JSON object on one line with
these keys in this order: `branch` (string), `tip` (string), `landed`,
`submitted`, `conflicts`, `rejected`, `unioned`, `repaired` (integers) and
`wall_s` (number). Write it as `"key": value` pairs separated by `, `. Format
it by hand and escape `"` and `\` in strings. Add a test in
`crates/swarm-cli/tests/cli.rs`.

Run `cargo fmt --all`, then `cargo clippy --all-targets -- -D warnings` and
`cargo test --all`, and leave them passing. Add no dependencies. If you change
the command line, update the usage text in `crates/swarm-cli/src/main.rs` and
the README. Do not commit.
