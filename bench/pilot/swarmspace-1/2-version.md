Make `swarm --version` and `swarm -V` print `swarm <version>`, using the
package version from Cargo, and exit with status 0. Add a test in
`crates/swarm-cli/tests/cli.rs`.

Run `cargo fmt --all`, then `cargo clippy --all-targets -- -D warnings` and
`cargo test --all`, and leave them passing. Add no dependencies. If you change
the command line, update the usage text in `crates/swarm-cli/src/main.rs` and
the README. Do not commit.
