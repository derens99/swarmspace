# Does counterexample-guided repair help Luna on 20 Boltons tasks?

**Challenge finished 36.6% sooner and used 9.2% fewer weighted tokens.
The pilot's advantage on withheld cases disappeared.** Both arms passed
37/45 withheld cases. Challenge solved one more task overall, 16/20
against 15/20. On the 17 additions both solved 15. The extra fix came
from traceback parsing, one of the three previously studied problems.

Use this as evidence for faster review and for catching some bad patches.
The run gives little evidence of a general improvement in correctness.
If we count only patches that each command accepted and that passed
independent grading, both delivered **15 correct fixes**.

## Matched results

Each arm used four GPT-6 Luna medium calls per issue, with identical
limits of 360 seconds and 4,000,000 weighted token units. All 40 runs
finished within both limits. Ordinary Luna implemented a fix and reviewed
it three times. Challenge ran two editors and a property author concurrently,
then a synthesis. Each arm started from the same clean base per issue.
We alternated which went first and froze all submissions before grading.

A complete fix passes the 340 existing tests, its public example and
the entire withheld group. The primary comparison grades each command's
selected patch even if the command rejected it. Generated cases and
command acceptance are separate measures.

| Measure | Ordinary Luna | Challenge |
| --- | ---: | ---: |
| Complete fixes | 15/20 | 16/20 |
| Complete fixes on the 17 additions | 15/17 | 15/17 |
| Public examples passed | 19/20 | 19/20 |
| Existing tests passed across selected patches | 6,800/6,800 | 6,800/6,800 |
| Withheld cases passed | 37/45 | 37/45 |
| Generated cases passed | 17,680/20,197 | 19,549/20,197 |
| Complete fixes also passing every generated case | 14/20 | 15/20 |
| Patches accepted by the command | 19 | 16 |
| Accepted patches that failed independent grading | 4 | 1 |
| Complete fixes rejected by the command | 0 | 1 |
| Model calls | 80 | 80 |
| Total time through patch selection | 1,568.64 s | 994.62 s |
| Median time per task | 76.51 s | 49.13 s |
| Weighted token units | 13,262,781 | 12,041,967 |
| Estimated model cost at the fixed benchmark rates | $0.13263 | $0.12042 |
| Estimated model cost per complete fix | $0.00884 | $0.00753 |

Challenge finished faster on all 20 tasks and used fewer weighted tokens
on 15. Parallel calls contribute to the time saving. The token estimates
exclude adapter development, local computation and independent grading.
The first ordinary submission alone scored 15/20 and 35/45 in 20 calls
at 3,865,041 units. That is a cheaper reference within the ordinary arm.

Only three pairs differed on complete fixes. Challenge won two, ordinary
won one, both solved 14, and neither solved three. The two-sided exact
paired sign test gives p = 1.00. One run per issue on one repository leaves
substantial uncertainty. Thousands of generated inputs do not increase
the number of independent task comparisons.

## Where the outcomes changed

- **B03, traceback anchors.** Both challenge editors passed one of two
  withheld cases. The synthesis passed both. It also passed all 1,947
  generated inputs, including 1,297 that both editors missed.
  This was the only selected synthesis and the only complete fix beyond
  both editors. Ordinary Luna stayed at 1/2 through three reviews.
- **B09, complement sets.** Ordinary Luna's first submission passed. The
  first review introduced a failure that survived two more reviews and
  all 2,024 generated checks. Both challenge editors passed. Their
  synthesis failed the public example and broke 500 generated cases.
  Keeping editor A preserved the fix. The public gate alone could have
  blocked this synthesis.
- **B07, floating-point ranges.** Ordinary Luna passed all four withheld
  checks. The challenge selector chose A on a tie. B and the synthesis
  would each have passed all four. The adapter allowed small rounding
  differences, so it missed an exact mismatch between eager and lazy
  sequences. All three passed the same 1,936 generated inputs.
- **B18, spooled streams.** Ordinary Luna passed 4/6 withheld cases and
  challenge passed 3/6. Both missed the same number of generated cases
  (580). Challenge correctly declined its patch. The stream improvement
  from the [pilot](../luna-challenge/README.md) did not repeat.

On fresh runs of B03, B05 and B18, each arm passed 5/10 withheld cases.
The pilot had scored 4/10 for ordinary and 7/10 for challenge. The fresh
runs used the wider existing suite and new generated batches. On the 17
additions both arms passed 32/35 withheld cases. Removing B03 alone from
the full run also removes the generated-case advantage. Ordinary passed
six more generated cases across the other 19 tasks.

