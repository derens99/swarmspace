---
name: worker-contracts
depends_on: [versioned-agreements, runner-message-delivery]
accept_first: true
accept: sh scripts/accept-rust-test.sh swarm-cli worker_contracts schema_changes_reach_all_consumers disagreement_survives_resume trusted_check_rejects_incompatible_patch
---

Add the contract worker commands from design 0002 to messages mode
through crates/swarm-queue/src/assist.rs, run/worker.rs and the
communication registry. Reuse contract.rs and the existing
--contract-first task where it supplies a common interface. Preserve
normal contract-first runs without collaboration. Prompt affected tasks
with the current version and pending action. Notify consumers and the
owner of rejection, revised fields or a late incompatible change.

Test a scripted login endpoint and its consumers agreeing on user_id,
a conflicting userId revision with a stale acceptance, and an interrupted
disagreement. Show that agreement alone cannot satisfy a trusted
acceptance or final check. Record unresolved required disagreements
for review and prevent automatic publication of such a run. Bound the
wait when a consumer has exited. Never reopen a landed task silently.

Add tests in crates/swarm-cli/tests/worker_contracts.rs named
- `schema_changes_reach_all_consumers`
- `disagreement_survives_resume`
- `trusted_check_rejects_incompatible_patch`

Follow AGENTS.md and design 0002 in docs/design, including its public
interface and documentation checklist.
Use temporary SWARM_HOME. Leave the full suite to the queue.
Run `cargo fmt --all` immediately before `sh .swarm/accept`.
