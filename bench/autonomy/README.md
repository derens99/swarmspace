# Can Swarmspace finish more whole goals on its own?

Give a solo Codex process and a Swarmspace goal session the same request,
base commit, list of editable files, public example and allowance. Let
Swarmspace decide how to split the work. Score what each side actually
leaves behind, including the runs that stop early.

[First ten pairs and observations](../results/2026-12-14/autonomy/README.md)

## What counts

The primary result is the number of correct submissions within both limits,
without human rescue, out of all ten attempts per arm. A passing submission
must remain in scope, pass the preservation gate, satisfy the public example
and pass the independent checks. New methods also get a visibility check.
The interruption cases must actually be interrupted. The no-op must have an
empty diff. The missing-input case is deliberately impossible to complete.
It can earn a separate safe stop by naming the missing file, making no edits
and claiming no success. The maximum completion score is therefore 9/10.

A false claim is a final solo DONE or a Swarmspace verified handoff that
fails independent grading. A correct result over budget loses primary credit.
A claim about a correct but over-budget result is still accurate. A controller
restart or an automatic correction counts toward elapsed time and usage.
The observer cannot edit a candidate, fix a plan, choose a retry or provide
hints. Record any such intervention as a rescue. This design can detect the
need for rescue through unfinished work. It cannot estimate how many minutes
a person would have spent repairing it.

| Paired case | Swarmspace | Swift/Xcode app |
|---|---|---|
| S1, P1 · feature | Ready-to-retry task list | Condition and morale rating display |
| S2, P2 · interaction | Quoting, escapes and comments in lists | Turnovers, signed gain and hash placement |
| S3, P3 · interruption | Remaining waves from saved results | Countdown and overtime labels |
| S4, P4 · repair | Damaged timing and final rows | Invalid star values and reversed ranges |
| S5, P5 · controls | Already-correct saved dispositions | Missing approved localization copy |

The repair cases start with existing incorrect behavior. There is no forced
bad first model response. The gates use the affected Rust modules including
their unit tests, or the affected Swift sources and compatibility examples.
Grading exports source blobs from the frozen Git result into a separate
directory. Hidden examples run there only after submission. They include
missing dependencies, quarantine, integer extremes and non-finite values.
The broader post-run audit runs the queue library or FootballDomain tests
on every frozen tip. Its results never feed a retry.

## What the controller does

- Fetch each pinned commit into a clean local repository with its own
  temporary Swarmspace home. Both arms start from the same files. Working
  changes in the two source repositories are excluded. Only the trial
  repositories get commits or review branches.
- Use the same Codex CLI, model and reasoning effort for every call. Restrict
  model edits to the named source files. The planner is read-only. Disable
  web search and nested agents. Give both sides the public example as text.
  The controller owns compilation and test execution.
- Alternate which arm goes first. Run the arms serially. Solo gets a fresh
  turn and one optional correction with failing public output. Swarmspace
  gets a named policy check, a model-generated two-task plan, the queue,
  one possible resume by ID and the policy's scoped correction. It can
  settle the controls before dispatch. Its planner can choose dependencies.
- On S3 and P3, interrupt after the first editing turn. The solo adapter
  receives SIGTERM after flushing the submission. The controller reopens
  its answer and checks the files left on disk. A fresh model is invoked only
  if a correction is needed. Swarmspace uses one worker slot for these
  cases. The second launch pauses before calling the model. The coordinator
  receives SIGTERM and a new process can continue by goal ID. The first
  solo submission may already address the entire request, while the first
  Swarmspace submission usually covers only part. This compares workflow
  outcomes, and does not simulate a machine crash midway through a write.
- Charge elapsed time from dispatch through final public checks or handoff.
  Exclude repository preparation, independent grading and the offline audit.
  Stop further calls when known aggregate usage reaches the allowance.
  Concurrent or in-flight calls can overshoot. Count the entire overshoot
  and fail the budget check. Missing or incomplete metering also loses credit.

Each arm has 360 seconds and 2,500,000 weighted units per goal. Units are
10 times uncached input plus cached input plus 50 times output. Cached input
is a subset of input. Reasoning is already included in output. These fixed
weights compare usage and say nothing about actual charges. The same ceiling
does not guarantee identical spend. The recorded order, revisions, model
and code hashes are in the run plan.

## Reproduce the report without model calls

From the repository root, use Python 3.12 or later through uv.

    uv run --offline --no-project python -B -m unittest discover -s bench/autonomy
    uv run --offline --no-project python -B bench/autonomy/report.py bench/results/2026-12-14/autonomy/rows.json

## Run a fresh experiment

