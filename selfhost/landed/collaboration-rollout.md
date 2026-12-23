---
name: collaboration-rollout
depends_on: [swarm-blocks-conversations, collaboration-behavior-probe, collaboration-benchmarks]
accept_first: true
accept: test -s docs/agent-communication.md && grep -Fq -- '--collaboration adaptive' docs/agent-communication.md && grep -Fq 'max_spawn = 2' docs/agent-communication.md && grep -Fq 'swarm resume' docs/agent-communication.md && grep -Fq 'docs/agent-communication.md' README.md && grep -Fq 'agent-communication.md' docs/status.md
---

Write docs/agent-communication.md as a tested operator guide. Walk
through an ordinary goal with --collaboration adaptive, the existing
notes and max_spawn = 2 pilot in a local override, and rollback to
the previous settings. Include the commands a worker can use, example
question and agreement, review escalation, budgets, mode conflicts,
resume after interruption, privacy and diagnostic locations. Verify
CLI examples against actual help. Explain the difference between an
unread notification, a blocked task and an unresolved required decision.

Link the guide from README.md and record the evidence in docs/status.md.
Summarize implemented features and known limitations in CHANGELOG.md
and plugin guides. Reconcile actual defaults, exposure via MCP and
runner capabilities. Run the offline benchmark against the built CLI
when available. Separate observed results, unmeasured provider behavior
and proposed rollout criteria. Include a go/no-go checklist requiring
real runner smoke tests, independent correctness and resource comparisons
before any change to shared defaults. Leave defaults and user files alone.

Follow AGENTS.md and design 0002 in docs/design, including its public
interface and documentation checklist.
Use temporary SWARM_HOME. Leave the full suite to the queue.
Run `sh .swarm/accept` after the final edit.