## What the verifier caught and missed

Challenge accepted one incomplete fix (B07). Ordinary accepted four
(B03, B06, B09 and B18). Challenge also rejected B04, which passed the
withheld Pearson test. Both arms returned type 4 for two generated
inputs where the upstream reference returned type 5. The rejection
therefore flags a discrepancy beyond the independent score.

The upstream reference passed every existing, public and withheld check
but missed 1,730 generated cases on B03 and 16 on B06. Those adapters
impose extra requirements on normalized rendering and short headers.
A generated failure deserves investigation even when a reference exists.

Editor A was selected 18 times, B once and synthesis once. Seven property
proposals were valid. A local grid supplied checks even when a proposal
was unusable. Of 1,826 disagreements, the selected patch matched the
adapter's expectation on 1,780. Tracebacks account for 1,730 of those.
Two incorrect answers can disagree, and resolving a disagreement can
mean retaining an editor's already correct answer.

The most useful follow-up is to check exact agreement between equivalent
APIs where the task requires it, then test the revised selector on fresh
issues. B07 and B18 both had a better withheld result available from
editor B. The withheld scores were unavailable at selection time.

## Every paired submission

O is ordinary Luna and C is challenge. The middle columns count generated
**misses** on the same inputs. The last two columns give elapsed seconds.
Only B05 failed the public example in either arm.

| Issue | O withheld | C withheld | O misses | C misses | Inputs | C pick | O sec | C sec |
| --- | ---: | ---: | ---: | ---: | ---: | --- | ---: | ---: |
| B01 Constant backoff | 1/1 | 1/1 | 0 | 0 | 2,016 | A | 91.5 | 49.5 |
| B02 Plurals ending in x | 1/1 | 1/1 | 0 | 0 | 120 | A | 62.9 | 31.3 |
| B03 Traceback anchors | 1/2 | 2/2 | 1,875 | 0 | 1,947 | synthesis | 74.4 | 66.9 |
| B04 Pearson classification | 1/1 | 1/1 | 2 | 2 | 2,015 | A | 61.7 | 44.9 |
| B05 US timezone folds | 0/2 | 0/2 | 60 | 50 | 1,960 | B | 106.3 | 65.5 |
| B06 Table rendering | 2/4 | 2/4 | 0 | 16 | 120 | A | 103.8 | 53.8 |
| B07 Floating-point ranges | 4/4 | 3/4 | 0 | 0 | 1,936 | A | 87.1 | 61.0 |
| B08 Bits length | 1/1 | 1/1 | 0 | 0 | 231 | A | 71.8 | 35.1 |
| B09 Complement sets | 0/1 | 1/1 | 0 | 0 | 2,024 | A | 108.1 | 48.8 |
| B10 BarrelList slices | 1/1 | 1/1 | 0 | 0 | 2,016 | A | 76.6 | 51.0 |
| B11 Query decoding | 1/1 | 1/1 | 0 | 0 | 441 | A | 56.9 | 35.6 |
| B12 One-shot dictionary input | 1/1 | 1/1 | 0 | 0 | 132 | A | 82.0 | 40.8 |
| B13 Empty names | 8/8 | 8/8 | 0 | 0 | 36 | A | 65.9 | 48.5 |
| B14 GUID lengths | 1/1 | 1/1 | 0 | 0 | 56 | A | 48.2 | 33.4 |
| B15 Negative bit indices | 1/1 | 1/1 | 0 | 0 | 2,028 | A | 55.1 | 36.2 |
| B16 IndexedSet updates | 4/4 | 4/4 | 0 | 0 | 676 | A | 63.2 | 43.1 |
| B17 Zero-IQR histograms | 1/1 | 1/1 | 0 | 0 | 260 | A | 91.8 | 57.5 |
| B18 Spooled streams | 4/6 | 3/6 | 580 | 580 | 1,957 | A | 100.8 | 70.2 |
| B19 Exception causes | 1/1 | 1/1 | 0 | 0 | 16 | A | 84.1 | 60.2 |
| B20 File rotation | 3/3 | 3/3 | 0 | 0 | 210 | A | 76.5 | 61.4 |

## Audit

The [protocol](protocol.md) describes scoring, controls, budget accounting
and live reproduction. The [archive](results.json) includes the frozen
plan, meters, file hashes, all 140 candidate scores and controls. The
grader replayed 67 distinct candidate contents across the 20 issues,
sharing results for identical contents within an issue. Run the
[offline audit](audit.py) from the repository root without a model call.

```sh
uv run --offline --no-project python -B bench/results/2026-12-18/luna-challenge20/audit.py
```
