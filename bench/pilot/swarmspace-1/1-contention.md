In `crates/swarm-coord/src/lib.rs`, tell existing lease holders when someone
else takes an overlapping lease.

Add `pub struct Notice { pub path: String, pub by: AgentId }` and
`LeaseTable::take_notices(&mut self, agent: &AgentId) -> Vec<Notice>`. Every
time `acquire` returns `Grant::Contended`, each other agent in `others` gets
one notice, with the newly leased (normalized) path and the acquiring agent.
`take_notices` returns that agent's pending notices in the order they were
raised and clears them. `release_all` also drops the agent's pending notices.
Add unit tests.

Run `cargo fmt --all`, then `cargo clippy --all-targets -- -D warnings` and
`cargo test --all`, and leave them passing. Add no dependencies. If you change
the command line, update the usage text in `crates/swarm-cli/src/main.rs` and
the README. Do not commit.
