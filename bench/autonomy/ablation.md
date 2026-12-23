# Does a second worker pay for itself?

A design for a three-arm ablation of whole-goal autonomy. The full run has
not been made. A [four-goal pilot](../results/2026-12-15/ablation-pilot/README.md)
ran on 2026-12-15 and is too small to decide anything. The twelve goals are
written and validated, and the harness passes a dry run and a rehearsal with
scripted workers.

## The question

The [ten-pair pilot](../results/2026-12-14/autonomy/README.md) compared a solo
agent with a Swarmspace goal session that planned, ran two workers, gated and
repaired. Swarmspace finished one more goal at 2.74 times the usage. That
comparison changed two things at once: the queue's checks and repair loop, and
the split into two workers. The [scoped follow-up](../results/2026-12-15/scoped-goals/README.md)
suggested most of the extra usage came from planning and the second worker.

This experiment separates the two.

| Arm | What runs | What it adds over the arm above |
|---|---|---|
| `solo` | One agent in a checkout. The controller runs the public checks and allows two corrections. | |
| `one` | `swarm goal --execute --policy` with `work_paths`, `--max-tasks 1 --jobs 1`. One worker, no planner. | The queue: gate, test protection, named policy check, one resume, one authorized repair. |
| `team` | The same policy with `--max-tasks 2 --jobs 2`. A planner may split the files between two workers. | Planning and a second worker in parallel. |

`one` against `solo` measures the queue. `team` against `one` measures the
second worker. The second comparison is the one that decides a default.

A policy goal session allows at most two tasks and two workers, so `team`
means two. Testing three or more needs a product change first.

## What is held equal

- The request, the public example, the list of editable files, the base
  commit, the model, the reasoning effort and the adapter (`worker.py`).
- 360 seconds and 2,500,000 weighted units per goal, the pilot's limits.
- Three rounds at most. `solo` gets one turn and two corrections with the
  failing public output. The queue arms get the first dispatch, one resume of
  unfinished tasks and one repair. In `team` a round can be two worker calls,
  and the planner call is extra. Every call is charged to its arm.
- The controller compiles and tests. No arm runs builds itself.
- Grading: the frozen result is exported to a separate directory and must
  stay in scope and pass the gate, the public example and hidden checks
  written before the run.

## Goals

Twelve goals, six in Swarmspace and six in Swift/Xcode app. None repeats a
request from the pilot or the follow-up. Each names two groups of files, the
intended division of work, and belongs to one of two kinds:

- **Separable** (six): the two parts need nothing from each other. This is
  the case that should favor two workers.
- **Coupled** (six): one part calls something the other adds, so the workers
  must agree on an interface they cannot discuss. The planner may refuse to
  split these; that outcome is recorded, not corrected.

The pilot's interruption, no-op and missing-input cases are left out. They
test recovery and restraint, which both queue arms share.

The goals, in [goals.py](goals.py). Each touches two files, one per group.
The Rust files are queue modules that compile alone, as the pilot's checks
require, and the Swift files are in the FootballDomain package.

| | Kind | Files | What is asked |
|---|---|---|---|
| W1 | separable | `toml_lite.rs`, `sha256.rs` | Parse byte sizes such as `1.5 KiB`; hash length-prefixed parts and shorten a digest |
| W2 | separable | `json.rs`, `run_results.rs` | Indented JSON text; a tally of how tasks ended |
| W3 | separable | `events.rs`, `dag.rs` | Undo JSON string escapes; the longest dependency chain |
| W4 | coupled | `dag.rs`, `run_results.rs` | Transitive dependencies, used to say which unfinished tasks block which |
| W5 | coupled | `json.rs`, `toml_lite.rs` | JSON constructors, used to turn a TOML document into JSON |
| W6 | coupled | `json.rs`, `events.rs` | A path accessor, used to read one field from an event line |
| K1 | separable | `ClubOffensiveStyle.swift`, `ControlPreferences.swift` | Titles and nearest-style lookup; aim sensitivity text and stepping |
| K2 | separable | `SeededRandom.swift`, `PlayerAppearance.swift` | Reproducible pick and shuffle; a spoken description of a player |
| K3 | separable | `ControlPreferences.swift`, `Club.swift` | Coaching-hint progress; field text cut to a width and roof titles |
| K4 | coupled | `SeededRandom.swift`, `ClubOffensiveStyle.swift` | A percent-chance draw, used by a style's play call |
| K5 | coupled | `ClubCosmetics.swift`, `Club.swift` | A readable text colour, used by a club's scoreboard colours |
| K6 | coupled | `ClubCosmetics.swift`, `PlayerAppearance.swift` | A uniform's accent colour, used to colour a player's equipment |

Each goal has a request that states every rule, a public example of three to
six lines, a gate from the modules' existing behavior (the six Rust modules'
unit tests, or a few existing Swift results), and a hidden check. The hidden
checks compare against tables of boundary cases or against an independent
calculation in the check itself, such as a brute-force search over small
graphs or a copy of the random generator.

