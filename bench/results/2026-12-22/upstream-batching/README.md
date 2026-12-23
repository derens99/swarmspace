# Dependency-aware batching in upstream repositories

**No project round doubled throughput at lower cost against either solo
baseline.** On the same nine backlogs, the Luna high queue verified 53/72
repairs. It delivered 0.66× solo Terra medium throughput at 59% lower
estimated credits per verified repair. Relative to solo Luna high, the
queue delivered 1.37× throughput at 57% higher unit cost. Terra medium
was fastest overall and passed every check. Solo Luna used the fewest
credits.

## Three rotating rounds

The planner formed the intended four pairs every time. All 36 paired
workers received source excerpts, and all 54 first-pass calls across
the three workflows ran local acceptance successfully. No public check
triggered a Terra high retry. Five sandbox denials occurred in solo Terra
runs. Neither Luna workflow had denials.

| Repo | Workflow | Verified | Seconds | Calls | Retries | Credits | Credits/fix | Fixes/min |
|---|---|---:|---:|---:|---:|---:|---:|---:|
| networkx | paired | 8/24 | 240.91 | 12 | 0 | 0.645 | 0.0806 | 1.99 |
| networkx | solo-luna | 0/24 | 257.82 | 3 | 0 | 0.321 | — | 0.00 |
| networkx | solo-terra | 24/24 | 228.98 | 3 | 0 | 2.568 | 0.1070 | 6.29 |
| werkzeug | paired | 24/24 | 185.70 | 12 | 0 | 0.620 | 0.0259 | 7.75 |
| werkzeug | solo-luna | 24/24 | 187.51 | 3 | 0 | 0.306 | 0.0127 | 7.68 |
| werkzeug | solo-terra | 24/24 | 146.02 | 3 | 0 | 1.679 | 0.0699 | 9.86 |
| jinja | paired | 21/24 | 156.93 | 12 | 0 | 0.541 | 0.0257 | 8.03 |
| jinja | solo-luna | 15/24 | 144.82 | 3 | 0 | 0.220 | 0.0147 | 6.21 |
| jinja | solo-terra | 24/24 | 149.10 | 3 | 0 | 1.752 | 0.0730 | 9.66 |
| All | paired | 53/72 | 583.53 | 36 | 0 | 1.806 | 0.0341 | 5.45 |
| All | solo-luna | 39/72 | 590.15 | 9 | 0 | 0.847 | 0.0217 | 3.97 |
| All | solo-terra | 72/72 | 524.10 | 9 | 0 | 5.999 | 0.0833 | 8.24 |

| Repo | Baseline | Throughput | Credits/fix change | Rounds at ≥2× and cheaper | Throughput by round | Baseline time / paired time |
|---|---|---:|---:|---:|---|---:|
| networkx | solo-luna | — | — | 0/3 | —, —, — | 1.07× |
| networkx | solo-terra | 0.32× | -24.7% | 0/3 | 0.71×, 0.00×, 0.00× | 0.95× |
| werkzeug | solo-luna | 1.01× | +103.0% | 0/3 | 1.03×, 0.98×, 1.02× | 1.01× |
| werkzeug | solo-terra | 0.79× | -63.0% | 0/3 | 0.63×, 0.99×, 0.73× | 0.79× |
| jinja | solo-luna | 1.29× | +75.4% | 0/3 | 0.91×, 0.70×, — | 0.92× |
| jinja | solo-terra | 0.83× | -64.7% | 0/3 | 1.25×, 0.57×, 0.69× | 0.95× |
| All | solo-luna | 1.37× | +57.0% | 0/9 |  | 1.01× |
| All | solo-terra | 0.66× | -59.1% | 0/9 |  | 0.90× |

## What changed the scores

- NetworkX's empty-graph behavior accounted for 16 disqualified repairs
  in the queue and 24 in solo Luna. Two public upstream tests failed on
  each of those submissions after all targeted examples passed.
- On Jinja the paired workers missed the hidden URL-encoding check in
  all three rounds. Solo Luna missed it twice. The third solo Luna run
  also missed the hidden import check and failed 30 upstream tests.
- Werkzeug had equal quality on all runs. The queue took 185.70 seconds,
  solo Luna 187.51 and solo Terra 146.02. On this workload grouping gave
  little time advantage over a single Luna call per backlog.

Ignoring the upstream suite veto for a sensitivity check, both Luna
workflows passed all three targeted checks on 69/72 repairs. Under that
weaker rule the queue reaches 1.01× solo Luna throughput. Its 1.37×
verified advantage comes mostly from avoiding two rejected submissions.
Even perfect quality at the queue's measured time would give 7.40
repairs per minute, below Terra's 8.24. At perfect quality, doubling
Terra would require reducing the total from 583.53 to 262.05 seconds.
Setup and final grading together used 79.80 seconds. The remaining
503.74 seconds went to planning, workers, queue gates and integration.

## Four fixed slots

Dynamic scheduling selected a width of three for all four pairs in every
main run. A separate follow-up allowed four concurrent workers with
dynamic scheduling off. This was one later round with no concurrent
solo control. The main results above exclude it.

