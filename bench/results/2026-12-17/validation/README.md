# Can four Luna agents validate their own tests and fix the missed issues?

**No complete fixes in 12 fresh attempts.** All four tests that the
validator forwarded passed on the upstream reference. Even so, 11 of
the 12 focused submissions passed their public example while every
submission missed at least one withheld regression. The 12 attempts
cost an estimated **$0.09532**. Including the six-issue comparison batch
brings the total to **$0.10623 for 52 calls**.

## Three fresh attempts per previously unsolved issue

One editor, one tester, one validator and one final reviewer ran in
sequence. Each cell shows withheld tests passed on the initial patch
and after review. Each trial started from the original Boltons commit.
The time and cost columns sum the three runs for each issue.

| Issue | Run 1 | Run 2 | Run 3 | Complete fixes | Seconds | Est. USD |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| B03 Traceback anchors (2 tests) | 1 → 1 | 1 → 1 | 1 → 1 | 0/3 | 243.52 | $0.02203 |
| B05 Time-zone folds (2) | 0 → 0 | 0 → 0 | 1 → 1 | 0/3 | 257.96 | $0.02308 |
| B06 Irregular tables (4) | 1 → 2 | 2 → 2 | 2 → 2 | 0/3 | 257.51 | $0.02413 |
| B18 Spooled I/O (6) | 2 → 4 | 2 → 3 | 3 → 3 | 0/3 | 268.70 | $0.02607 |
| Total | 4 → 7 | 5 → 6 | 7 → 7 | 0/12 | 1,027.69 | $0.09532 |

The average focused trial took 85.6 seconds and cost 0.79¢. The final
reviews raised the withheld count from **16 to 20 of 42** across the
three rounds. Three submissions improved. With no complete fixes the
cost per complete hard fix is undefined. We used three full passes out
of three as the consistency threshold. No issue passed even once.

- **Traceback anchors** showed complementary partial solutions. Runs
  one and three missed ordinary anchors. Run two missed indented anchors.
  Testing a combined patch against both variants could distinguish
  incomplete coverage from incompatible approaches.
- **Time-zone conversion** missed the UTC conversion that sets the
  repeated-hour flag in all three attempts. Run two also failed the
  public example. Two proposed failures passed the later reference
  check but were rejected by the validator.
- **Tables** improved on missing headers in the first review. All three
  submissions missed empty tables and padding short headers. The second
  tester tried to start a subprocess, which the sandbox denied. This
  counted as an execution error.
- **Spooled I/O** improved on buffered writes in the first review. The
  proposal and the validator's replacement both passed on the final
  patch, which still failed byte-count rollover and invalid seeks. All
  three submissions missed those two behaviors. The
  [previous 6/6 replay](../experiments/README.md) reused three agents'
  work and did not repeat in any of these fresh trials.

## What the validator filtered

The coordinator reran failures, then required a verbatim requirement
quote, a passing control and a distinct witness that failed twice. The
final agent saw only qualifying witnesses and independently reviewed
the requirements. We ran the agents' tests on the upstream reference
**after all trials**. The reference was never used to choose repairs.

Across the batch and the focused trials, 14 original proposals failed
twice. Only 4 passed on the reference. In the earlier independent
[experiment](../experiments/README.md) only 4 of 27 did. This time the
validator supplied eight replacement tests, all of which passed on the
reference.

| Decision on initial failure | Count | Original proposals passing the reference |
| --- | ---: | ---: |
| No usable replacement | 6 | 2 |
| Control failed on the candidate | 3 | 1 |
| Witness failed to reproduce the defect | 1 | 0 |
| Witness sent to the final reviewer | 4 | 1 |

**All four forwarded witnesses passed on the reference**, including
three that replaced proposals that would reject the reference. The
validator also discarded three potentially useful proposals that the
reference passed. In the batch, even the control for B18 failed on a
candidate missing basic write behavior. In the second focused B18 trial
the validator returned an empty array. The coordinator discarded the
malformed reply and counted it under no usable replacement. We include
its usage. A reference pass alone cannot establish whether a test
covers the intended defect.

## Six-issue comparison

The batch solved the same two issues as the original solo and ordinary
teams, constant backoff and pluralization. It passed three public
examples and five of 16 withheld tests both before and after review.
The validator rejected a mistaken backoff test and corroborated defects
in traceback parsing and time conversion. The last agent reported a
patch application failure and submitted no changes. All four calls count.

| Six-issue workflow | Submissions | Mean seconds | Mean estimated USD per batch | Full fixes per batch |
| --- | ---: | ---: | ---: | --- |
| [Solo](../collective/README.md) | 2 | 105.2 | $0.00773 | 2, 2 |
| [Ordinary four slots](../collective/README.md) | 2 | 53.1 | $0.01322 | 2, 2 |
| [Two independent testers](../experiments/README.md) | 2 | 100.4 | $0.01139 | 2, 1 |
| One tester and one validator | 1 | 125.1 | $0.01091 | 2 |

Only the batch shares a single budget across six issues. The focused
trials have separate budgets and cannot be pooled into one faster
submission. These small historical samples differ in role assignments,
prompts and execution order. They give no evidence here that validation
makes four agents consistently smarter, faster or cheaper than solo.

## Cost and reproducibility

The 52 calls used 4,179,953 input tokens including 3,648,452 cached,
plus 33,190 output tokens. The [GPT-6 Luna API rates](https://developers.openai.com/api/docs/models/gpt-6-luna)
give the estimates below. They exclude infrastructure and development
and do not show actual subscription charges.

| Role | Calls | Estimated USD |
| --- | ---: | ---: |
| Editor | 13 | $0.03550449 |
| Tester | 13 | $0.01915044 |
| Validator | 13 | $0.02061906 |
| Final reviewer | 13 | $0.03095563 |
| Total | 52 | $0.10622962 |

See the [protocol](protocol.md), [per-call meters and grades](results.json)
and [offline audit](audit.py). The audit recomputes verdicts, test counts,
reference outcomes and costs without executing generated programs.
