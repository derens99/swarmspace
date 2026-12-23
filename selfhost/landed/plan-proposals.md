---
name: plan-proposals
depends_on: [versioned-agreements]
accept_first: true
accept: sh scripts/accept-rust-test.sh swarm-queue plan_proposals duplicate_work_reuses_owner invalid_proposal_cannot_expand_authority
---

Build a pure proposal evaluator in crates/swarm-queue/src/replan/mod.rs
and crates/swarm-queue/src/replan/proposal.rs. Register the module in
crates/swarm-queue/src/lib.rs. Use the versioned events
in communication and a snapshot of dag.rs. Support a newly discovered
prerequisite, a separable follow-up, a dependency on an existing task,
and a request for an owner to absorb work. Return a typed action and
reason, including defer for scope ambiguity or a design disagreement.
Identify equivalent outstanding work by stable key and overlapping paths.
An incumbent owner must acknowledge an assignment change.

Evaluate revision freshness, task state, cycles, path ownership, remaining
slots for new tasks, existing time/cost caps and pinned goal restrictions.
Worker input is data only. Reject runner, model, budget, executable check,
publication and writable scope overrides. No side effects or model calls
here. Test duplicate concurrent proposals, ambiguous scope, unknown names,
a transitive cycle, unauthorized files, stale revisions, spent budgets
and a valid prerequisite.

Add tests in crates/swarm-queue/tests/plan_proposals.rs named
- `duplicate_work_reuses_owner`
- `invalid_proposal_cannot_expand_authority`

Read design 0002 in docs/design and follow AGENTS.md.
Use temporary SWARM_HOME. Leave the full suite to the queue.
Run `cargo fmt --all` immediately before `sh .swarm/accept`.
