---
name: swarm-blocks-conversations
depends_on: [collaboration-status]
accept_first: true
accept: sh scripts/accept-rust-test.sh swarm-queue collaboration_dashboard live_and_saved_views_explain_plan_changes untrusted_messages_remain_inert
---

In crates/swarm-queue/src/dashboard.rs, dashboard.js, dashboard.css and
viz.rs, render the collaboration projection in Swarm Blocks and swarm viz.
Show the original tasks, discovered work, current blockers, agreement
versions and a chronological activity feed with sender, recipient,
reason, decision and time. Link a task to its thread and highlight the
dependency that changed. Include filters, counts, wait time and reported
cost. Keep saved HTML read-only and support older runs with no events.

Reuse existing polling and accessible keyboard controls. Deduplicate
replayed updates, preserve focus and bound long histories. Show safe
summaries by default. Keep private bodies out of shared views and static
exports. Escape malicious strings including closing script tags. Test
live snapshots and saved HTML against normal, empty, hostile and resumed
fixtures. Document a manual check for narrow screens and keyboard use.

Add tests in crates/swarm-queue/tests/collaboration_dashboard.rs named
- `live_and_saved_views_explain_plan_changes`
- `untrusted_messages_remain_inert`

Follow AGENTS.md and design 0002 in docs/design, including its public
interface and documentation checklist.
Use temporary SWARM_HOME. Leave the full suite to the queue.
Run `cargo fmt --all` immediately before `sh .swarm/accept`.
