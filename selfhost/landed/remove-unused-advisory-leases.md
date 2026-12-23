---
name: remove-unused-advisory-leases
accept: test "$(grep -rl 'LeaseTable' crates | wc -l)" -eq 0 && cargo test --locked -p swarm-coord 2>&1 | grep -q 'test result: ok. [1-9]' && ! grep -q 'advisory leases' AGENTS.md
allow_test_changes:
  - swarm_coord::tests::overlap_rules
  - swarm_coord::tests::disjoint_leases_are_clear
  - swarm_coord::tests::overlapping_lease_is_granted_but_contended
  - swarm_coord::tests::leases_expire_and_release
  - swarm_coord::tests::renewing_replaces_own_lease
  - swarm_coord::tests::contention_notifies_existing_holders_once_each
  - swarm_coord::tests::clear_grant_raises_no_notice
  - swarm_coord::tests::notices_are_taken_in_raised_order_and_cleared
  - swarm_coord::tests::renewals_and_expired_holders_do_not_pile_up_notices
  - swarm_coord::tests::release_all_drops_pending_notices
  - swarm_coord::tests::normalizes_paths_and_saturates_expiration
---
crates/swarm-coord/src/lib.rs still holds the advisory lease table: `Millis`, `AgentId`, `Lease`, `Notice`, `Grant`, `paths_overlap`, `LeaseTable` and their unit tests (everything in the file after the `pub use` lines). Its only caller was the `--radar` option, which has been removed. Nothing in the workspace uses it now. Remove it.

First confirm it is unused: search `crates/` for `LeaseTable`, `paths_overlap`, `AgentId`, `Notice`, `Grant` and `Millis` outside crates/swarm-coord/src/lib.rs. `ActiveLease` in crates/swarm-coord/src/broker_queue.rs and the slot leases in crates/swarm-workspace are different things with similar names: leave them alone. If you find a real caller of the lease table, stop, change nothing, and say what you found in your final message.

What to do:

1. Delete those items and their `tests` module from crates/swarm-coord/src/lib.rs, with any `use` lines that only they needed. Keep the `pub mod` and `pub use` lines for `broker_queue`, `cone` and `governor` exactly as they are. Rewrite the module comment at the top of the file so it describes what is left: the TicToc dependency-cone ledger, the build broker queue and the resource governor.
2. Documentation. In AGENTS.md, the `crates/swarm-coord` line of the layout list says "advisory leases, TicToc cone ledger, broker queue, governor": drop "advisory leases". In docs/status.md, the "Coordination" row of the "Areas" table says "advisory leases (no caller since `--radar` was removed), `ConeLedger` (TicToc), and the UDS priority build broker": drop the lease clause so it reads "`ConeLedger` (TicToc) and the UDS priority build broker". Search README.md and docs/ for other mentions of the advisory lease table and fix any that describe it as present; do not touch text about slot leases or build leases.

Add one line to the existing "Unreleased / Removed" list in CHANGELOG.md.

Follow the conventions in the repository instructions file (zero external crates). Do not run the whole test suite yourself: the merge queue runs it. Run `cargo test --locked -p swarm-coord`, then `cargo fmt --all` and `cargo clippy --all-targets --locked -- -D warnings`, then `sh .swarm/accept`. Keep the change small and focused on this task; other agents are changing CHANGELOG.md at the same time, so do not reformat or reorder text you are not changing.
