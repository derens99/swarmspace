# Luna on two small repair batches

**Start with solo Luna at low effort for small, well-specified repairs like
these.** Every setting solved all four issues in all three workflows.
Low had the shortest total elapsed time. Medium used the fewest estimated
credits. One pass per combination cannot establish a reliable ranking.

The parallel script finished first overall but used two sessions per
batch and about twice the credits of either single-session workflow.
Swarmspace had the lowest estimated cost per verified fix. Its throughput
was 5.0% below solo and 8.6% below the script. It missed the roadmap's
2× solo target. There is no evidence here for changing the default effort
on larger tasks.

Project differences explain the mixed result. On PyDash, Swarmspace
finished its five batches in 127.03 seconds, ahead of the script (130.44)
and solo (134.83). On Underscore, Swarmspace took 137.79 seconds, behind
both solo (116.82) and the script (111.67). All 40 workers completed their
local acceptance checks with zero recorded sandbox denials.

## Results

30/30 final Git trees exactly matched the qualified references.

| Effort | Verified | Sessions | Seconds | Fixes/min | Est. credits | Credits/fix |
|---|---:|---:|---:|---:|---:|---:|
| low | 12/12 | 8 | 131.38 | 5.48 | 0.3978 | 0.0332 |
| medium | 12/12 | 8 | 148.33 | 4.85 | 0.3859 | 0.0322 |
| high | 12/12 | 8 | 147.80 | 4.87 | 0.3927 | 0.0327 |
| xhigh | 12/12 | 8 | 157.07 | 4.58 | 0.4206 | 0.0351 |
| max | 12/12 | 8 | 173.99 | 4.14 | 0.4068 | 0.0339 |
| All | 60/60 | 40 | 758.58 | 4.75 | 2.0039 | 0.0334 |

| Workflow | Verified | Sessions | Seconds | Fixes/min | Est. credits | Credits/fix |
|---|---:|---:|---:|---:|---:|---:|
| solo | 20/20 | 10 | 251.65 | 4.77 | 0.5122 | 0.0256 |
| script | 20/20 | 20 | 242.11 | 4.96 | 1.0008 | 0.0500 |
| swarm | 20/20 | 10 | 264.82 | 4.53 | 0.4908 | 0.0245 |

### PyDash

| Effort / workflow | Verified | Sessions | Seconds | Fixes/min | Est. credits | Credits/fix |
|---|---:|---:|---:|---:|---:|---:|
| low / solo | 2/2 | 1 | 24.19 | 4.96 | 0.0542 | 0.0271 |
| low / script | 2/2 | 2 | 26.30 | 4.56 | 0.0994 | 0.0497 |
| low / swarm | 2/2 | 1 | 22.60 | 5.31 | 0.0480 | 0.0240 |
| medium / solo | 2/2 | 1 | 26.01 | 4.61 | 0.0527 | 0.0263 |
| medium / script | 2/2 | 2 | 24.47 | 4.90 | 0.0961 | 0.0481 |
| medium / swarm | 2/2 | 1 | 23.41 | 5.13 | 0.0283 | 0.0141 |
| high / solo | 2/2 | 1 | 25.42 | 4.72 | 0.0519 | 0.0260 |
| high / script | 2/2 | 2 | 25.32 | 4.74 | 0.1014 | 0.0507 |
| high / swarm | 2/2 | 1 | 26.55 | 4.52 | 0.0507 | 0.0253 |
| xhigh / solo | 2/2 | 1 | 27.27 | 4.40 | 0.0564 | 0.0282 |
| xhigh / script | 2/2 | 2 | 27.09 | 4.43 | 0.1011 | 0.0505 |
| xhigh / swarm | 2/2 | 1 | 27.11 | 4.43 | 0.0510 | 0.0255 |
| max / solo | 2/2 | 1 | 31.93 | 3.76 | 0.0569 | 0.0284 |
| max / script | 2/2 | 2 | 27.26 | 4.40 | 0.0973 | 0.0487 |
| max / swarm | 2/2 | 1 | 27.36 | 4.39 | 0.0516 | 0.0258 |

### Underscore