Reference solutions are kept outside the repository, so a worker reading its
checkout cannot find one. [offline/validate_goals.py](offline/validate_goals.py)
checks each goal against its pinned commit and its reference: at the base the
gate passes and the example and hidden check fail; with the reference applied
all three pass; the reference changes exactly the goal's two files; and with
either file's half applied alone the hidden check fails. All twelve pass. The
references were written by the author of the checks, so this shows the checks
are satisfiable and consistent with the requests as the author read them, not
that the requests are free of ambiguity for another reader.

The scoped follow-up reported a verified result that missed a requirement
the public example did not show. To measure that risk here, each public
example deliberately leaves one stated requirement to the hidden check.

## Order and repetitions

Each goal runs three times in every arm, in independent sessions: 36 blocks
and 108 sessions. A block is one goal run once in each arm, back to back.
Blocks are shuffled with a recorded seed. The six possible arm orders are
dealt round-robin from a shuffled deck, so every arm runs first, second and
last twelve times. Sessions run one at a time. The plan, seed, order and
file hashes are written to `plan.json` before the first session, and the
runner refuses to continue under a different plan.

## Measures and the decision

Per arm: goals solved (correct, inside both limits, usage known), raw
correct, false claims (a final `DONE` or a `verified` handoff on an incorrect
result), elapsed seconds, weighted units and model calls. Per comparison:
blocks only the first arm solved, blocks only the second solved, and ties.
The report also counts goals solved within 10%, 25%, 50% and 100% of the
allowance, which compares arms at equal realized spend.

Fixed before the run: two workers beat one only if both hold.

1. A one-sided exact sign test on the blocks where exactly one of `team` and
   `one` solved the goal gives 0.05 or less. Five wins and no losses is
   enough; eight wins and two losses is not.
2. Counting only goals solved within the upper-quartile usage of the `one`
   arm, `team` solved at least as many as `one`.

If either fails, one worker stays the default for `swarm goal --execute
--policy` and no planning code is added on this evidence. The same sign test
is reported for `one` against `solo`, which says whether the queue itself
earns its usage.

## A second question from the same runs: do results that disagree fail?

A verified result is only as good as its checks. The run gives a way to look
for gaps in them without a person writing more: each goal is attempted nine
times, three per arm, by workers that cannot see each other. Two results that
both pass the public example and still behave differently on some input show
a place the example left open.

[experiments/disagree.py](experiments/disagree.py) measures this after the
run, with no model calls. Each goal has probe inputs in [goals.py](goals.py):
calls to make, with no expected values. The tool runs the probes in every
result that passed its public example and reports each probe that got more
than one answer, with the answers and who gave them. A result that does not
build against the probes, or crashes on one, counts as an answer.

Fixed before the run, the questions are:

1. Among results that passed the public example, is one that disagrees with
   the majority on some probe more likely to fail the hidden check than one
   that agrees on every probe? Reported as the two-by-two table of counts.
2. For how many goals with a failing result did at least one probe split,
   and for how many goals where every result passed did a probe split anyway?
3. How many failing results agree with every other result on every probe?
   These are the failures this method cannot see, such as a mistake every
   worker makes the same way.

    uv run --offline --no-project python -B bench/autonomy/experiments/disagree.py run "$work/ablation"

What exists so far is a check that the tool works, not an answer. Nineteen
variants of the reference solutions were written by hand, each a small change
that still passes the public example: sixteen meant to be wrong and three
meant to be right but written differently. Compared with the references:

| | Fails the hidden check | Passes it |
|---|---|---|
| Disagrees on at least one probe | 17 | 8 |
| Agrees on every probe | 0 | 6 |

- All seventeen failing variants split at least one probe. One of them was
  meant to be right: a nearest-value search rewritten with floating point
  gave the wrong answer at `Int.max`, and a probe showed it.
- The two variants that really were right agreed with their reference on
  every probe.
- The eight passing candidates counted as disagreeing are references. Six are
  in goals with only two candidates, where a split cannot say which side is
  wrong. Two are in goals where three candidates gave three different answers.
  Disagreement finds the input to ask about. It does not say who is right.

This trial is weak evidence. The variants, the probes and the hidden checks
have one author, the planted mistakes are single-line changes chosen to be
the kind the probes cover, and the probe inputs overlap the hidden checks'
inputs. Whether mistakes that models actually make show up as disagreement,
and whether a model can propose useful probe inputs without seeing the hidden
check, are both untested.

## Limits

- Three repetitions of one goal are not independent blocks. The sign test
  treats them as if they were, so read it beside the per-goal table.
- Twelve small goals with known file lists. The agent does not have to find
  the files, and nothing here measures a large change.
- One model at one effort. A different model may split work differently.
- No person fixes anything, so the design finds unfinished work but cannot
  say how many minutes a person would spend finishing it.
- `team` can lose because the planner declines to split. That is a property
  of the product, and the handoff's `task_paths` shows when it happened.

## Cost

Usage is counted in the pilot's weighted units: ten per fresh input token,
one per cached input token, fifty per output token. At the rates the
[head-to-head write-up](../results/2026-12-14/head-to-head/README.md) applied
to this model ($0.10 per million fresh input tokens, $0.01 cached, $0.50
output), one million units is $0.01. Actual billing under a ChatGPT login is
unknown.

