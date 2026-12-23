---
name: versioned-agreements
depends_on: [task-mailboxes]
accept_first: true
accept: sh scripts/accept-rust-test.sh swarm-queue interface_agreements all_consumers_accept_same_version competing_changes_do_not_overwrite
---

Implement a versioned interface registry in
crates/swarm-queue/src/communication/agreement.rs. Extend journal events
and module exports. Store a stable name, owner task, consumer task IDs,
bounded field/type schema, base version and immutable revision history.
Support propose, inspect, accept, reject with reason and supersede. Only
the owner can revise a proposal. Require the exact version from every
affected consumer. Keep the previous agreed version available while a
change is pending. Invalidate stale acknowledgements on revision.

Route targeted notifications through the mailbox and replay the same
state after a restart. Handle competing revisions, duplicate approvals,
removed consumers, incompatible types, rejection, forged authority,
nonexistent tasks and malformed inputs. Do not equate agreement with
verified implementation or let an agent define an executable check.

Add tests in crates/swarm-queue/tests/interface_agreements.rs named
- `all_consumers_accept_same_version`
- `competing_changes_do_not_overwrite`

Read design 0002 in docs/design and follow AGENTS.md.
Use temporary SWARM_HOME. Leave the full suite to the queue.
Run `cargo fmt --all` immediately before `sh .swarm/accept`.
