# Shared source context and adaptive batching

The new build delivered **1.115× solo throughput** on two larger seeded
backlogs. Estimated model cost per verified fix was **76.6% higher**.
Against the previous queue it delivered **24.7% more verified fixes per
minute at 32.3% lower cost per fix**. Neither solo target was met.
These figures use the original frozen checks. A later audit caught
errors in all three workflows, including two misses in the new queue.

## Timed results

| Workflow | Verified | Seconds | Verified/min | Estimated USD/fix | Calls | Shell commands |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Solo Codex | 60/60 | 184.52 | 19.51 | 0.001017 | 6 | 16 |
| Previous queue | 60/60 | 206.35 | 17.45 | 0.002653 | 24 | 50 |
| New queue | 60/60 | 165.45 | 21.76 | 0.001796 | 15 | 30 |

All six matched project rounds were faster with the new build than solo.
Solo cost less in every pair. The new queue beat the old queue on elapsed
time in five pairs and on estimated model cost in all six. No worker
encountered a recorded sandbox denial. All 45 calls reported usage and
ran the public acceptance helper successfully. There were no retries,
conflicts or rejections in live runs.

| Backlog | Solo seconds | Previous seconds | New seconds | Previous group sizes | New group sizes |
| --- | ---: | ---: | ---: | --- | --- |
| Toolz, 8 fixes × 3 | 81.58 | 78.18 | 75.34 | 3, 3, 2 | 5, 3 |
| Funcy, 12 fixes × 3 | 102.94 | 128.16 | 90.11 | 3, 1, 3, 2, 3 | 4, 5, 3 |

Funcy accounted for 38.06 of the 40.90 seconds saved against the old
queue. Five groups on four slots required a second wave. Three fit in
one wave. The new build sent quoted source context in all 15 sessions.
The comparison measures both changes together. It cannot isolate the
incremental effect of sharing a symbol index or supplying excerpts.

## Retrospective correctness audit

The new build matched the full reference Git tree on one of six trials.
The other two Toolz results retained a harmless comment. Funcy used
several implementations of `second`. Reviewing the differences exposed
two gaps in the frozen checks. We added two probes and ran them on the
seeded base, upstream reference and all nine Funcy candidates. Each probe
rejected the seeded base and accepted the reference.

- Funcy's `second` accepts an iterable. For `{1: 'first', 0: 'last'}`
  the second key is `0`. Delegating to `nth(1, seq)` looks up the value
  at key `1`. This failed in all three solo rounds and two new queue rounds.
- Funcy's upstream `nth(-1, iter('ab'))` raises `ValueError`. The previous
  queue's third round returned the first item instead.

All nine candidates and the reference passed an additional 135 upstream
tests each from the four modified Funcy modules. The [audit results](audit.json)
use the same candidate tree IDs as the timed trials. For each extra failure,
we removed the corresponding issue from the verified count. Toolz scores
are unchanged. The rates below use the original seconds and model usage,
excluding the follow-up audit.

| Workflow | With extra checks | Fully passing backlogs | Fixes/min | Est. USD/fix |
| --- | ---: | ---: | ---: | ---: |
| Solo | 57/60 | 3/6 | 18.53 | 0.001070 |
| Previous queue | 59/60 | 5/6 | 17.16 | 0.002698 |
| New queue | 58/60 | 4/6 | 21.03 | 0.001858 |

Under those probes the new build reached 1.135× solo throughput at 73.6%
higher estimated cost per fix. It lost one fix versus the previous queue.
The probes were chosen after seeing the patches. This sample cannot
establish that the change preserves correctness. Keep the [audit](../../../campaign/README.md#audit-completed-funcy-trials)
in future comparisons and choose boundary cases before dispatch on new work.
New runs also include these probes in their independent checks by default.
We reproduced the audit twice and repeated the Funcy reference replay
with the expanded checks. All three arms recovered 12/12 and matched
the upstream tree. No additional live trials entered the scores.

## Cost and time remaining

| Workflow | Input tokens | Cached subset | Output tokens | Estimated USD | Grading seconds |
| --- | ---: | ---: | ---: | ---: | ---: |
| Solo | 487,674 | 432,415 | 3,922 | 0.061016 | 47.52 |
| Previous | 1,424,729 | 1,291,762 | 9,364 | 0.159164 | 48.00 |
| New | 927,399 | 829,039 | 5,711 | 0.107765 | 47.70 |

At the same 60 verified fixes, 2× solo requires at most 92.26 seconds.
The current build would need to cut 44.2% of elapsed time and over
43.4% of estimated cost. Removing all final grading time would still
leave 117.75 seconds. With grading retained, the worker and integration
budget is about 44.6 seconds across six backlogs. Input volume fell 34.9%
versus the previous queue, but remains 90.2% above solo. Session count
matters when one model call can fix a whole backlog in a few commands.

For these small edits, prefer solo when cost matters. The next comparison
should include one checked batch with context and a matched multi-batch
arm without context, then vary the number of files and the amount of work
per fix on fresh repositories. Keep the same independent checks.

## Method

The [workloads](../../../campaign/scale.py) introduce 20 one-line
synthetic regressions into two complete pinned upstream trees new to
this campaign. The requests identify files and functions. Published code and tests may be
familiar to the model. Three rotated rounds reuse these 20 issues.
The sample contains 20 distinct problems. No tuning took place between rounds.

The [driver](../../../campaign/README.md#larger-seeded-backlogs) ran
on macOS arm64 with Python 3.12.16, Codex CLI 0.179.0 and
`gpt-6.1-terra` at medium effort. Each model session had 180 seconds.
The previous planner and queue used the archived release-mode binary
from `d175d3c`. The new binary was built from `0de491d` plus the local
changes. The [archive](results.json) contains the binary hashes,
schedule, groups, check results, timings, patch digests, usage and
queue counts. Solo and the previous queue received the same per-issue
requests as the new build, without its source block. Both queues used
four slots. All arms used the same worker permissions, instructions,
grader and gate wrapper.

The timer includes export, planning, dispatch, integration and grading.
Build, dependency installation, qualification, preflight and human review
are excluded. Human review time was unmeasured. The repository's rates
per million uncached input, cached input and output tokens were $0.50,
$0.05 and $3.00. Estimates exclude local compute and may differ from
billing. No prices were fit to these results.

The seeded base had to fail every public, hidden and independent check.
The clean reference had to pass all three. The timed grader also
required in-scope changes and upstream controls. Toolz ran six common
tests plus 141 final tests with one Python-version skip. Funcy ran 29
common tests and a 30-test final selection including the decorator
regression. An earlier model-free rehearsal forced one omission per
backlog. All six trials recovered on retry and reproduced the exact
reference trees. Rehearsal timings are excluded.

Recompute the timed table from the repository root.

```sh
uv run --offline --no-project python -B bench/campaign/report.py \
  bench/results/2026-12-22/context-batching/results.json --usd-per-million 0.50 0.05 3
```
