# Luna 6 medium on six Rust goals

Solo Codex and one queued worker both solved **6/6**. The queue took
194.33 seconds in total against solo's 206.82 seconds, but it was faster
on only two goals. Median times were 31.12 and 27.82 seconds respectively.
The queue used 1,843,764 weighted units against solo's 1,727,038, a 6.8%
increase. It used fewer units on three goals and won both measures on two.
The six pairs span two local builds. Each goal ran once per workflow.

## Four goals with a planner comparison

All three workflows solved all four goals. One queued worker took **15.7% less
total time** than solo Codex and used **8.8% more weighted tokens**. It won
both measures on two goals and lost both on two. The planner used a second
worker only on W3. Allowing a split cost 63.0% more than solo overall.

| Workflow | Solved | Total seconds | Median seconds | Weighted units | Model calls |
|---|---:|---:|---:|---:|---:|
| Solo Codex | 4/4 | 154.57 | 36.5 | 1,239,309 | 5 |
| One queued worker | 4/4 | 130.30 | 30.3 | 1,348,923 | 5 |
| Planner and up to two workers | 4/4 | 153.13 | 33.9 | 2,019,674 | 10 |

Each entry below gives elapsed seconds and weighted units, including retries.

| Goal | Solo | One worker | Planner and workers |
|---|---:|---:|---:|
| W2 · indented JSON and task counts | 22.25 / 179,783 | 26.46 / 263,867 | 31.54 / 338,080 |
| W3 · JSON escapes and longest chain | 44.98 / 353,264 | 32.06 / 271,261 | 36.23 / 706,179 |
| W5 · TOML to JSON | 27.93 / 212,468 | 28.57 / 323,213 | 30.31 / 365,141 |
| W6 · JSON path and event lookup | 59.41 / 493,794 | 43.21 / 490,582 | 55.05 / 610,274 |

## Method

On December 15, 2026 the [three-arm harness](../../../autonomy/ablation.md)
ran the four Rust goals outside the earlier pilot once each, in the
[recorded order](plan.json). The base was `b79e3345e43b`. The coordinator
was a local debug build from `b10883e1fb82` with the scoped planning and
prompt changes, before the retry change below. The app's Codex CLI
0.178.0-alpha.5 ran `gpt-6-luna` at medium effort in each workflow.
The [session data](rows.json) include every model call. The
[report](report.md) was regenerated from those rows after adding paired
speed and usage comparisons.

```sh
cargo build --locked -p swarm-cli
work=$(mktemp -d /private/tmp/swarm-luna.XXXXXXXX)
uv run --offline --no-project python -B bench/autonomy/experiments/ablation.py \
  "$work/live" --goals W2,W3,W5,W6 --reps 1 --effort medium
```

Each session had the same request, file list, public example, 360 seconds
and 2.5 million units. The timer includes planning, worker calls, public
checks and recovery. It excludes fixture preparation and independent grading.
Every frozen candidate stayed in scope and passed 33 module tests, the
public example and hidden checks. The module gate prints a count only, so the
queue could not verify preservation of individual test names in this trial.

Fresh input costs 10 units per token, cached input 1 and output 50.
Cache hits varied across sessions. The four planning calls consumed
440,268 units. Actual account charges are unknown. These are small,
preselected changes with known files. One repetition cannot establish a
general performance or quality advantage.

## Retrying a failed patch

On W6, all three workflows first borrowed a value from a temporary Rust
object. The compiler reported E0716. Solo corrected the code in place.
The queue workers received the diagnostic in a fresh tree and rewrote
both functions. This prompted a change to restore eligible failed edits.

For a [separate pair](retry.json), a script submitted the exact same
failed W6 patch from the one-worker trial in two fresh sessions. Each
then allowed one live Luna 6 medium retry. The original build ran first.
Both fixes passed all three checks.

| Starting point | Retry queue seconds | Full replay seconds | Output tokens | Weighted units |
|---|---:|---:|---:|---:|
| Verified base and compiler log | 18.342 | 23.26 | 601 | 250,992 |
| Restored edits and compiler log | 12.347 | 17.31 | 277 | 227,038 |

The retry queue timer includes the gate. The full replay also includes the
scripted first submission, session setup and named checks. Only the retry
calls a model. The builds and failed patch are identified by SHA-256 in
the records. An initial development build stopped before calling the retry
worker because it compared commit IDs. The queue's cherry-pick had changed
the committer time. The corrected build verifies both the parent and the
complete Git tree. The table compares the original and corrected builds.

This is one selected failure in a fixed order. Its 32.7% shorter retry
and 9.5% lower usage cannot be applied to all goals or credited to the
earlier three-arm run.

## Two further goals on the corrected build

The [paired run](pairs/report.md) used the other two Rust goals in the
design and skipped the planner arm. The [plan](pairs/plan.json) alternated
which workflow started first. Both passed the initial gate, public example
and hidden checks on both goals without a retry. The [records](pairs/rows.json)
show 64.03 seconds and 494,841 units for one queued worker against
52.25 seconds and 487,729 units for solo.

| Goal | Solo seconds / units | One worker seconds / units |
|---|---:|---:|
| W1 · byte sizes and digest helpers | 27.71 / 215,923 | 33.85 / 247,530 |
| W4 · transitive dependencies and blockers | 24.54 / 271,806 | 30.18 / 247,311 |

```sh
uv run --offline --no-project python -B bench/autonomy/experiments/ablation.py \
  "$work/pairs" --solo-vs-one --goals W1,W4 --reps 1 --effort medium
```

The independent probes found no differing answers on [128 inputs across
the first four goals](disagree.md) or [134 across the last two](pairs/disagree.md).
These inputs can expose disagreements. They cannot rule out a shared mistake.
