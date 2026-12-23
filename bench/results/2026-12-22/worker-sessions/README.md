# Persistent conversations and dynamic concurrency

**Keep both flags opt-in.** Across three matched rounds, the new queue
delivered 1.18× solo throughput at 2.65× estimated model cost per verified
issue. The previous queue was 10% faster than the new queue. All three
workflows passed every frozen check. The new queue would have needed to
finish in 231.43 seconds, 41% less time, and reduce estimated model cost
by more than 62% to meet both targets.

## Three-way comparison

| Workflow | Verified | Seconds | Issues/min | vs solo | Estimated USD/issue | Calls | Confirmed resumes |
|---|---:|---:|---:|---:|---:|---:|---:|
| Solo Terra medium | 144/144 | 462.86 | 18.67 | 1.00× | 0.000669 | 6 | 0 |
| Previous queue | 144/144 | 355.86 | 24.28 | 1.30× | 0.001706 | 36 | 0 |
| Both flags | 144/144 | 391.53 | 22.07 | 1.18× | 0.001775 | 36 | 18 |

Each workload ran three times. There are 48 distinct requested features.
Each row in the next table combines a workload's three rounds.

| Backlog | Solo seconds | Previous seconds | Both flags seconds | Both flags vs solo | Both flags vs previous |
|---|---:|---:|---:|---:|---:|
| Booking, 16 issues | 131.14 | 162.41 | 164.47 | 0.80× | 0.99× |
| Orders, 32 issues | 331.72 | 193.45 | 227.06 | 1.46× | 0.85× |

Orders drove the gain over solo. Solo took 129.96, 131.66 and 70.11
seconds. In each of the first two runs it encountered two sandbox
denials trying to use uv for edits. With no denial in the third run,
solo beat the new queue's 75.71 seconds. The previous queue finished
Orders in 63–67 seconds across the three trials and recorded no denials.
A separate regrade ran on the same host during part of round one.
The trials include provider latency and other host load. A partial solo
start that overlapped another live campaign was discarded before starting
the full rotation. These observations do not establish a stable speedup.

## What changed

The saved release binary already had shared repository context and
adaptive grouping. The timed candidate enabled both `--worker-sessions`
and `--dynamic-jobs`. No other queue interventions were planned.
Both builds grouped four issues per file and ran two dependency stages.
The dynamic policy chose two slots for Booking and four for Orders.
It made the same number of assignments as the prior queue. These graphs
did not expose a separate benefit from the concurrency heuristic. Test
mixed-size and overlapping tasks separately before tuning its thresholds.

All 18 dependent workers reported their parent's thread ID. Each got a
fresh checkout. Resumed workers encountered 13 sandbox denials. The full
queue executed 91 shell commands versus 72 on the previous build.
Storage and context carried over, but each assignment still started a
process. No live worker needed a retry, and there were no conflicts or
rejections. Each of the 78 calls ran the public acceptance helper successfully.

The old queue spent 88.77 seconds grading and the new queue spent 88.33.
Solo spent 86.61 seconds grading. Eliminating the new queue's final grading
entirely would still leave 303.20 seconds of work. Reducing handoffs is
a stronger next experiment. A [separate Luna comparison](../hybrid-complex/README.md)
paired each prerequisite with its consumer, completing both in one worker.
It reached 1.45× solo Terra throughput at 77% lower estimated credit cost,
including 1.89× on Orders. That experiment changed model and grading
strategy and used previously measured solo controls. Against solo Luna
the paired queue cost 89% more per verified feature.

## Evidence and accounting

The [trial archive](results.json) includes the rotated plan, hashes for
the release binaries and independent checks, grouping, anonymized dispatch
records, token totals, timings and per-issue verdicts. Both synthetic
[packages](../../../campaign/complex_cases.py) were created for this
experiment. Each contains API contracts and unimplemented functions.
Half the tasks require an earlier module. Qualification checked the
unfinished base and trusted reference before any timed dispatch. Offline
replay forced a first-attempt omission in each arm and required exact
reference trees after recovery. All six replay trials passed.

The [protocol](../../../campaign/README.md#persistent-sessions-and-dynamic-concurrency)
used Codex CLI 0.179.0, gpt-6.1-terra medium, four queue slots, 180 seconds
per invocation and one possible public retry. Workflow order rotated
across rounds. Time includes setup, planning, execution, integration,
scope checks, controls, cross-module scenarios and grading. Each verified
feature passed a public example, a withheld example and an independent
boundary check with 16 additional deterministic reference comparisons.
Passing the checks gives finite evidence on these tasks. It does not prove
equivalence for every input or generalize to production backlogs.

For comparability with the earlier context experiment, estimated USD uses
$0.50 per million uncached input tokens, $0.05 cached and $3 output.
Raw thread totals are retained in `cumulative_usage`. Only confirmed
resumes subtract prior usage. Every one of the 18 deltas reconciled with
the sum of per-request counters in its local Codex session. Applying the
[effort comparison's](../effort-matrix/README.md) separate credit weights of
25, 1.25 and 125 gives 3.90 credits solo, 9.48 previous and 9.35 with
both flags. Under either estimate solo cost less. Neither estimate is a
bill. Local compute, human review and qualification are excluded.

Recompute the primary table from the repository root with

```sh
uv run --offline --no-project python -B bench/campaign/report.py \
  bench/results/2026-12-22/worker-sessions/results.json --usd-per-million 0.50 0.05 3
```

## Changes after timing

The timed candidate used its own planner. Replanning both backlogs with
the baseline reproduced all 12 queue trials' group memberships and order.
The benchmark now uses that saved planner for both queue arms when
`--complex --baseline` is selected. The baseline SHA-256 is
`24da2f7708f35ecbf7637406a8ceefb6bf0377ed4e87b82121cf3ed9ae46de53`.
The newer planner in the workspace paired each prerequisite file with its
consumer, producing two groups on Booking and four on Orders when checked
with the original task files. That plan needs no conversation handoff.

After observing the sandbox denials, the direct Codex runner started
passing the current checkout explicitly with `-C` and in the resumed
prompt. Wrappers receive `SWARM_SESSION_CWD`. Per-turn usage now goes
into the log with the original counters retained separately. In a direct
two-task live check of release build
`3ae640699ce91083f0b073774444c3882400eeada5dbc3bf704638177f33409d`,
both tasks landed, the session ID matched, the recorded working directory
changed to the second checkout and there were no denials. The first
turn used 26,865 input and 96 output tokens. The resumed turn added 30,167
input and 142 output tokens. Both totals reconciled with the session log.

A [separate checkout experiment](../hybrid-complex/README.md#follow-up-with-an-explicit-checkout-on-resume)
using Luna high verified 48/48 features with six confirmed resumes and
zero denials. The final Terra build has not repeated the full timed
comparison. Only the original matched runs enter the performance table.
