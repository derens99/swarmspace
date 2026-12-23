# Grouped repairs with matched worker controls

Swarmspace verified 60/60 fixes and delivered **1.23× solo throughput**.
Solo Codex also verified 60/60 and had the lowest estimated model cost.
Swarmspace cost **22.5% more per verified fix** than solo. Neither the
2× throughput goal nor the lower cost goal was met.

| Workflow | Verified | Seconds | Verified/min | Est. USD/fix | Est. USD total | Calls |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Solo Codex | 60/60 | 572.42 | 6.289 | 0.003641 | 0.21848 | 15 |
| Parallel script | 57/60 | 545.78 | 6.266 | 0.008297 | 0.47291 | 60 |
| Swarmspace | 60/60 | 465.49 | 7.734 | 0.004461 | 0.26765 | 30 |

Each project ran three times in rotated order. Each cell below gives
verified attempts and total elapsed seconds over those three rounds.

| Project | Solo Codex | Parallel script | Swarmspace | Swarmspace groups |
| --- | ---: | ---: | ---: | --- |
| Click | 12 · 151.35 | 12 · 95.89 | 12 · 111.99 | echo + sentinel, deprecated + metavar |
| Marshmallow | 12 · 98.07 | 9 · 142.23 | 12 · 90.53 | nullable + enum + required, labels |
| Packaging | 12 · 106.92 | 12 · 68.91 | 12 · 79.06 | build + license, separator + lock |
| Platformdirs | 12 · 138.03 | 12 · 162.48 | 12 · 97.90 | drive, bare + carriage + linebreak |
| sqlparse | 12 · 78.05 | 12 · 76.28 | 12 · 86.01 | trigger + spaces, ordering + extension |

## How much did grouping buy?

The planner reduced 60 issue assignments to 30 sessions. All 30 groups
landed without conflicts or rejections. Swarmspace beat solo on elapsed
time in 11 of 15 pairs, and the median pair had 1.06× solo throughput.
Swarmspace and the script each finished first seven times. Solo finished
first once. Solo beat Swarmspace on sqlparse in all three rounds.

The same worker sandbox denied nine commands across five project rounds.
Seven were in solo sessions. One combined several edits and a local check.
Every session eventually ran the helper successfully. The only three
pairs where Swarmspace was both faster and cheaper than solo all contained
denied solo commands. As a sensitivity check, excluding every project
round with **any** denial leaves ten matches. On these, Swarmspace took
299.38 seconds versus solo's 319.42, **1.07× throughput at 36.6% higher
cost per fix**. This subset is descriptive. Exclusions after observing
worker behavior cannot isolate the effect of sandbox denials.

## What the checks established

Every public example, scope check and selected upstream suite passed.
The script missed Marshmallow's explicit rejection of null with
`allow_none=False` in all three rounds. Both the withheld example and the
new independent check caught it. This was one repeated defect. No additional
defect was unique to the new checks. Workers saw neither set of results.

The [campaign driver](../../../campaign/README.md) gives every worker
the same instructions, checkout permissions, public examples per issue,
`sh .swarm/accept` helper and 180-second session limit. Solo gets one
session per backlog, the script gets one per issue and Swarmspace gets
one per planned group. All workflows can retry unfinished public checks
once. No live retry was necessary. The forced failure in reference replay
exercised splitting a failed group and preserving the accepted tip.

Before dispatch, each of the 20 fixed [boundary checks](../../../campaign/verification.py)
had to fail on its base and pass on the upstream reference. Every timed
trial ran `swarm verify --independent` on fresh base and candidate
checkouts. The checks are trusted, separately supplied specifications.
There was no extra model call for grading. A verified fix requires all
three examples plus a passing suite and in-scope paths. Time includes
source export, planning, integration and grading. Qualification, sandbox
preflight and human review are excluded. Human review was unmeasured.

## Usage and the next experiment

| Workflow | Input tokens | Cached subset | Output tokens |
| --- | ---: | ---: | ---: |
| Solo Codex | 1,887,479 | 1,723,449 | 16,764 |
| Parallel script | 4,403,191 | 4,038,479 | 29,544 |
| Swarmspace | 2,460,269 | 2,261,799 | 18,442 |

All 105 calls reported usage. Estimated model cost across the comparison
was **$0.959**, using the [repository rates](../../../../crates/swarm-queue/src/cost.rs)
of $0.50, $0.05 and $3.00 per million uncached input, cached input and
output tokens. Estimates exclude local compute and human time. Account
allowance consumption and actual billing cannot be inferred from them.

At 60 verified fixes the 2× goal requires at most **286.21 seconds** and
lower cost requires less than **$0.21848**. That means cutting elapsed
time by 38.5% and estimated cost by over 18.4% from this run. Even removing
all 59.78 seconds of Swarmspace grading would leave 405.71 seconds.
The next experiment should keep verification and test whether a second
worker earns its cost. Start with one worker when the estimated work is
small, and open another only for disjoint work with enough time savings
to cover repeated context and integration. Choose the rule on separate
projects and evaluate it on unseen backlogs.

These are three repetitions of 20 small published Python issues.
The [previous run](../campaign-recheck/README.md) used different prompts,
worker controls and grading. This comparison cannot isolate grouping
from those changes or establish a general speedup.

## Reproduce the totals

The [archive](results.json) contains the schedule, build hashes, group
membership, scores, timings, per-call usage, queue counters and patch
digests. The run started December 21 and finished December 22 local time
on macOS arm64 with commit `d175d3c`, Python 3.12.16, Codex CLI 0.179.0
and `gpt-6.1-terra` at medium effort.

```sh
uv run --offline --no-project python -B bench/campaign/report.py \
  bench/results/2026-12-21/campaign-adaptive/results.json --usd-per-million 0.50 0.05 3
```
