# Does a larger Luna team solve more issues?

**Four ordinary workers submitted the batch fastest. Solo used the fewest
weighted units per verified fix. Every configuration fully solved
the same two of six issues in each run.** The collective workflow increased
coordination and model calls without a gain in complete fixes here.

We ran `gpt-6-luna` at medium reasoning on six historical Boltons issues,
twice per configuration, plus two pilots. The ten scored submissions used
58 model calls. Each started from the same commit, with the same issue
examples, existing project tests and one opportunity to repair public
failures. We froze each submission before running 16 withheld upstream
regression tests. The project gate passed on every submission.

## Scored runs

| Setup | Batch seconds, both runs | Mean seconds | Model calls | Public /12 | Withheld tests /32 | Complete issues /12 | Weighted units per complete issue |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Solo | 121.22, 89.23 | 105.2 | 4 | 10 | 13 | 4 | 386,644 |
| Ordinary, 2 slots | 99.47, 72.07 | 85.8 | 7 | 11 | 15 | 4 | 574,992 |
| Ordinary, 4 slots | 69.45, 36.67 | 53.1 | 11 | 12 | 18 | 4 | 660,898 |
| Collective, 2 slots | 288.98, 148.04 | 218.5 | 18 | 11 | 16 | 4 | 705,872 |
| Collective, 4 slots | 135.04, 110.65 | 122.8 | 18 | 11 | 17 | 4 | 857,874 |

Times include unfinished submissions. Calls and outcomes are totals across
both runs. Each complete issue required a passing public check and every
withheld test for that issue, within the scope, gate, time and usage limits.
The usage proxy weights fresh input, cached input and output by 10, 1 and
50 respectively. It does not measure a bill. Four ordinary slots took
about 50% less time than solo and used 71% more weighted units per fix.
Four collective slots used 30% more per fix than four ordinary slots.

## Where the teams got stuck

All runs solved constant-factor backoff and pluralization. Four ordinary
workers passed all six public checks twice. On both attempts they passed
only one of two withheld traceback tests, one of two time conversion tests,
two of four table tests and three of six spooled I/O tests. The visible
examples left important behavior unspecified. The ordinary team's gain
from 13 to 18 individual tests over solo did not finish another issue.

**Five of the 16 regressions failed on all ten scored submissions.** These
covered traceback anchors, setting the fold when converting from UTC,
padding short table headers, flushing a buffered writer and rolling over a
buffer based on byte count. That leaves at least one shared failure in
each of the four unsolved issues. Even picking the best submitted version
of each file with the benefit of the withheld scores would have yielded
only two complete fixes. A new implementation or repair was needed.

The collective coordinator ran two independent assessors and six scoped
editors per batch, then assigned repairs where eligible. Both slot counts
used nine model calls per scored batch. The assessors disagreed on 16 of
24 first-pass public outcomes. Three of those 16 checks failed. The two
assessors predicted 4 and 14 outcomes correctly respectively. Always
predicting success would have scored 20. Assessments consumed 517,308
weighted units, about 8% of collective usage. The history recorded prior
misses on time conversion and tables, but only public results were available
to guide the next run. A useful follow-up would ask an independent worker
to supply a reproducible failing example before spending a repair call.

## Limits

- These are repeated runs on six selected issues from one Python library
  using one model. They do not establish a general scaling law, a winning
  model combination or the separate effect of each collective feature.
- Slots cap concurrency. Memory pressure lowered the worker target to one
  during three collective runs. A benchmark broker socket problem delayed
  the 288.98 s submission. We kept it in the mean. After isolating sockets,
  the two-slot repeat took 148.04 s and still solved the same two issues.
- The two pilots took 97.66 s and 84.47 s. They exposed a dispatch race
  that was fixed before scoring collective runs. Both solved the same two
  issues. Their public history was retained and their timings and usage
  are excluded from the table.

See the [protocol and reproduction steps](protocol.md), [driver](../../../protocols/collective.py),
[per-run results](results.json), [offline audit](audit.py) and
[collective goal guide](../../../../docs/goal-sessions.md#collective-goals).
