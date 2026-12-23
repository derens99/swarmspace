---
name: atomic-plan-changes
depends_on: [plan-proposals, worker-contracts]
accept_first: true
accept: sh scripts/accept-rust-test.sh swarm-queue plan_changes one_slot_can_finish_discovered_prerequisite replay_never_spawns_twice rejected_change_preserves_plan
---

Apply accepted proposals using crates/swarm-queue/src/dag.rs,
run/scheduler.rs, lifecycle/resume.rs and crates/swarm-queue/src/replan/apply.rs. Reuse the
existing spawn and blocked-on mechanisms. Implement one coordinator
transaction for validating the current revision, reserving capacity,
recording a new task and dependency, saving partial edits and parking
the requester. Only release the slot after saving recoverable work.
Return an explicit refusal on failure. Never land a partial patch.

Use durable operation IDs and a committed revision to reconcile journal
and manifest across crashes. Replay committed operations once, discard
incomplete ones and preserve earlier manifest formats. Respect the
original jobs, spawn, one-restart, deadline and cost limits. Propagate
failed prerequisites to dependents. Keep unaffected work moving. Use
a tested coordinator entry point, leaving CLI activation to a later task.

Exercise jobs=1, competing last-slot requests, cycle rejection, patch
save failure, interrupted commit and repeated resume. Confirm no orphan
workers, lost edits, duplicate dispatch or stale decision can change the
outcome. Test a follow-up that waits on its parent separately from a
prerequisite the parent needs.

Add tests in crates/swarm-queue/tests/plan_changes.rs named
- `one_slot_can_finish_discovered_prerequisite`
- `replay_never_spawns_twice`
- `rejected_change_preserves_plan`

Read design 0002 in docs/design and follow AGENTS.md.
Use temporary SWARM_HOME. Leave the full suite to the queue.
Run `cargo fmt --all` immediately before `sh .swarm/accept`.
