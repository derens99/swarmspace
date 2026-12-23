# Worker effort, cost and throughput on Toolz and Funcy

**No configuration doubled verified throughput at lower cost.** The queue
delivered 1.15–1.18× the throughput of each matched solo workflow and
used 76–99% more estimated credits per verified fix. Switching from solo
Terra medium to a Luna high queue cut the cost per verified fix by about
67% but reduced throughput by 9.5%.

## Three live rounds

Each pair used the same first-pass and retry policy. The hybrid used
Luna high first and reserved Terra high for unresolved work. None of the
48 trials needed a public retry, so both hybrid rows are additional Luna
high measurements. The difference between hybrid and Luna high illustrates
run-to-run variation. It gives no evidence of a benefit from escalation.

| Policy | Workflow | Verified | Seconds | Calls | Retries | Credits | Credits/fix | Fixes/min | vs matched solo |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| luna-high | solo | 58/60 | 259.15 | 6 | 0 | 0.409 | 0.0070 | 13.43 | 1.000× |
| luna-high | swarm | 59/60 | 224.46 | 15 | 0 | 0.829 | 0.0141 | 15.77 | 1.174× |
| terra-low | solo | 57/60 | 196.78 | 6 | 0 | 2.904 | 0.0510 | 17.38 | 1.000× |
| terra-low | swarm | 57/60 | 170.49 | 15 | 0 | 5.106 | 0.0896 | 20.06 | 1.154× |
| terra-medium | solo | 57/60 | 196.20 | 6 | 0 | 2.411 | 0.0423 | 17.43 | 1.000× |
| terra-medium | swarm | 57/60 | 171.33 | 15 | 0 | 4.238 | 0.0744 | 19.96 | 1.145× |
| hybrid | solo | 59/60 | 264.53 | 6 | 0 | 0.466 | 0.0079 | 13.38 | 1.000× |
| hybrid | swarm | 57/60 | 216.74 | 15 | 0 | 0.804 | 0.0141 | 15.78 | 1.179× |

Solo Terra medium delivered 17.43 verified fixes per minute at 0.0423
credits per fix. The target against this baseline was 34.86 per minute
at less than 0.0423 credits per fix. Terra low had the fastest queue by
a narrow margin. Terra medium delivered the same 57 fixes within one
second of Terra low and used 17% fewer credits. Solo Luna high was the
cheapest workflow.

The [archive](results.json) includes the plan, per-call token counts,
checks, wall times, worker durations, patch digests and Git tree IDs.
All 84 calls reported usage, for an estimated 17.17 standard credits.
All 60 queue workers landed their groups without conflicts. Every workflow
passed the public examples, withheld examples and upstream test suites.
The independent assertion on Funcy's `second` accounted for every miss.
It requires the second key when iterating a mapping. Indexing by key
instead returns a value. This check was frozen before the run and kept
out of worker context and retry decisions.

## Separate retry exercise

In a [live Toolz recovery test](recovery.json), a temporary runner returned
exit code 73 after the Luna high worker for `values`, `keys` and `default`
completed successfully. The queue retained the other five fixes. The
campaign driver detected three unfinished issues on the accepted branch
and dispatched three individual Terra high retries. All three landed and
the result passed 8/8 with the exact reference tree. This tests recovery
from a lost submission. It does not measure whether Terra can correct
Luna's reasoning errors.

The five calls used an estimated 1.502 credits, including 1.396 for
the retries. The run took 71.14 seconds while a separate verification
job was running on the host. It is excluded from all paired results.

## Where the time went

For each backlog, take the longest worker duration among the landed
groups. Summing those durations estimates the time required even if
all workers started together and integration and grading took no time.
The remainder includes setup, staggered starts, gates and integration.
The last column holds the verified count fixed and uses the corresponding
solo workflow as the baseline.

| Queue | Total seconds | Longest workers | Final grading | Remainder | Seconds allowed for 2× |
|---|---:|---:|---:|---:|---:|
| Luna high | 224.46 | 150.37 | 48.19 | 25.91 | 131.81 |
| Terra low | 170.49 | 96.03 | 47.46 | 27.00 | 98.39 |
| Terra medium | 171.33 | 97.03 | 47.34 | 26.96 | 98.10 |
| Hybrid | 216.74 | 143.75 | 47.60 | 25.39 | 127.78 |

The Luna workers alone exceeded the target. Terra medium would leave
just over one second across six backlogs for everything else. A useful
next comparison would measure longer, independent tasks where a single
session cannot finish an entire backlog in a handful of commands. Keep
the grading and a solo control with the same model and source context.

## Method

Three rounds repeated the same eight Toolz and twelve Funcy seeded
regressions. The 60 opportunities per row represent 20 distinct issues.
The [campaign protocol](../../../campaign/README.md#compare-worker-effort-and-retry-cost)
rotated the policy order and reversed each pair's order across projects.
Each solo session received the whole backlog. Swarmspace grouped Toolz
into two and Funcy into three tasks on four slots and supplied the
queue's bounded source excerpts. The comparison includes that context
difference. All trials included export, dispatch, integration and grading.
Human review, qualification and setup of the benchmark environment were
excluded. Other work on the host and provider latency were uncontrolled.

The run used macOS arm64, Python 3.12.16, Codex CLI 0.179.0 and the
[context-batching build](../context-batching/README.md) with identical
binary hashes. Both expanded Funcy checks were active. The model-free
preflight rejected a shared temporary directory because the sibling
marker was readable. A private home directory passed before live dispatch.

[Standard Codex pricing](https://help.openai.com/en/articles/12642688-chatgpt-rate-card-for-plus-pro-and-business)
on December 22, 2026 gave rates of 2.5, 0.25 and 12.5 credits per million
uncached input, cached input and output tokens for Luna. Terra used
25, 1.25 and 125. These are estimates and exclude local compute. The
earlier study used different USD assumptions. To reproduce the table
from the repository root, run

```sh
uv run --offline --no-project python -B bench/campaign/effort_report.py bench/results/2026-12-22/effort-matrix/results.json
```
