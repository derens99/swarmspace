---
name: remove-unused-snapshot-store-crate
accept: test ! -e crates/swarm-store && test "$(cat Cargo.lock AGENTS.md | grep -c 'swarm-store')" -eq 0 && cargo check --locked --all-targets -q
---
The workspace has a crate nothing uses. crates/swarm-store holds `SnapshotStore` and `GitSnapshotStore`, a version-0 snapshot store of about 360 lines. No other crate depends on it, `swarm run` never used it, and it starts Git with a bare `Command::new("git")`, which the repository's conventions forbid. Remove the crate.

First confirm it is unused: search `crates/` outside crates/swarm-store for `swarm_store`, `swarm-store`, `SnapshotStore` and `SnapshotId`, and look at the `[dependencies]` of every `crates/*/Cargo.toml`. If any crate depends on it or uses one of those names, stop, change nothing, and say what you found in your final message.

What to do:

1. Remove the directory with `git rm -r crates/swarm-store`. The workspace lists its members as `crates/*` in the root Cargo.toml, so that file needs no change.
2. Cargo.lock has a `[[package]]` entry named `swarm-store`. Remove that entry and the blank line that goes with it, by hand, and nothing else in the file. Then `cargo check --locked --all-targets` must pass: `--locked` fails if the lock file does not match the workspace.
3. Documentation. In AGENTS.md, delete the `crates/swarm-store` item from the layout list (it is two lines long). In docs/design/0001-shared-workspace.md there is a note that says `swarm-store` holds only a version-0 `GitSnapshotStore` that `swarm run` does not use: change it to say the crate was removed, keeping the rest of the note. Search README.md, CONTRIBUTING.md and the rest of docs/ for other mentions and fix any that describe the crate as present. Leave CHANGELOG.md entries under released versions alone.

Add one line directly under the `### Removed` heading of the Unreleased section in CHANGELOG.md.

Follow the conventions in the repository instructions file (zero external crates). Do not run the whole test suite yourself: the merge queue runs it. Run `cargo check --locked --all-targets`, then `cargo fmt --all --check` and `cargo clippy --all-targets --locked -- -D warnings`, then `sh .swarm/accept`. Keep the change small and focused on this task; other agents are changing CHANGELOG.md and AGENTS.md at the same time, so do not reformat or reorder text you are not changing.
