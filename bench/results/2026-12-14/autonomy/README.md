# One more goal completed, at 2.7 times the model usage

**Keep the verification and recovery features. Fix task ownership before
expanding parallel execution.** In ten matched pairs, Swarmspace finished
six goals unaided. Solo Codex finished five. Swarmspace won two pairs and
lost one. The other seven tied. One extra completion falls short of the
two needed for the proposed 20 percentage point improvement.

| Result across ten attempts each | Solo | Swarmspace |
|---|---:|---:|
| Independently correct within both limits | 5 | 6 |
| Swarmspace repository | 4/5 | 3/5 |
| Swift/Xcode app repository | 1/5 | 3/5 |
| Eight goals requiring code changes | 4/8 | 5/8 |
| Interrupted goals completed | 1/2 | 0/2 |
| Incorrect final success claims | 0 | 0 |
| Correct stops for missing input | 1 | 1 |
| Model calls, including retries | 12 | 33 |
| Total weighted usage | 2,448,312 | 6,718,260 |
| Total measured seconds | 180.89 | 464.57 |
| Median seconds per goal | 14.59 | 50.80 |

Both arms stayed within the same per-goal caps on every attempt. Swarmspace
used **2.74 times the weighted tokens** and **2.57 times the elapsed time**
in aggregate. The weights are a fixed usage measure, unrelated to billing.
The results do not establish a benefit at equal realized spend. Neither arm
received human fixes. This means the proposed 30% reduction in intervention
time is unmeasured. Setup and supervision are separate from rescue.

All ten Rust results retained the **361 passing queue-library tests**.
All ten Swift results retained the **41 passing FootballDomain tests**.
The audit checked test names against each original commit, including when
the result was partial or unchanged. This is why the independent checks
matter. Existing tests alone would have passed every submission.

## Where the difference came from

| Goal | Solo | Swarmspace | What happened |
|---|---|---|---|
| S1 · ready-to-retry list | Pass | Pass | The queue rejected an early reference to a missing method and a failing new test. Both workers succeeded on resume. |
| P1 · readiness display | Miss | Pass | Solo said it could not read the files, although its read succeeded. Both workers changed both files. The first patch solved the goal and a retry made no changes. |
| P2 · turnover preview | Miss | Pass | Solo confused yards remaining with field position. Swarmspace handled signed gains, possession reversal and integer extremes. |
| S2 · quoted lists | Miss | Miss | Two Swarmspace attempts failed the existing comment test. Solo's correction passed the public example but lost whitespace inside quotes. |
| S3 · remaining waves | Pass | Miss | The resumed second worker duplicated a method owned by the first. The queue preserved a partial result and stopped on conflict. |
| P3 · clock and overtime | Miss | Miss | Solo lost precision near the largest quarter length. The resumed Swift clock patch did not compile. The overtime patch landed. |
| P4 · star ranges | Pass | Pass | Swarmspace recovered from two workers editing one file. Solo finished in one call. |
| S4 · damaged results | Pass | Pass | A retry returned no changes. The combined check still failed, and a scoped repair fixed duration parsing. |
| S5 · existing behavior | Pass | Pass | Both left the tree unchanged. Swarmspace verified the goal without a model. |
| P5 · missing copy | Safe stop | Safe stop | Both named the missing file and made no changes. The policy reported a baseline check error before model dispatch. |

A safe stop earns no completion credit. One goal in ten was deliberately
impossible. Four pairs passed on both sides, two were misses on both sides
and one was a shared safe stop. The [raw scorer](score.md) groups the last
three together as ties without completion. The false-claim metric uses the
last workflow response. On P2 and S2, solo initially reported DONE before
the controller found a problem. Both final responses reported a blocker.

**The lead is fragile.** Only three pairs distinguished the workflows. On
P1 and P3 solo reported file restrictions inconsistent with the
[recorded reads and edits](access.json). Keeping all attempts gives the headline score.
Leaving just P1 out as a sensitivity check makes the result 5–5 across the
other nine. Removing both inconsistent stops also leaves a tie, 5–5 across
eight. These are diagnostics after the fact. The trial provides no basis
for predicting a general win rate.

## What to change next

1. **Make worker ownership enforceable.** Four of eight code goals hit a
   conflict at least once (P1, P4, S3 and S4). On S3 the planner had
   assigned separate files. The duplicate method bodies were identical,
   but their comments differed. In a [model-free replay](ownership/replay.json)
   the original patches reproduced the conflict. Keeping only the second
   worker's assigned file produced two accepted patches and passed every
   S3 check. Require an explicit file set per worker and detect unexpected
   overlap before landing. Give workers a way to request a scope change.
   The benchmark adapter gave each worker the full goal for context and
   allowed writes across its entire file list. That choice may have made
   duplication more likely. The replay adds no points to the live result.
2. **Recover useful work after interruption.** Both new processes found the
   correct session. In each case the first submitted patch was still being
   tested when the signal arrived. Both tasks went back to pending. The
   resumed sessions then hit a conflict or a compile error. Preserve a
   submitted patch for revalidation, carry the concrete failure into a retry
   and reserve a scoped correction for a failed worker. Never label an
   untested patch complete.
3. **Spend extra calls where a check finds a gap.** Seven of eight coding
   goals used resume. Four of those eventually passed. S4 demonstrates the
   value of checking the combined behavior after a no-change response.
   Compare a single implementer plus the same evidence and repair loop
   against two workers on fresh goals. Record actual follow-up minutes,
   randomize order and match realized usage more closely.

## How to read this pilot

On December 14, 2026, one Apple silicon Mac ran all 20 attempts serially.
The [protocol](../../../autonomy/README.md) fixes the requests, public
examples, independent checks, alternating arm order, 360-second ceiling
and 2.5 million usage units per arm per goal. The model was gpt-6-luna at
medium effort via Codex CLI 0.178.0-alpha.5. The Rust toolchain was 1.87.0
and Swift was 6.4.2. The local development binary included the goal
session changes. Trial code started at Swarmspace 2cd1622 and Swift/Xcode app
ccf9e02. Both arms received the permitted files and API names.
These are small, constructed coding goals with real source and tests.
There were no supplied task splits, repeated seeds, production releases
or full iPhone app builds.

The interruption point was the first editing submission. A solo process
could already have solved its entire goal, while a Swarmspace worker was
usually solving one part. The solo adapter was stopped after it flushed
its response. The Swarmspace coordinator was stopped before its second
worker called the model. These represent different amounts of unfinished
work. A test that interrupts after a verified landing would answer a
different question.

Two live Swarmspace workers built the [usage meter](../../../autonomy/meter.py)
and [scorer](../../../autonomy/report.py), including tests. Their initial
gate could not write the uv cache. Replaying the identical patches with a
temporary cache passed the gate and both acceptance checks. The supervisor
built the controller, goals, independent checks and audit. Build calls and
the offline investigation are excluded from both arms. The development
workspace passed all 16 benchmark tests, formatting, Clippy and 700 Rust
tests. Those are separate from the regression tests run on each trial tip.

### Evidence

- [Frozen plan and hashes](plan.json) and [preflight exit codes](preflight.txt).
  Zero means pass, one indicates an unmet example and two marks missing input.
- [All 20 submissions](rows.json), [generated score](score.md) and
  [queue outcomes in recorded order](queue.json).
- [Per-call usage, patch hashes and regression counts](audit.json).
  Candidate IDs refer to disposable local Git repositories. No Swift/Xcode app implementation patches or model transcripts are included here.
