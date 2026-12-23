# Coordination pilot

The pilot compares unchanged settings, shared notes, and shared notes with
`--max-spawn 2`, with identical task inputs, runner, and job count. It also
runs a separate prerequisite case. Each arm gets a fresh temporary git repo,
review branch, run directory, and private `SWARM_HOME`. The default worker is
scripted and makes no provider calls.

Example isolated local configuration (`.swarm/local.toml` in a throwaway
checkout):

```toml
[worker]
notes = true
max_spawn = 2
```

This historical comparison uses standalone notes and requires swarm 0.3.0.
Select that binary, then run:

```sh
uv run --offline --no-project python -B bench/protocols/coordination_pilot.py \
  --swarm-bin /path/to/0.3.0/swarm --output /tmp/coordination-pilot.json
```

For live trials, pass `--runner-command 'codex exec --json -'` or
`--runner-command 'claude -p'` after checking local permissions and spend
limits. A runner reads the task prompt on stdin. The pilot invokes it for
each attempt. The offline self-test never launches a provider CLI. A normal
pilot also probes installed versions with a three-second timeout per CLI.

The pilot shares the [collaboration benchmark](README.md) runner. It runs
six trials with identical inputs across the three settings for each case.
The discovery case measures repeated lookups of a setup key. The second
case requires a missing lookup table. Only the dynamic arm can delegate
that file to a new worker. A green JSON gate can still leave the table
missing. Independent checks read bounded JSON from the verified commit
and never execute a worker's submission.

See `records[].metrics` for elapsed and worker time, worker invocations,
conflicts, extra tasks, leftover tasks and reported cost. Missing telemetry
stays null. Scripted work has zero provider cost. The report also contains
per-case comparisons, task hashes and version diagnostics. Each trial has
a 120-second limit and a 45-second limit per worker.
