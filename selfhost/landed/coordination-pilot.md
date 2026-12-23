---
name: coordination-pilot
depends_on: [worker-coordination-access]
accept_first: true
accept: test -f bench/protocols/coordination_pilot.py && uv run --offline --no-project python -B -m unittest -v bench.protocols.test_coordination_pilot && uv run --offline --no-project python -B bench/protocols/coordination_pilot.py --self-test
---

Add bench/protocols/coordination_pilot.py and
bench/protocols/test_coordination_pilot.py.
Adapt the setup trap and missing dependency in the existing live assist benchmark. Exercise
a separate case where a new prerequisite must be spawned. Compare
unchanged settings, notes alone, and notes plus max_spawn = 2 with
the same task inputs, runner, job count and trusted outcome checks.
Use isolated temporary repositories, private run homes and review
branches. Include a sample local configuration in a pilot guide under
bench/protocols. Leave repository config and user settings untouched.

The default pilot uses scripted workers and a provided swarm binary.
Record command availability, wall and worker time, conflicts, independent
correctness, calls, cost when reported and leftover tasks. Provide
explicit opt-in instructions for real Claude and Codex runs. Include
version and permission diagnostics. Never invoke paid runners in tests.
Cover wrong outcomes despite green gates, missing costs and a strict
two-spawn cap with offline fixtures. Use uv only.

Read design 0002 in docs/design and follow AGENTS.md.
Use temporary SWARM_HOME. Leave the full suite to the queue.
Run `sh .swarm/accept` after the final edit.
