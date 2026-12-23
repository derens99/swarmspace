---
name: remove-uncalled-public-functions
accept: test "$(grep -rnE 'fn (coalescer_mut|is_paused|free_lanes|has_free_lane|seed_latest|with_max_retained|record_head|set_baseline_gate_s|expand_tilde)\(' crates | wc -l)" -eq 0 && cargo check --locked --all-targets -q
---
Nine public functions in the workspace have no caller: each name appears once in `crates/`, at its own definition. Clippy does not report an unused `pub` item, so they survived the removal of the options that used them. Remove them.

The functions:

- crates/swarm-queue/src/train.rs: `coalescer_mut` and `is_paused`. Keep `set_paused` and the `paused` field, which the train uses.
- crates/swarm-queue/src/gate_pool.rs: `with_max_retained`, `seed_latest`, `free_lanes` and `has_free_lane`. Keep the `max_retained` field and its default of 1.
- crates/swarm-workspace/src/slot.rs: `record_head`. Keep the function after it that records a promoted commit.
- crates/swarm-coord/src/governor.rs: `set_baseline_gate_s`. Keep the `baseline_gate_s` field of the configuration, which is read.
- crates/swarm-queue/src/config.rs: `expand_tilde`.

What to do:

1. For each name, search the whole repository first (`crates/`, `bench/`, `plugins/`, `scripts/`, `docs/`), not only the file. If a name has a caller, or is named in documentation as something a person can use, leave that function in place and list it in your final message; then the accept check will fail and that is the right outcome, so say so.
2. Delete each function with its doc comment. Do not delete anything else on purpose.
3. Run `cargo clippy --all-targets --locked -- -D warnings`. If a deletion leaves a private helper, a field or an import unused, delete that too and check again. If the chain goes further than three more items for one function, stop, restore that function, and report it.
4. Do not change any behaviour and do not add tests: nothing called these, so nothing changes.

Add one line to the existing `### Removed` list of the Unreleased section in CHANGELOG.md, directly under the heading, naming the nine functions. No other documentation changes.

Another agent is editing crates/swarm-queue/src/protect.rs in this batch; do not touch that file.

Follow the conventions in the repository instructions file (zero external crates). Do not run the whole test suite yourself: the merge queue runs it. Run `cargo check --locked --all-targets`, then `cargo fmt --all` and `cargo clippy --all-targets --locked -- -D warnings`, then `sh .swarm/accept`. Keep the change small and focused on this task; other agents are changing CHANGELOG.md at the same time, so do not reformat or reorder text you are not changing.
