---
name: bounded-plan-review
depends_on: [plan-proposals]
accept_first: true
accept: sh scripts/accept-rust-test.sh swarm-queue plan_review review_runs_only_for_ambiguity invalid_review_cannot_authorize_work
---

Implement optional event-driven arbitration in
crates/swarm-queue/src/replan/review.rs. Accept unresolved scope, repeated
failures or contract disputes as input. Supply only a bounded goal,
relevant evidence, existing decisions and allowed options to an explicitly
configured reviewer in an isolated checkout. Use the project's runner
and process primitives. Never grant it gate, merge or worker authority.
Keep ordinary messages and deterministic decisions free of model calls.

Parse a strict structured suggestion. Revalidate via the proposal
evaluator before applying any change. Preserve time, cost and jobs limits
including review calls. Record the decision reason and count each attempt
against a durable three-round run cap. Deduplicate repeated events.
If unavailable, out of budget, malformed, timed out or still ambiguous,
defer for human review. Do not use an always-on background model.
Exercise all branches with a deterministic stand-in and injected time.

Add tests in crates/swarm-queue/tests/plan_review.rs named
- `review_runs_only_for_ambiguity`
- `invalid_review_cannot_authorize_work`

Read design 0002 in docs/design and follow AGENTS.md.
Use temporary SWARM_HOME. Leave the full suite to the queue.
Run `cargo fmt --all` immediately before `sh .swarm/accept`.
