---
name: adaptive-collaboration
depends_on: [atomic-plan-changes, bounded-plan-review]
accept_first: true
accept: sh scripts/accept-rust-test.sh swarm-cli adaptive_collaboration adaptive_goal_discovers_missing_work existing_task_becomes_prerequisite optional_review_respects_limits unsupported_modes_fail_before_dispatch
---

Expose --collaboration adaptive alongside off and messages on swarm run
and ordinary swarm goal --execute in crates/swarm-cli/src/main.rs.
Wire the mode through crates/swarm-queue/src/config.rs,
crates/swarm-queue/src/assist.rs, run/config.rs, run/worker.rs,
run/scheduler.rs and the resume path.
Install sh .swarm/propose and route worker requests, including legacy
spawn and blocked-on in adaptive mode, through the same validation.
Send the action, revision and reason back to the requester and affected
tasks. Escalate disputes only with an explicit reviewer opt-in. Explain
deferrals and block automatic publication on unresolved required work.

Use design 0002 for mode precedence and caps. Validate before model spend.
Keep disabled and messages-only modes compatible with existing options.
Test discovery and completion of a missing rate limiter with jobs=1,
an undeclared dependency on an existing worker, declined extra scope,
a rejected cycle, an unavailable reviewer, exhausted spawn/review limits,
and unsupported combinations. Check final verification on the combined tip.

Add tests in crates/swarm-cli/tests/adaptive_collaboration.rs named
- `adaptive_goal_discovers_missing_work`
- `existing_task_becomes_prerequisite`
- `optional_review_respects_limits`
- `unsupported_modes_fail_before_dispatch`

Follow AGENTS.md and design 0002 in docs/design, including its public
interface and documentation checklist.
Use temporary SWARM_HOME. Leave the full suite to the queue.
Run `cargo fmt --all` immediately before `sh .swarm/accept`.
