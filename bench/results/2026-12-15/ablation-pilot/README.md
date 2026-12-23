# Three-arm pilot: the second worker doubled usage and changed no outcome

**Four goals, one repetition each, are too few to decide anything.** The
pilot's job was to show that the harness, the limits and the usage meter hold
up on a real model before the [full run](../../../autonomy/ablation.md) of 108
sessions. They did. What the twelve sessions showed along the way:

- The solo agent solved four of four goals. One worker behind the queue and
  two workers each solved three of four.
- Two workers used 1.89 times the weighted units of one worker and reached the
  same result on every goal.
- Both queue arms returned a `verified` handoff for the goal they got wrong.

## The run

GPT-6 Luna at medium effort through `codex-cli 0.178.0-alpha.5`, the build
bundled with the ChatGPT app, on 2026-12-15. `swarm 0.2.0 (b79e3345e43b)`.
Goals W1, W4, K1 and K4: the first separable and the first coupled goal in
each repository. Seed 20261215. The order, hashes and limits are in
[plan.json](plan.json) and every session's record is in [rows.json](rows.json).

    uv run --offline --no-project python -B bench/autonomy/experiments/ablation.py "$work" --swift-app "$SWIFT_APP" --goals W1,W4,K1,K4 --reps 1 --codex "$CODEX"

| Arm | Solved | False claims | Median seconds | Median units | Total units | Calls |
|---|---|---|---|---|---|---|
| solo | 4/4 | 0 | 29.1 | 293,131 | 1,175,597 | 4 |
| one | 3/4 | 1 | 30.9 | 271,563 | 1,047,159 | 4 |
| team | 3/4 | 1 | 42.5 | 521,564 | 1,983,025 | 10 |

Each cell below gives the verdict, model calls, seconds and weighted units.

| Goal | solo | one | team |
|---|---|---|---|
| W1 · separable, Rust | Pass · 1 · 30.67 s · 311,590 | Pass · 1 · 32.16 s · 313,610 | Pass · 3 · 42.93 s · 544,027 |
| W4 · coupled, Rust | Pass · 1 · 28.10 s · 349,570 | Pass · 1 · 28.22 s · 334,254 | Pass · 2 · 39.07 s · 499,101 |
| K1 · separable, Swift | Pass · 1 · 30.06 s · 274,672 | **Miss** · 1 · 36.73 s · 169,779 | **Miss** · 3 · 50.63 s · 574,629 |
| K4 · coupled, Swift | Pass · 1 · 21.54 s · 239,765 | Pass · 1 · 29.71 s · 229,516 | Pass · 2 · 41.98 s · 365,268 |

All twelve sessions stayed inside 360 seconds and 2,500,000 units; the largest
used 23% of the unit allowance. The whole run used 4,205,781 units, about $0.04
at the rates in the design, and took a little over eight minutes.

## What happened

- **Every session finished in its first round.** No solo correction, queue
  resume or authorized repair was used, so the pilot says nothing about them.
- **The planner split the separable goals and kept the coupled goals
  together.** On W1 and K1 the two-worker arm made a planner call and two
  worker calls. On W4 and K4 it made a planner call and one worker call, so
  those two sessions were the one-worker arm plus the price of a plan.
- **The planner call is most of the extra usage.** The four planner calls
  used 747,186 units, 38% of the two-worker arm's total.
- **K1 failed the same way in both queue arms.** The request says every `Int`
  must work without overflow. Both results computed a distance as
  `abs(Int64(percent) - Int64(passRatePercent))`, and `Int` is already 64 bits
  wide, so `closest(toPassRate: Int.min)` traps. The solo result handled it.
  The public example does not use `Int.min`; the design leaves one stated
  requirement of each goal to the hidden check on purpose. The queue's policy
  check is that public example, so it passed and the handoff said `verified`.
  One repetition cannot say whether the solo agent is more careful here or was
  lucky.

## Do results that disagree fail?

[disagree.md](disagree.md) ran the probe inputs in all twelve results, with
no model calls. One probe of 319 split: `closest -9223372036854775808` crashed
in the two failing K1 results and returned `runFocused` in the passing one.

| | Fails the hidden check | Passes it |
|---|---|---|
| Disagrees on at least one probe | 0 | 1 |
| Agrees on every probe | 2 | 9 |

The probe found the input that matters, and the table still reads backwards:
the two wrong results agreed with each other, so the correct one is counted as
the one that disagrees. A majority vote would have picked the wrong answer. The
answers themselves were not ambiguous, because one side crashed.

## What it means for the full run

- The harness needs no change. Usage was known for every call and no session
  came near a limit.
- Expect about 38 million units and 75 minutes for 108 sessions if the pilot's
  averages hold, below the design's estimate of 50 to 72 million.
- The run folder was 796 MB for twelve sessions. The full run needs about
  7 GB free under `/private/tmp`.
- These four goals have now been run once. The full run repeats all twelve
  three times in a new folder and does not reuse these sessions.

## Limits

- Four goals and one repetition. The sign test has one block to work with for
  `one` against `solo` and none for `team` against `one`.
- The goals were picked by position in the list, not at random.
- The solo prompt and the worker prompt differ, and three of the four solo
  calls reported reasoning tokens where no worker call did. The pilot cannot
  separate the queue from the prompt it gives a worker.