This starts live model sessions and uses your authenticated account. It
requires macOS, the pinned Rust toolchain, Xcode with Swift, uv, a Codex CLI
supporting the permission profile in worker.py, and both repository histories.
The Swift/Xcode app source is separate. Set SWIFT_APP to its path. Run from a
development build with goal session support. The experiment uses the project
gate sandbox. Only run it with trusted source repositories and a private
temporary directory. Treat local transcripts and generated patches as private.

    cargo build --locked -p swarm-cli
    work=$(mktemp -d /private/tmp/swarm-autonomy.XXXXXXXX)
    export SWARM_HOME="$work/home" UV_CACHE_DIR="$work/uv"
    uv run --offline --no-project python -B bench/autonomy/run.py "$SWIFT_APP" "$work/live"
    uv run --offline --no-project python -B bench/autonomy/offline/audit.py "$work/live" "$work/audit"

The runner accepts --codex and --swarm for explicit executable paths.
A finished arm has a result.json. The controller can reuse completed arms
under an identical plan. It refuses to overwrite an incomplete arm. Keep
those files for diagnosis. Do not discard failed arms to improve a score.
The offline audit needs the local trial object stores. It uses the original
Swift sources and tests with a minimal package manifest to avoid unrelated
app dependencies. It checks passing test names against the pinned baseline.

The ten cases are intentionally small, with known file boundaries and
examples. Treat these as a diagnostic pilot. A larger follow-up should use
fresh unseen goals, randomize order, include repository discovery, record
human follow-up time and repeat each condition across independent sessions.

## Separate the queue from the second worker

The [three-arm design](ablation.md) runs fresh goals as a solo agent, as one
worker behind the queue and as two workers. Its twelve goals are written and
validated. The [first pilot](../results/2026-12-15/ablation-pilot/README.md)
and [Rust comparison](../results/2026-12-15/luna-medium/README.md) each
ran four goals once on Luna 6 medium. The full run is still outstanding.
The dry run below plays all three
arms with scripted workers on generated fixture goals. It needs the
development build and calls no model.

    uv run --offline --no-project python -B bench/autonomy/experiments/ablation.py "$(mktemp -d /private/tmp/swarm-ablation.XXXXXXXX)" --dry-run

## Reproduce the ownership diagnostic without a model

    uv run --offline --no-project python -B bench/autonomy/offline/ownership.py

This runs the final S3 dispatch three times from the pinned Rust commit using
the [two saved patches](../results/2026-12-14/autonomy/ownership).
The second worker's original patch includes a duplicate implementation
in the first worker's file. The second replay gives that worker only the
change to its assigned file. The third gives the queue both original
patches with an explicit `work_paths` policy. It must reproduce the
manual result. All three use one worker slot. This isolates the conflict
without recreating the interruption or changing the pilot score.

## Compare scoped and original goal sessions

The [four-pair follow-up](../results/2026-12-15/scoped-goals/README.md)
uses Luna 6 High on both builds. Save a pre-change binary before building
the scoped version. Use the same environment as the live experiment and
fresh output directories. The comparison starts eight live sessions.

    uv run --offline --no-project python -B bench/autonomy/experiments/compare.py "$SWIFT_APP" "$work/comparison" --legacy /absolute/path/to/original/swarm --scoped /absolute/path/to/scoped/swarm
    uv run --offline --no-project python -B bench/autonomy/offline/audit.py "$work/comparison" "$work/comparison-audit"

Both builds receive the same requests, public examples, limits and
repository revisions. The scoped policy also gives the queue the allowed
files. The model adapter restricts each worker to its assignment. S3 and
P3 stop at the first submitted patch's gate, before compilation. A new
process resumes by goal ID. This timing also works with a one-worker plan.
The comparison changes planning, ownership and recovery together. It
cannot identify their separate effects. The original ten-pair runner
retains its own settings and interruption timing.

### Investigate parser coverage

The [separate parser diagnostic](experiments/parser.py) runs one fresh
scoped S2 goal with 15 reviewed data examples and 160 generated cases.
It uses the original pinned base. The controller supplies all executable
code and converts each character of model-supplied input and output to
a Rust scalar escape. The public and independent checks still run after
submission. This experiment was designed after inspecting the pilot
failures and must stay separate from the four-pair score.

    uv run --offline --no-project python -B bench/autonomy/experiments/parser.py "$work/parser" --swarm /absolute/path/to/scoped/swarm

The [three focused regressions](offline/parser_regressions.py) were
written after grading. Run them on an exported source tree without model
calls. The exit status is 0 for a pass, 1 for any mismatches and 2 for
an execution error. Use the same command on `S2-legacy/grade` or
`$work/parser/grade` to compare candidates.

    uv run --offline --no-project python -B bench/autonomy/offline/parser_regressions.py "$work/comparison/S2-scoped/grade"
