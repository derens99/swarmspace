---
name: collaboration-status
depends_on: [adaptive-collaboration]
accept_first: true
accept: sh scripts/accept-rust-test.sh swarm-queue collaboration_status status_explains_decisions_and_blockers old_reports_and_private_messages_stay_safe
---

Add a bounded read-only projection of the journal and current task
graph to crates/swarm-queue/src/inspection.rs, run/report.rs and
mcp.rs. Include it in swarm inspect, the run summary JSON, swarm_status and
the state used by app_poll_run. Record original versus discovered
tasks, blockers, outstanding questions, contract versions, decision
reasons, deferred work, restarts, waiting time, review calls and
reported cost. Distinguish unknown costs from zero. Keep queue result,
publication and verified goal outcome separate.

Provide stable IDs and ordered summary events for live and replay views.
Restrict private message bodies to explicitly authorized local detail.
Default reports, MCP and exports omit raw content. Bound sizes and
escape untrusted fields. Verify CLI and MCP agree across interrupted,
resumed, completed and historical runs. A malformed journal must show
a diagnostic without fabricating a healthy or verified outcome.

Add tests in crates/swarm-queue/tests/collaboration_status.rs named
- `status_explains_decisions_and_blockers`
- `old_reports_and_private_messages_stay_safe`

Follow AGENTS.md and design 0002 in docs/design, including its public
interface and documentation checklist.
Use temporary SWARM_HOME. Leave the full suite to the queue.
Run `cargo fmt --all` immediately before `sh .swarm/accept`.