| Repo | Workflow | Verified | Seconds | Calls | Retries | Credits | Credits/fix | Fixes/min |
|---|---|---:|---:|---:|---:|---:|---:|---:|
| networkx | paired | 0/8 | 51.93 | 4 | 0 | 0.227 | — | 0.00 |
| werkzeug | paired | 8/8 | 40.09 | 4 | 0 | 0.205 | 0.0256 | 11.97 |
| jinja | paired | 7/8 | 32.77 | 4 | 0 | 0.165 | 0.0236 | 12.82 |
| All | paired | 15/24 | 124.79 | 12 | 0 | 0.597 | 0.0398 | 7.21 |

The [fixed-slot run](fixed.json) finished in 124.79 seconds, 36% less
time than the dynamic queue's three-repository average of 194.51.
It repeated the NetworkX empty-graph and Jinja URL-encoding failures.
At 7.21 verified repairs per minute it still fell short of solo Terra.
Even a perfect 24/24 at that elapsed time would give 11.54 per minute,
or 1.40× Terra's pooled rate. Repeating the fixed setting with fresh
controls would help separate concurrency from timing variability.

## One targeted recovery

The [separate recovery](recovery.json) restored the exact failed paired
NetworkX submission from round two. We exposed the existing upstream
empty-graph requirement as a public example and confirmed that the
submission failed it. One Terra high call could change only the Euler
file. It recovered 8/8 including 269 passing upstream tests with nine
skips. No hidden or independent checks were shown to the worker.

Recovery added 28.38 seconds including reconstruction and regrading,
and 0.475 estimated credits. Counting the original submission, this
would cost 0.685 credits and 100.95 seconds versus solo Terra medium's
0.750 credits and 65.40 seconds that round. This is a diagnostic selected
after observing a failure. It leaves the [original scores](results.json)
unchanged. Moving relevant public regression tests into acceptance would
let the normal retry policy see failures like this one.

## Workload and scoring

These are controlled restorations in real Python repositories. Each backlog
removes eight function bodies from eight files. Workers see signatures,
docstrings, a short requested behavior and a public example. The benchmark
declares four helper-to-caller dependencies. Restoring all eight original
bodies reproduces the exact upstream Git tree. The 24 distinct repairs
repeat across rounds. The selected upstream tests cover the changed areas.
These tasks do not measure open-ended issue discovery or full-suite health.

| Pinned source | Tracked files | Examples of paired work | Selected tests on the reference |
|---|---:|---|---:|
| [NetworkX](https://github.com/networkx/networkx/tree/2acf1590f82757c01a57b81b8c5dfb79e60aa416) | 930 | BFS and descendants, connectivity and Eulerian graphs | 269 passed, 9 skipped |
| [Werkzeug](https://github.com/pallets/werkzeug/tree/6389612fd1ee1bd93579eed5026e8fd471d04abd) | 302 | Headers and cookies, URL encoding and routing | 416 passed |
| [Jinja](https://github.com/pallets/jinja/tree/15206881c006c79667fe5154fe80c01c65410679) | 117 | URL quoting and query strings, lexer and parser | 378 passed |

NetworkX warned that its optional loopback backend was unconfigured in
the source checkout. The same environment and selections applied to all
arms. See the [pinned cases and examples](../../../campaign/upstream_cases.py)
and [reproduction instructions](../../../campaign/README.md#dependency-pairs-in-upstream-repositories).

Each workflow ran first, second and third once per project. Paired runs
used the actual `swarm plan --group-checked` output, checked source excerpts,
fresh conversations and up to four dynamic slots. Each solo worker received
all eight issues at once. Luna high could hand unresolved public work to
Terra high once. Solo Terra medium stayed on Terra medium. Frozen boundary
checks, withheld examples and final tests never triggered automatic retries.
All three workflows used four overlapping final verification lanes.
Each repair must pass its public, hidden and independent boundary checks.
The entire submission must stay in scope and pass its control and selected
upstream suites. A failed suite costs all eight repairs. Elapsed time and
model credits still count.

Throughput divides total verified repairs by total elapsed minutes. Timing
includes per-trial setup, planning where applicable, model calls, integration
and final grading. Fetch, qualification, sandbox preflight and human review
are outside the timer. A dash means the comparison has a zero denominator
or no verified work on one side. Such rounds never count as target wins.
A raw time ratio above one means the queue finished sooner independent of
quality. This compares workflows against solo work. There is no live
file-only queue control from which to infer the contribution of batching
alone. Host load, provider latency and prompt caching were uncontrolled.

The private release build ran with Python 3.12.16 and Codex CLI 0.179.0.
The final planner also excludes oversized single tasks from pairing.
Replanning all three backlogs with the final build produced byte-identical
task files to the timed build, including checks and dependencies.
The archives retain binary hashes, frozen check digests, group membership,
per-call token usage and test outcomes. Estimates apply the
[standard Codex rates](https://help.openai.com/en/articles/12642688-chatgpt-rate-card-for-plus-pro-and-business)
per million uncached input, cached input and output tokens. They use
2.5, 0.25 and 12.5 credits for Luna and 25, 1.25 and 125 for Terra.
Across the 54 main calls, 12 fixed-slot calls and one recovery call,
estimated model usage totaled 9.72 credits. This excludes local compute
and human time.

Recompute the tables from the repository root with

```sh
for file in results fixed; do
  uv run --offline --no-project python -B bench/campaign/upstream_report.py \
    "bench/results/2026-12-22/upstream-batching/$file.json"
done
```
