# Can four Luna agents recover the missed Boltons fixes?

**The spooled I/O issue passed all six withheld tests on a repair replay.**
That result reused the first three agents' work and required a second
attempt at the fourth role. The original six-issue batches solved none of
the four hard issues. The other three hard issues remained open on replay.
A fresh confirmation on spooled I/O repeated the gain from three to five
withheld tests and missed the sixth. Total estimated token cost for all
50 Luna calls in this follow-up was **$0.11118**.

## Two six-issue batches

We gave one editor, two independent reviewers and a repair agent the
[same six historical issues](../collective/protocol.md). Each reviewer
could supply a new executable test per issue. The coordinator ran these
tests on fresh copies of the patch and repeated failures. The repair
agent received scoped evidence. At most two models ran simultaneously.

| Completed batch | Time to submission | Public examples | Withheld tests before → after | Complete issues before → after | Estimated USD |
| --- | ---: | ---: | ---: | ---: | ---: |
| First | 85.61 s | 3/6 | 5 → 5 of 16 | 2 → 2 | $0.01213 |
| Repeat | 115.10 s | 5/6 | 7 → 6 of 16 | 2 → 1 | $0.01065 |

The mean submission took 100.4 seconds and cost about 1.14¢. An issue
counts only if its public check, all relevant withheld tests and the
project gate passed in scope and within budget. The two completed batches
cost about 0.76¢ per verified issue across three successes. For context,
the [prior ordinary four-slot runs](../collective/README.md) averaged
53.1 seconds and four successes across the same 12 issue attempts.
They used a different division of labor. A separate interrupted attempt
stopped at a malformed reviewer reply and used $0.00807 before repair.

## One team per previously missed issue

The first focused round offered four roles per issue. Both the traceback
and time conversion runs ended after three calls without usable probes.
The four runs took 215.33 seconds in sequence, used 14 calls and cost
$0.02730. They passed seven of 14 withheld tests in total, up from six
before repair. No complete issue passed.

We then explicitly requested a compact test even if the code appeared
correct. All four runs reached the fourth agent. Each started from the
same original commit. These are separate submissions, each with its own
budget.

| Issue | Withheld tests before → after | Seconds | Estimated USD |
| --- | ---: | ---: | ---: |
| B03 Traceback anchors | 1 → 1 of 2 | 70.91 | $0.00916 |
| B05 Timezone folds | 1 → 1 of 2 | 74.47 | $0.00843 |
| B06 Irregular tables | 2 → 2 of 4 | 62.91 | $0.00775 |
| B18 Spooled I/O | 3 → 5 of 6 | 73.20 | $0.00850 |
| Total | 7 → 9 of 14 | 281.49 | $0.03384 |

**B18 shows where independent tests helped.** The public example was
already green. Two generated tests failed twice. After repair the
implementation passed the withheld buffered-writer flush and byte-count
rollover cases. Both failed on all ten scored submissions in the earlier
study. A seek before the start of a text stream still failed to raise
the required exception. The other three issues also remained incomplete.

## Repair replays

For the repeat batch we replayed all 12 probes on a byte-identical Git
tree. The original repair had broken B01. One test incorrectly expected
constant backoff to reach a larger target without raising an error. The
other reviewer had a passing test that expected the required exception.
The updated coordinator forwards both. With the revised prompt, Luna made
no edit, preserving B01 and B02 but leaving the other four open. That
extra call cost $0.00289.

We also held the first three roles fixed for each compact-test run. We
changed the repair instructions to require a local reproduction and an
assessment of each failure even if the public example passed. This is a
second repair from the **original editor's patch**. It does not build on
the previous repair. No withheld results or reference tests were supplied.

| Issue | First patch | Original repair | Revised repair | Extra call USD |
| --- | ---: | ---: | ---: | ---: |
| B03 Traceback anchors | 1/2 | 1/2 | 1/2 | $0.00209 |
| B05 Timezone folds | 1/2 | 1/2 | 1/2 | $0.00155 |
| B06 Irregular tables | 2/4 | 2/4 | 2/4 | $0.00217 |
| B18 Spooled I/O | 3/6 | 5/6 | **6/6** | $0.00235 |
| Total | 7/14 | 9/14 | 10/14 | $0.00816 |

Counting the editor and both reviewers for each challenge plus the new
repair calls gives $0.03299 for four separate teams across the four
hard issues. The actual challenge and replay spend was $0.04200 because
both repair attempts were metered.

For B18 the editor used $0.00235070, the reviewers $0.00245213 and
$0.00146113 and the successful repair $0.00234534. Those four calls total
**$0.00860930**. Including the superseded repair adds $0.00223392 for
**$0.01084322** across five actual calls. The original team took 73.20 s
and the replay took another 26.55 s, including reapplying the patch and
rerunning tests. The successful patch handles the buffer interface and
guards negative seeks. It includes an unused import. It passed the
benchmark's project gate and regression group. It has not been submitted
upstream.

## Fresh confirmation

We selected B18 because it was the only replay win. Four new Luna
sessions started over with the final instructions. The editor again
passed three of six withheld tests. Both reviewers supplied a probe and
both failed twice. The repair brought the result to five of six in
71.35 seconds for $0.00813 across all four calls. Buffered flush and
rollover passed again. A negative destination still failed to raise
`ValueError`. The public example and existing project tests passed.
The full success has not been independently repeated. There is no
matched equal-cost solo control, so this cannot establish a general
capability gain from adding agents.

## How reliable were the tests?

Across the completed batches and the first two focused rounds, the
reviewers supplied 32 tests. Of the 27 that failed twice on the initial
candidate, **23 also failed on the upstream reference**. This excludes
replays of the same tests. Even the correct B18 solution failed one
generated test that also failed on the reference. Reproducibility alone
cannot validate a test's expectation. This is why generated probes are
advisory and why this mode remains opt-in.

## Cost basis

| Work included | Luna calls | Estimated USD |
| --- | ---: | ---: |
| Completed batches | 8 | $0.02278 |
| Interrupted batch | 3 | $0.00807 |
| First focused round | 14 | $0.02730 |
| Compact-test round | 16 | $0.03384 |
| Batch and focused repair replays | 5 | $0.01105 |
| Fresh B18 confirmation | 4 | $0.00813 |
| Total from unrounded usage | 50 | $0.11118 |

The [published Luna rates](https://developers.openai.com/api/docs/models/gpt-6-luna)
used here are $0.10 per million fresh input tokens, $0.01 cached and
$0.50 output. We subtract cached input from total input before pricing
fresh input. Reasoning tokens are already in output. The meters recorded
zero cache writes. The previous weighted units therefore convert to this
standard-rate estimate by dividing by 100 million. These are API token
equivalents. The CLI reports usage across tool calls. We cannot infer a
subscription debit, per-request pricing adjustments or the actual bill.
The estimates exclude local compute and the work of designing the study.

See [protocol and limitations](protocol.md), [recorded scores and meters](results.json),
[offline audit](audit.py), [live driver](../../../protocols/collective.py) and
[goal policy documentation](../../../../docs/goal-sessions.md#independent-executable-experiments).
