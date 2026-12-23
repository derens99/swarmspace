# Migrating local runs

The 0.4.0-dev checkout removes the modes below. The local 0.3.0
compatibility revision `f3afc1b` warns about them and still runs them.
Neither step publishes a release.

You can inspect historical runs and resume ordinary runs with disabled
legacy settings. A run that needs a retired mode stays read-only in the new
build. Finish it with the original binary or the 0.3.0 compatibility build.
Keep the trusted policy and run directory intact. For a new run, copy the
policy and choose the settings you need.

| Removed input | How to migrate |
| --- | --- |
| `swarm daemon` and its HTTP protocol | Use `swarm run` with `--jobs` on one host. Remote queues, leases and remote worker nodes have no replacement. The local build broker remains. |
| Policy `collective: true` | Drop the key. Keep mapped checks and set `--jobs` for ordinary scheduling. There are no scouting calls or learned assignments. |
| Policy `experiment`, including `validate` | Remove the object. Review useful examples and add trusted checks or suite cases. Generated reviewer probes are gone. Standalone `swarm challenge` remains available. |
| `--batch` | For shared checks use `--train --max-train-size 4`. A train can start before the last worker finishes. There is no wait-for-all guarantee. |
| `--shard-queue`, `[profile] shard_queue`, MCP `shard_queue` | Omit the setting. Choose `--gate-lanes 2` if you want two verification lanes. This does not restore per-module routing. |
| `--notes`, `[worker] notes = true` | Leave collaboration off unless you want messaging. To enable notes with mail, use `--collaboration messages` or set `collaboration = "messages"` under `[worker]`. This grants additional communication capabilities. |
| `--hedge`, `--hedge-stall`, `--rescue-runner` | Remove the three flags. Use manual Rescue in the live view, `--repair` for a failed submission or `swarm resume` with an explicit runner. No automatic duplicate worker starts. |

For example, with a trusted gate and runner, a local review run can use

```sh
swarm run . integration/backlog "$work/run" 'make test' \
  --jobs 3 --train --max-train-size 4 --repair --no-auto-merge \
  --sandbox=on "$work/tasks/"*.md -- /path/to/worker
```

For a checked backlog, keep the [mapped checks](goal-sessions.md#schedule-a-backlog),
`work_paths`, and any explicit `repair_paths`. Inspect the audit before
starting a new repair campaign. Keep coverage of the original requirements
and rerun independent checks on the combined branch.

## Saved runs and Rust callers

Keep the original `run-manifest.tsv`. `swarm inspect` and `swarm next` can
show results without dispatching workers. If the saved flag record is
malformed, restore a trusted copy or start a new run. Removing the record
can discard the original limits and checks. Disabled legacy fields, including
a stall interval recorded with hedging off, do not require migration.
MCP callers must omit `shard_queue` entirely, even when it was set to off.

For Rust integrations, update direct struct literals before rebuilding.

| Earlier interface | Change in 0.4.0-dev |
| --- | --- |
| `swarm_queue::daemon` | The module and its HTTP operations were removed. Use a local `RunOptions` with `jobs`. |
| `goal::policy::Policy` | Remove `collective` and `experiment`. The `Experiment` type is gone. |
| `Run::batch` and `RunOptions::batch` | Remove the fields. Use `RunOptions::train` and `max_train_size` when early trains are appropriate. |
| `swarm_queue::sharded` and `swarm_core::policy::ShardQueueMode` | Drop the module, its re-exports, `ProfileConfig::shard_queue` and `RunOptions::shard_queue`. Configure `gate_lanes` explicitly. |
| `WorkerConfig::notes` and `AssistOptions::notes` | Remove the booleans. Choose collaboration explicitly. `assist::validate_adaptive_flags` now takes only `land`. |
| `RunOptions::hedge` and `GovernorDecision::allow_hedge` | Drop the fields and automatic monitor types. `HedgeRace`, `Racer` and the rescue packet helpers remain for manual rescue. |

Use `swarm_queue::lifecycle::load_run_flags` for historical inspection and
`load_resume_flags` to check compatibility before retrying. Legacy fields
in `SavedRunFlags` exist for reading old records. New runs omit them.
