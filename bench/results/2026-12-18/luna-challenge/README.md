# Do counterexamples help Luna repair code?

**The challenge arm passed 7 of 10 withheld cases, compared with 4 for
ordinary self-review. Neither arm produced a patch that passed every
available check on any of the three tasks.** The strongest evidence for
keeping the experiment is the stream repair. Two implementations passed
2 of 6 withheld cases each. Their synthesis passed 5 of 6.

This was one matched run on each of three previously studied Boltons
issues. Both arms used four GPT-6 Luna medium calls per task and the
same time and cost ceilings. The ordinary arm spent its three additional
calls on self-review. The challenge arm ran two editors and a property
author concurrently, then one synthesis. The table scores the selected
patches, including those withheld from acceptance.

| Measure across three tasks | Ordinary | Challenge |
| --- | ---: | ---: |
| Passed the public example | 2/3 | 2/3 |
| Existing tests on selected patches | 267/267 | 267/267 |
| Withheld cases | 4/10 | 7/10 |
| Tasks passing existing, public and withheld checks | 0/3 | 1/3 |
| Generated cases | 3,310/5,808 | 4,030/5,808 |
| Tasks passing all four checks | 0/3 | 0/3 |
| Submission wall time | 333.53 s | 223.62 s |
| Weighted token units | 2,408,252 | 2,517,439 |
| Estimated model cost | $0.02408 | $0.02517 |

The challenge runs took **33% less wall time** in total and used **4.5%
more weighted tokens**. Concurrent calls help explain the timing. This
comparison cannot separate the effect of parallelism from the effect of
counterexamples. As a lower-budget reference, ordinary Luna's first
submissions passed 4/10 withheld cases and 3,300 generated cases in
112.0 seconds of model sessions at an estimated $0.00725. The first
submissions are part of the ordinary arm.

## What changed

| Task | Withheld, ordinary → challenge | Generated, ordinary → challenge | Disagreements resolved | Challenge decision |
| --- | ---: | ---: | ---: | --- |
| B03 traceback anchors | 0/2 → 2/2 | 72 → 216 of 1,944 | 0 of 0 | Rejected synthesis |
| B05 timezone folds | 0/2 → 0/2 | 1,870 → 1,870 of 1,920 | 480 of 490 | Rejected B |
| B18 spooled streams | 4/6 → 5/6 | 1,368 → 1,944 of 1,944 | 648 of 648 | Accepted synthesis |

**B03 exposed a shared mistake.** Both editors lost horizontal offsets.
The synthesis fixed 144 cases and passed both upstream tests. All 1,728
nonzero-margin examples still failed normalized rendering. The upstream
reference failed those cases too. A leading space survives on the exception
line. Requiring exact normalized output is stronger than the upstream
assertions, which focus on alignment. That assumption needs review before
using this adapter as a release gate.

**B05 showed why a high pass rate can mislead.** The unchanged base passed
1,890 generated cases, more than either selected fix. Most sampled times
were unaffected by the bug. B improved on A but failed the public fold
example. The synthesis tied B. Both selected patches failed both private
tests. Resolved disagreements count the selected patch matching the
independent answer. They do not all represent new repairs by synthesis.

**B18 exposed a blind spot.** The synthesis corrected all 850 cases both
editors missed. It also preserved the passing cases. The adapter covered
relative backward seeks. The withheld test also exercised a negative
absolute destination. The accepted patch lacked that check. A green
generated grid cannot justify automatic publication.

## What the experiment measured

All three live challenge runs used the local generator. The B03 property
author returned an empty array. B05 supplied seven axes for a six-axis
domain. B18 proposed four laws on the same grid and triggered the
original expansion limit. The comparison supports further tests of local
checking and targeted synthesis. It does not establish that model-generated
properties helped. Generated counts are correlated variations, not independent
observations. These experiments used handwritten task adapters and a cold
regression corpus. They do not estimate the benefit of memory over time.

## Replay after correcting the input limit

The original limit counted the same 1,440 inputs four times. We changed
the coordinator to count distinct inputs and replayed the author's
original proposal against the three frozen B18 patches. All three file
hashes matched. The [replay](stream-replay.json) added 480 cases beyond
the local grid. The synthesis passed 2,424/2,424 and resolved 808/808
observed differences. None of the added inputs exercised absolute seeks.
This replay did not call Luna or change the measured comparison.

See the [protocol and rerun instructions](protocol.md), [frozen results
with example failures](results.json) and [offline audit](audit.py).
