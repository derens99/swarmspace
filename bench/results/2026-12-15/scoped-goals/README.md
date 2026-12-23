# File ownership and recovery saved work but missed one requirement

**Keep the new policy opt-in.** The original queue finished four of four
goals. The scoped queue finished three, with six fewer model calls. Both
finished both interrupted goals. The main risk is a confident handoff
backed by examples that cover too little of the request.

## Four matched goals on Luna 6 High

The score requires an in-scope result, all independent checks, both budget
limits and no human intervention. Time includes planning, retries, recovery
and public verification. Each cell below gives the verdict, model calls,
seconds and weighted usage.

| Goal | Original | Scoped |
|---|---|---|
| S3 · Rust remaining waves, interrupted | Pass · 4 · 103.05 s · 1,176,537 | Pass · 2 · 50.43 s · 569,554 |
| P3 · Swift clock and overtime, interrupted | Pass · 4 · 106.94 s · 901,575 | Pass · 4 · 121.37 s · 921,602 |
| S2 · Rust quoted lists | Pass · 3 · 133.32 s · 1,133,671 | **Miss** · 1 · 51.71 s · 323,081 |
| P4 · Swift star ranges | Pass · 3 · 61.85 s · 562,353 | Pass · 1 · 29.07 s · 278,273 |
| Total | 4/4 · 14 · 405.16 s · 3,774,136 | 3/4 · 8 · 252.58 s · 2,092,510 |

All eight attempts stayed within 360 seconds and 2,500,000 weighted units
each. The scoped version used 44.6% fewer units and 37.7% less measured
time across all four attempts, including the miss. Weights count each
uncached input token ten times, each cached token once and each output
token fifty times. They do not measure price. Each build returned four
verified handoffs. The original made zero false claims and the scoped
build made one.

## What changed

- **S3**. The scoped planner kept both files together. A fresh coordinator
  recovered the interrupted patch by goal ID, checked its parent and file
  list, and ran the gate again without calling the worker. The original
  restarted work and also passed.
- **P3**. The scoped planner assigned two separate files. Rechecking the
  saved clock patch exposed a missing Swift import for `ceil`. The overtime
  patch passed. The combined example failed, so one authorized correction
  received the compiler diagnostic and fixed the result. The original
  was 14.43 seconds faster on this pair.
- **S2**. The single worker preserved quoted commas and comments but
  stripped significant spaces from a quoted name. The request covered
  those spaces. The public example did not. A passing policy can give a
  misleading verdict when a requirement has no executable example.
- **P4**. One worker fixed the single Swift file in one call. The original
  used a planner and two workers. Both passed the independent range checks.

## Separate checks

The [source and test audit](audit.json) rechecked metering, patch hashes,
file boundaries and baseline test names. Every Rust submission retained
all 361 queue-library tests. Every Swift submission retained all 41
FootballDomain tests. Two original submissions added further passing
Rust tests. The baseline suites alone would have accepted the S2 miss.

The [ownership replay](ownership.json) holds the two S3 patches from
the earlier pilot fixed. Without ownership the second patch conflicts
with the first. Manually keeping just its assigned file succeeds. The
new queue received the original, unfiltered patches and achieved the same
result as the manual edit. Both submissions landed and all four checks
passed. This replay uses no model calls.

## Could another agent catch the false success?

We ran a separate diagnostic **after** seeing the first S2 failure. A
fresh Swarmspace worker received the [request and public example](task.txt)
in a minimal repository. It had no implementation, hidden grader or
failure log. It supplied [15 examples as data](examples.json) in 17.92
seconds and 89,156 weighted units. The supervisor reviewed their expected
outputs before using them. The controller supplied the executable test.

[Example 7](missed.json) caught the lost spaces in the scoped submission.
The original passed all 15. A [new goal on the failed tip](correction.json)
took one call, 56.47 seconds and 353,709 units. It passed all 15 examples
and fixed the whitespace bug. The hidden grader then reached a second
defect. Given `[],`, the parser returned `]` instead of the literal item
`[]`. Fixing the first reported assertion had left another problem unseen.

For a [fresh attempt](diagnostic.json) from the same base we added a
rule for enclosing brackets, 96 literal-name examples and 64 quoting
examples. The [first dispatch](first-attempt.json) failed an existing
comment test and left the base unchanged. The supervisor invoked
`swarm resume` by ID after the handoff requested it, without editing
the patch, prompt or policy. The queue supplied the failing assertion.
The two dispatches used 1,103,649 units and 170.85 seconds of active
time, excluding the handoff gap. The resumed result passed all 175
examples, yet kept empty quoted items. The independent grader caught it.
The reproduction script now follows that pending handoff automatically.

| Rust submission | Misses among 175 examples | Failures in three focused regressions | Original independent grading |
|---|---:|---|---|
| Original queue | 0 | None | Pass |
| Scoped queue | 37 | Spaces, brackets | Miss |
| Correction on the scoped tip | 8 | Brackets | Miss |
| Fresh attempt with all 175 examples | 0 | Empty quotes | Miss |

The [group counts](groups.json) and [additional audit](additional-audit.json)
show that all four kept every existing test. The [three regression checks](../../../autonomy/offline/parser_regressions.py)
were written after seeing these failures. They [distinguish the four
outputs](regressions.json) retrospectively. None of these additional
runs or checks changes the four-pair score.

## What to try next

Use exact file ownership when boundaries are clear. Keep a submitted
patch through a graceful stop, then verify it again. For a single file
with many interacting requirements, give the project a named check for
each rule and its boundary cases before skipping review. An independent
agent can propose data examples. Keep the expected behavior and the
executable test under project control.

On fresh tasks, compare one worker with and without an independent
example writer. Freeze the acceptance checks before implementation and
keep a separate unseen grader. Count correct completions and false
success claims first, then compare usage at the same quality level.

## How to read the experiment

We selected three misses and one successful control from the
[original ten pairs](../../2026-12-14/autonomy/README.md). These are
known tasks with preselected editable files and one observation per
condition. Each pair alternates which build goes first. Both sides use
`gpt-6-luna` at high effort on the same pinned repository commits. There
is no solo arm in this follow-up. The earlier pilot used medium effort.

For S3 and P3 the controller stops the coordinator at the first submitted
patch's gate before compilation, then continues by ID in a new process.
The first submission can cover different amounts of the goal in the two
arms. The original pilot stopped between model calls. This experiment
tests graceful interruption, with the local Git objects still present.

The scoped build combines an optional exact file policy, per-worker write
permissions, conservative task splitting, submitted-patch recovery and
bounded failure feedback. The live comparison cannot isolate each change.
The scored binaries stayed frozen. Later local edits tightened rejection
and pending-task handling and added regression tests. They are outside
the live comparison. No scored candidate was modified after submission.

See the [protocol and commands](../../../autonomy/README.md),
[frozen order and hashes](plan.json) and [all eight results](comparison.json).