| Effort / workflow | Verified | Sessions | Seconds | Fixes/min | Est. credits | Credits/fix |
|---|---:|---:|---:|---:|---:|---:|
| low / solo | 2/2 | 1 | 18.82 | 6.38 | 0.0481 | 0.0240 |
| low / script | 2/2 | 2 | 18.88 | 6.35 | 0.0985 | 0.0493 |
| low / swarm | 2/2 | 1 | 20.59 | 5.83 | 0.0496 | 0.0248 |
| medium / solo | 2/2 | 1 | 26.83 | 4.47 | 0.0547 | 0.0274 |
| medium / script | 2/2 | 2 | 19.90 | 6.03 | 0.0968 | 0.0484 |
| medium / swarm | 2/2 | 1 | 27.70 | 4.33 | 0.0573 | 0.0287 |
| high / solo | 2/2 | 1 | 21.62 | 5.55 | 0.0503 | 0.0251 |
| high / script | 2/2 | 2 | 21.67 | 5.54 | 0.0997 | 0.0499 |
| high / swarm | 2/2 | 1 | 27.21 | 4.41 | 0.0386 | 0.0193 |
| xhigh / solo | 2/2 | 1 | 24.05 | 4.99 | 0.0527 | 0.0263 |
| xhigh / script | 2/2 | 2 | 24.37 | 4.92 | 0.1044 | 0.0522 |
| xhigh / swarm | 2/2 | 1 | 27.17 | 4.42 | 0.0550 | 0.0275 |
| max / solo | 2/2 | 1 | 25.50 | 4.71 | 0.0343 | 0.0172 |
| max / script | 2/2 | 2 | 26.84 | 4.47 | 0.1060 | 0.0530 |
| max / swarm | 2/2 | 1 | 35.12 | 3.42 | 0.0607 | 0.0304 |

## How to read this comparison

Every level of `gpt-6-luna` received the same four seeded repairs, with
one run per project and workflow. That yields 60 repair attempts across
30 trials. Only four issues are distinct.

| Project | Public tasks | Why they were paired |
| --- | --- | --- |
| PyDash | Preserve the final short chunk and discard all falsy values in `compact` | Two changes in the same Python file |
| Underscore | Include a final partial step in `range` and preserve encounter order in `groupBy` | Independent JavaScript modules |

The [maintenance fixtures](../../../campaign/maintenance.py) pin the
upstream revisions. Only the two selected regressions were seeded on
each fresh checkout. Qualification checked that the broken version
failed the examples and that the reference version passed. Final grading
required scope compliance, selected upstream tests, public examples,
withheld cases and independent checks on the resulting Git tree.
The controller allowed one attempt per workflow, without a repair pass.

Solo used one session for both tasks. The parallel script dispatched
two workers, checked and integrated their patches, and could roll back
failed submissions. Swarmspace used `swarm plan --group-checked` and
`swarm run` on a local review branch. The planner grouped both tasks
into one worker in each project. This pilot compares the overhead and
outcome of those choices. It cannot measure concurrent queue performance
or the effect of retries.

The host was an Apple Silicon Mac. The CLI was built at `c08992fc70e1`.
The plan stores executable and check fingerprints. The study alternated
the project order and rotated the workflow order. It ran effort levels
from low through max, so provider load, caching, and the order of runs
could affect timing. The logged effort is the requested CLI setting.
Each session was ephemeral. Elapsed time includes setup, planning,
execution, integration and grading. It excludes one-time qualification,
sandbox preflight, and pauses between trials.

Before the pilot, the sandbox blocked one CLI launch before it created a
thread or returned token usage. The runner then used the installed CLI
path directly. The initial plan allowed 45 sessions. Once the planner
grouped both JavaScript repairs too, the launch limit dropped to 41,
including the blocked start. The data below includes the 40 sessions
with reported usage. Each was checked against its launch record and
a distinct thread. No missing usage was converted to zero.

The [frozen rates](../../../campaign/effort.py) estimate 2.5 Codex credits
per million uncached input tokens, 0.25 for cached input and 12.5 for
output. Input counts already include cache hits. These are estimates.
Account billing and hands-on developer time were unmeasured. Rates pool
verified fixes over total elapsed minutes. The total elapsed time across
sequential workflows is the cost of running the experiment.

## Recompute the tables offline

From the repository root, read the [sanitized results](results.json).
The archive omits transcripts, worker logs, thread IDs and private
filesystem paths.

```sh
uv run --offline --no-project python -B bench/campaign/luna_report.py \
  bench/results/2026-12-23/luna-pilot/results.json
```
