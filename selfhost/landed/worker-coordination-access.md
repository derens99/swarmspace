---
name: worker-coordination-access
accept_first: true
accept: sh scripts/accept-rust-test.sh swarm-queue coordination_access enabled_helpers_are_usable disabled_helpers_are_absent
---

Make the existing note, notes, blocked-on and spawn helpers usable in
ordinary local runs. Inspect crates/swarm-queue/src/runner.rs,
crates/swarm-queue/src/assist.rs, run/worker.rs and sandbox.rs. The default Claude allowlist currently
omits the last two. Preserve explicit custom runners and avoid broad
shell permissions. Grant only necessary per-worker paths for Codex
workspace-write or provide a request path inside the worker tree.
Do not grant write access to the whole run directory or peer workspaces.

Exercise the constructed commands with local stand-ins and check the
allowed paths. Demonstrate a worker posting a note, a second reading
it, a follow-up consuming the only spawn slot and a valid blocked-on
restart. Cover zero budget, disabled notes and batch restrictions.
Distinguish simulated permission checks from provider smoke tests.
Keep repository defaults unchanged. Document runner requirements.

Add tests in crates/swarm-queue/tests/coordination_access.rs named
- `enabled_helpers_are_usable`
- `disabled_helpers_are_absent`

Follow AGENTS.md and design 0002 in docs/design, including its public
interface and documentation checklist.
Use temporary SWARM_HOME. Leave the full suite to the queue.
Run `cargo fmt --all` immediately before `sh .swarm/accept`.
