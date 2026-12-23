Add `swarm workspace list <root>`. It prints the names of the workspaces under
`<root>`, one per line, sorted, and exits 0. It prints nothing and exits 0 when
`<root>` does not exist. Implement it as `WorkspaceManager::list(&self) ->
io::Result<Vec<String>>` in `crates/swarm-workspace/src/lib.rs`, and add a
test in `crates/swarm-cli/tests/cli.rs`.

Run `cargo fmt --all`, then `cargo clippy --all-targets -- -D warnings` and
`cargo test --all`, and leave them passing. Add no dependencies. If you change
the command line, update the usage text in `crates/swarm-cli/src/main.rs` and
the README. Do not commit.
