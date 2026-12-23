---
name: collaboration-benchmarks
depends_on: [coordination-pilot, collaboration-status]
accept_first: true
accept: test -f bench/protocols/collaboration.py && uv run --offline --no-project python -B -m unittest -v bench.protocols.test_collaboration && uv run --offline --no-project python -B bench/protocols/collaboration.py --self-test
---

Add bench/protocols/collaboration.py, bench/protocols/test_collaboration.py and a
reproduction section in bench/protocols/README.md. Reuse the pilot.
Compare off, notes, bounded dynamic tasks, messages and adaptive with
the same starting commit, runner, budget, task files and job limits.
Include independent work, duplicated discovery, schema mismatch, missing
prerequisite, conflicting proposals, unanswered questions and interrupted
resume. Include a fixed checklist control for targeted information sharing.

Score correctness with held-out checks on the combined result. Include
elapsed and worker time, tokens, reported cost, duplicated work, messages,
conflicts, blocks, reversals, extra tasks and reviewer calls. Keep raw
records free of peer text and secrets. Report sample counts, failures
and variance. Label scripted and live results separately. No unsupported
speed claims. Make model use an explicit option, never part of acceptance.
Test offline scoring, unknown costs, paired comparisons and bad outcomes
behind green project gates. Use uv only.

Read design 0002 in docs/design and follow AGENTS.md.
Use temporary SWARM_HOME. Leave the full suite to the queue.
Run `sh .swarm/accept` after the final edit.
