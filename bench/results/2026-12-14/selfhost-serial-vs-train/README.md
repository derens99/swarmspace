# Self-hosted tasks: serial landing against gate trains (2026-12-14)

Gate trains finished sooner than serial landing in both pairs: 16% less wall
time with scripted workers and 27% less with live Haiku workers. Each is one
run per arm.

## Replay

The nine tasks Swarmspace landed on itself were replayed from their original
base commit (`db63b9e`) with the serial queue and with gate trains
(`--train --max-train-size 4`). Harness and method:
[`bench/selfhost`](../../../selfhost/README.md). The workers were scripted:
each waited the time its agent took in the original run, then applied the
change that landed. No model was called. Both arms therefore integrated the
same nine changes arriving at the same times, and only the queue differed.

The gate was the project's own (`cargo fmt --all --check`, Clippy with
warnings denied, `cargo test --locked --all`), about three minutes a run on a
10-core Apple silicon Mac with four workers (`--jobs 4`), `swarm 0.2.0` built
from `dcc170e`.

| Trial | Landed | Verified by audit | Gate runs | Wall time | Rejected | Audit gate |
| --- | ---: | ---: | ---: | ---: | ---: | --- |
| Serial | 9 of 9 | 9 | 10 | 1,756.5 s | 0 | passed |
| Train, first run | 8 of 9 | 8 | 8 | 1,412.0 s | 1 | passed |
| Train, rerun | 9 of 9 | 9 | 8 | 1,481.6 s | 0 | failed (flaky test) |

Recorded agent time was 1,590 s in every trial, and the longest single agent
took 508 s, so no arm could finish in less than 508 s plus one gate.

## Reading it

- **The complete train run took 275 seconds (16%) less wall time than the
  serial run, with eight gate runs instead of ten.** This is one run per arm.
  It is not a distribution, and a 16% difference on one pair is weak evidence.
- **One flaky unit test affected two of the three trials.**
  `proc_table::tests::the_current_process_is_found_in_its_own_group` belongs
  to the last task (`process-table-without-ps-on-macos`). In the first train
  run it failed that task's gate and its automatic rerun, so the task was
  rejected. In the rerun it failed the independent audit of a branch whose
  own gates had passed. At `dcc170e` it fails 2 of 20 direct runs of the
  `swarm-workspace` unit tests. Neither failure was caused by the queue.
- **The first train run is not comparable on time.** It skipped the gate work
  for a landing it did not make.
- **Every landed task passed its own `accept:` command** in a separate
  checkout of the published branch, in all three trials.

## Live workers

The same nine tasks were then run once per arm with live workers: Claude Code
with Haiku at medium effort, the worker command of `scripts/self-host.sh`,
`--repair` on, `swarm 0.2.0` built from `7f61002`. The train arm ran first.
Each arm started from a fresh clone with its own `SWARM_HOME`.

| Trial | Landed | Verified by audit | Gate runs | Wall time | Agent time | Conflicts | Rejected | Audit gate | Cost |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- | ---: |
| Train | 9 of 9 | 9 | 8 | 1,492.8 s | 1,462 s | 0 | 0 | passed | $1.16 |
| Serial | 9 of 9 | 9 | 10 | 2,039.2 s | 1,311 s | 3, all unioned | 0 | passed | $0.70 |

- **The train run took 546 seconds (27%) less wall time, with eight gate runs
  instead of ten.** Both arms landed all nine tasks, and every task passed its
  `accept:` command and the gate in a separate checkout of the published
  branch.
- **The two arms did not integrate the same work.** Live workers wrote
  different changes at different speeds. The train arm's workers took 151 s
  more agent time in total and cost 64% more, and the serial arm resolved
  three append-only conflicts the train arm did not meet. The queue did not
  cause the cost difference: it is variation between worker sessions.
- **This is one run per arm.** Together with the replay it is two pairs that
  point the same way, which is still weak evidence for the size of the gain.
- Wall time includes the rerun of every task's acceptance check on the final
  commit, about 30 s in each arm.

## Limits

- One serial trial and two train trials, on one machine.
- The replay used scripted workers. The live pair is one run per arm, and no
  live task was rejected, so retry after a rejection is still not measured.
- Two tasks were given `depends_on` that the original runs did not have,
  because their landed commits edit files another task created.
- The build broker and the gate cache were off.
- Home directory paths in the archived logs are replaced with `$HOME`.

## Files

- `qualify/`: the gate and `accept:` logs for all nine patches applied together.
- `replay-serial/`, `replay-train-1/`, `replay-train-2/`: each trial's command
  line, `swarm run` output, `summary.json`, `results.tsv`, worker traces,
  audit logs and `trial.json`.
- `live-train/`, `live-serial/` and `results-live.json`: the live pair.
- `results-pair.json` (serial and the first train run) and
  `results-train-rerun.json`: the harness's collected records and metadata.