| | Sessions | Expected units | Expected | Ceiling |
|---|---:|---:|---:|---:|
| Pilot: four goals, one repetition | 12 | 6 to 8 million | $0.06 to $0.08 | $0.30 |
| Full: twelve goals, three repetitions | 108 | 50 to 72 million | $0.50 to $0.72 | $2.70 |

The expected figures assume 0.4, 0.5 and 0.9 million units per session for
`solo`, `one` and `team`, taken from the earlier runs (0.24 million for solo
with one correction, 0.28 to 0.32 for one scoped worker, 0.67 for the
two-worker sessions) and raised for the extra correction and larger goals.
The ceiling is every session at its allowance. Elapsed time is the larger
cost: about 75 minutes expected for the full run and 10.8 hours if every
session used its 360 seconds. Writing and validating twelve goals is manual
work with no model calls.

## Commands

The dry run plays every arm with scripted workers on two generated fixture
goals. It starts real goal sessions and the real gate sandbox and calls no
model. Fixture goals are never scored.

    cargo build --locked -p swarm-cli
    uv run --offline --no-project python -B -m unittest discover -s bench/autonomy
    uv run --offline --no-project python -B bench/autonomy/experiments/ablation.py "$(mktemp -d /private/tmp/swarm-ablation.XXXXXXXX)" --dry-run

Validate the goals against their private reference patches, then rehearse
the live path with scripted workers that apply those patches. `$REFERENCES`
is a directory outside the repository holding one `<key>.patch` per goal, and
`$SWIFT_APP` is the Swift/Xcode app checkout. Neither command calls a model.

    uv run --offline --no-project python -B bench/autonomy/offline/validate_goals.py "$REFERENCES" --swift-app "$SWIFT_APP"
    uv run --offline --no-project python -B bench/autonomy/experiments/ablation.py "$work/rehearsal" --rehearse "$REFERENCES" --swift-app "$SWIFT_APP" --reps 1

A rehearsal of all twelve goals, twice in each arm, passed 72 of 72 sessions
on 2026-12-15. With no model thinking time the median session took 3.5 s for
`solo`, 9.7 s for `one` and 13.6 s for `team`. Six of the twelve two-worker
sessions on coupled goals needed a resume, because one half was gated before
the half it calls had landed; none of the twelve on separable goals did. The
references are correct on the first try, so this is a cost of the split and
not of the code.

Every run copies the harness into its own folder when it starts and runs
workers and checks from that copy, so editing these files during a run cannot
change it.

The live run starts model sessions under your account. `--goals` takes a
comma-separated list of goal keys and runs only those, which is how the pilot
ran four goals once each:

    uv run --offline --no-project python -B bench/autonomy/experiments/ablation.py "$work/rust" --goals W2,W3,W5,W6 --reps 1 --effort medium
    uv run --offline --no-project python -B bench/autonomy/experiments/ablation.py "$work/pilot" --swift-app "$SWIFT_APP" --goals W1,W4,K1,K4 --reps 1
    uv run --offline --no-project python -B bench/autonomy/experiments/ablation.py "$work/ablation" --swift-app "$SWIFT_APP"

The [Rust comparison](../results/2026-12-15/luna-medium/README.md) needs
only this checkout. Supply `--swift-app` when selecting any Swift goal.
The adapter supplies the original request and example once, restoring the
line breaks in the policy's single-line example. Each result includes
per-call counts so the meter can be checked independently.

For a smaller run against solo Codex, pass `--solo-vs-one`. This omits
the team sessions and the decision about a second worker. A pair of
consecutive blocks puts each arm first once. For example,

    uv run --offline --no-project python -B bench/autonomy/experiments/ablation.py "$work/pairs" --solo-vs-one --goals W1,W4 --reps 1 --effort medium

The paired speed and usage table compares only goals solved by both arms.
It counts strict wins on both measures in the same trial. Each ratio uses
the sum over that same set of trials. Check the all-attempt totals and
the failures alongside those ratios. A fast failure earns no speed win.
These are descriptive comparisons and leave the original decision rule intact.

`--codex` names the Codex CLI and defaults to `$CODEX_APP_RUNTIME_CLI_PATH`,
then to `codex` on `PATH`. On 2026-12-15 a Homebrew `codex-cli 0.144.3` was
refused GPT-6 Luna under a ChatGPT login; the build bundled with the ChatGPT
app, `/Applications/ChatGPT.app/Contents/Resources/codex-cli/bin/codex`
(0.178.0-alpha.5), was accepted.

## Before a live run

- Decide the model and effort. The adapter and the meter are written for the
  Codex CLI, and the earlier results used GPT-6 Luna at medium effort. Another
  runner needs its own adapter and usage meter, and its results would not be
  comparable with the earlier ones.
- The four-goal pilot is done: twelve sessions, 4.2 million units, eight
  minutes, every call metered and no session near a limit. Its averages put
  the full run near 38 million units and 75 minutes.
- Free about 7 GB under `/private/tmp`. The pilot's folder was 796 MB for
  twelve sessions.
