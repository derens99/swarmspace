# Multi-file work with Luna high and Terra high retries

**The best follow-up reached 1.45× solo Terra medium's throughput
at 77% lower estimated cost per verified feature.** On the larger
Orders package it reached 1.89×. No configuration sustained 2× at
lower cost across the two projects. The baseline matters. Compared
with solo Luna high, the same follow-up was 1.49× as fast and cost
89% more per verified feature.

## Pairing dependent files

In a [separate two-round follow-up](chains.json), each Luna high worker
implemented eight features in two files. It received one prerequisite
module and its dependent module together. For example, the inventory
worker owned both stock calculations and the supply functions using
them. This let all groups run in one wave with no conversation handoff.
The queue kept source excerpts, local acceptance, independent verification
and the same Terra high retry policy. No worker needed a second dispatch.

| Workload | Verified | Calls | Seconds | Features/min | Credits/feature | Throughput vs solo Terra | Cost change |
|---|---:|---:|---:|---:|---:|---:|---:|
| Booking | 32/32 | 4 | 79.25 | 24.23 | 0.0055 | 0.94× | −76% |
| Orders | 64/64 | 8 | 92.46 | 41.53 | 0.0059 | 1.89× | −77% |
| Both | 96/96 | 12 | 171.72 | 33.54 | 0.0058 | 1.45× | −77% |

Orders needed at most 87.51 seconds to double solo Terra's throughput
and took 92.46. Its two queue runs took 47.88 and 44.59 seconds. The
corresponding solo Terra times were 116.39 and 58.63 seconds. The
individual ratios were 2.43× and 1.32×. Across both projects 2× required
124.62 seconds, a further 27% cut in elapsed time. All 12 calls received
source excerpts, ran acceptance successfully and recorded zero sandbox
denials. This policy was selected after seeing the main results and
compared with the earlier solo trials. Test it on fresh work before
changing the default planner.

## Matched comparison

The fastest queue in the original experiment started fresh conversations
and omitted source excerpts. It delivered **1.06× solo Terra medium's
verified throughput at 58% lower estimated cost per verified feature**.
With session reuse and source excerpts, the queue delivered 0.77× at 46%
lower cost. The two queues shared the same planner, dynamic concurrency,
four slots, acceptance checks and parallel grader.

Each row covers two rounds of Booking (16 features, four modules) and
Orders (32 features, eight modules). Half of each project's features depend
on another module. All Luna workflows used high effort and reserved Terra
high for unfinished public work. Solo Terra used medium effort throughout.

| Workflow | Verified | Seconds | Calls | Retries | Resumes | Source excerpts | Credits | Credits/fix | Fixes/min |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| solo-luna | 95/96 | 252.99 | 4 | 0 | 0 | 0 | 0.290 | 0.0031 | 22.53 |
| solo-terra | 96/96 | 249.23 | 4 | 0 | 0 | 0 | 2.393 | 0.0249 | 23.11 |
| cold | 96/96 | 235.86 | 24 | 0 | 0 | 0 | 0.999 | 0.0104 | 24.42 |
| persistent | 95/96 | 320.85 | 24 | 0 | 12 | 24 | 1.272 | 0.0134 | 17.77 |

**Relative to solo Luna**, the fresh-session queue delivered 1.08× throughput
at 3.41× the cost per verified feature. The persistent queue delivered 0.79×
at 4.39× the cost. Model choice accounts for much of the apparent saving
against solo Terra.

| Workload | Solo Luna | Solo Terra | Fresh queue | Persistent queue |
|---|---:|---:|---:|---:|
| Booking, verified | 31/32 | 32/32 | 32/32 | 31/32 |
| Booking, seconds | 100.23 | 74.21 | 111.14 | 138.90 |
| Orders, verified | 64/64 | 64/64 | 64/64 | 64/64 |
| Orders, seconds | 152.76 | 175.02 | 124.72 | 181.95 |

On Orders alone the fresh-session queue reached 1.40× Terra's throughput
at 61% lower cost. The two individual speed ratios were 1.98× and 0.89×.
Solo Terra took 116.39 seconds with two sandbox denials, then 58.63 seconds
with none. Both runs passed every check. Two trials provide little evidence
for a stable speedup.

All 56 calls ran their public acceptance helper successfully. Both misses
were the same hidden tie case for Booking's `longest` in round two.
No public retry triggered. This campaign measures first-pass behavior.
The [earlier recovery exercise](../effort-matrix/README.md#separate-retry-exercise)
tested the handoff after a simulated failure on a smaller project.

## Verification

The [16 saved trials](results.json) include the four concurrent grading
intervals and one later serial recheck per tip. Every serial check map
matched its parallel counterpart. The four lanes took **96.43 seconds**
in total versus **235.15 seconds** serially, or 2.44× grading throughput.
The later serial runs were outside the live timer and may benefit from
warm caches. Final verification accounted for 24.12 of the persistent
queue's 320.85 seconds. Even removing all 24.12 seconds leaves the queue
slower than both solo baselines.

## Follow-up with an explicit checkout on resume

In the original persistent runs all 12 dependent workers reused their
parent conversations. The CLI recorded the earlier working directory for
all 12. The resumed workers encountered 30 sandbox denials in total.
Their public acceptance checks eventually passed. Fresh queue workers
had zero denials. Both session reuse and source excerpts changed together,
so this comparison cannot isolate the effect of either one.

The [follow-up](explicit.json) supplied the current checkout with
`codex exec -C` and in the resumed prompt. All six resumed conversations
recorded the correct directory. There were zero sandbox denials and
48/48 features passed. Booking took 58.07 seconds and Orders took 70.77.
The total was 128.84 seconds and 0.435 estimated credits. This single
additional round had no simultaneous matched control. The archive labels
these persistent trials `explicit` to distinguish them from the original
runs. Permissions were unchanged.

## Method and limits

The [protocol](../../../campaign/README.md#multi-module-luna-workers-with-terra-retries)
uses two synthetic Python packages with stubs and contract descriptions.
There are 48 distinct features. Public and withheld examples, a boundary
case and 16 generated inputs per feature supplement the project tests
and integration scenario. The comparison reverses workflow order on
the second round. Timing includes preparation, planning, model work,
integration and final grading. Qualification, serial rechecks and human
review are outside the live timer. Other host workloads, including an
overlapping campaign, and provider latency were uncontrolled.

The main comparison and both follow-ups used the same private release
build on macOS arm64 with Python 3.12.16 and Codex CLI 0.179.0. The
archives contain binary hashes and frozen check digests. The build
predates later checkout-directory changes in the working tree. The
original persistent arm may behave differently on a newer build.

Across 22 live trials the 80 calls used an estimated 5.94 credits under
the [standard Codex rate card](https://help.openai.com/en/articles/12642688-chatgpt-rate-card-for-plus-pro-and-business).
The plans store uncached input, cached input and output rates per million
tokens. These are estimates, excluding local compute. Codex reported
cumulative counters on resumed turns. For each confirmed resume the
report subtracts its parent's totals. The deltas matched the sum of
the corresponding per-request usage events for all 18 resumes. Counting
the original persistent turns twice would inflate the main persistent
estimate from 1.272 to 1.781 credits.

Recompute the tables from the repository root with

```sh
for file in results explicit chains; do
  uv run --offline --no-project python -B bench/campaign/hybrid_report.py \
    "bench/results/2026-12-22/hybrid-complex/$file.json"
done
```
