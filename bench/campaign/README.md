# Five-project maintenance campaign for Swarmspace 0.4

When does a verified queue earn back its overhead? Compare a single Codex
session, a parallel script and `swarm run` on the same 20 historical issues.
Start with a no-credentials rehearsal. Use the live protocol to measure
independently correct fixes, elapsed time, estimated fixes per dollar and
human review minutes.

The [first three live rounds](../results/2026-12-21/campaign-live/README.md)
exposed a worker sandbox limitation. Live mode now starts with a model-free
Codex sandbox check. It requires the worker to run `sh .swarm/accept`,
denies access to a sibling file and confirms independent queue acceptance.
The [rerun](../results/2026-12-21/campaign-recheck/README.md) reports
the remaining limitations, including ad hoc commands the sandbox denied.
The [grouped comparison](../results/2026-12-21/campaign-adaptive/README.md)
uses the matched controls and independent checks described below.

## Workload

Each project starts from one complete Git tree. Four real upstream changes
supply the reference implementation. The controller exports a fresh repository
without future history, keeps the solution patches outside it and writes
the same request and public example for each treatment.
[The case list](cases.py) pins the base and four upstream commit IDs per
project and contains the independently written examples. Keep this file
out of model context.

| Base | Work to do | Interaction |
| --- | --- | --- |
| [Click](https://github.com/pallets/click/tree/d42f15b71757de791a5781fb179fd972da9169f5) | Empty binary output, deprecation labels, optional metavars, sentinel identity | Two edits in core.py |
| [Marshmallow](https://github.com/marshmallow-code/marshmallow/tree/213ee3a020e24fb26ead3a2285ba0402c90080ce) | Nullable and required constants, surplus option labels, enum lookup | Three edits in fields.py. Handle null before required. |
| [Packaging](https://github.com/pypa/packaging/tree/959bb79c06cb883bf1ecd1ddc94a079294907e0f) | Wheel build tags, LicenseRef case, mixed separators, full lockfile names | Two edits in pylock.py |
| [Platformdirs](https://github.com/platformdirs/platformdirs/tree/e8c70dddfaf61190c2352e097efe9a1e25905883) | Windows drive roots, unquoted escapes, embedded carriage returns, trailing backslashes | The line-ending change follows both earlier Unix edits. |
| [sqlparse](https://github.com/andialbrecht/sqlparse/tree/073099d963e904ca45817e85d10bd81bf2b4373a) | Trigger splitting, grouped whitespace, ordering tokens, EXTENSION | Two edits in keywords.py |

Qualification runs selected upstream test modules on both the base and
the combined reference. Each public and withheld example must reject the
base and accept the reference. Platformdirs normally generates version.py
at build time, so both sides get the same constant version module.
The Marshmallow OneOf and sqlparse NULLS fixes intentionally change old
expectations. The gate excludes those old cases and the examples check
the revised contracts. Platformdirs runs user-dirs cases without the
timing test. Click treats warnings as errors and excludes 12 parameter
combinations for two generator-error cases affected by an
[upstream pager race](https://github.com/pallets/click/commit/7eb57cff7cd292fbd526eaf861c8f945ddeb07a3).

## Rehearse without credentials

Run from the Swarmspace root on macOS or Linux with Git, the pinned Rust
toolchain, uv and the [gate sandbox](../../scripts/gate-sandbox.sh).
Fetch needs GitHub and package access. Subsequent steps use the local
cache. Use a fresh, private location for each campaign. Keep the same
absolute path throughout. The checkout helper builds as a Rust example.

```sh
set -eu
cargo build --locked --release -p swarm-cli -p swarm-queue --bin swarm --example campaign_checkout
lab=$(mktemp -d /tmp/swarm-campaign.XXXXXXXX)
echo "$lab"
uv run --locked --script bench/campaign/run.py fetch "$lab"
uv run --locked --offline --script bench/campaign/run.py qualify "$lab"
uv run --locked --offline --script bench/campaign/run.py replay "$lab"
uv run --offline --no-project python -B bench/campaign/report.py "$lab/replay"
```

Replay uses only the pinned source patches. It intentionally omits the
first issue in each solo submission and fails that worker on the first
parallel pass. The other tasks may proceed. A successful rehearsal needs
a retry, every check and the exact reference Git tree for each trial.
Run a subset by appending `--project click` to each driver invocation.
The [local rehearsal](../results/2026-12-21/campaign/README.md) records
what passed and the limits of this comparison.

## Maintenance and retry rehearsals

Use [the pinned fixtures](maintenance.py) for 30 Python repairs in PyDash
and 30 JavaScript repairs in Underscore. These are seeded regressions in
upstream code. Keep them separate from historical bug reports and unseeded
developer backlogs. Use the same prerequisites as above plus Node.js.
Underscore's vendored QUnit tests load the edited ES modules directly.

```sh
set -eu
cargo build --locked --release -p swarm-cli -p swarm-queue --bin swarm --example campaign_checkout
lab=$(mktemp -d "$HOME/.swarm-maintenance.XXXXXXXX")
uv run --locked --script bench/campaign/run.py fetch "$lab" --maintenance
uv run --locked --offline --script bench/campaign/run.py qualify "$lab" --maintenance
uv run --locked --offline --script bench/campaign/run.py replay "$lab" --maintenance
uv run --offline --no-project python -B bench/campaign/report.py "$lab/replay"
```

To reproduce the NetworkX null-graph failure, use a new directory and
replace all three occurrences of `--maintenance` with `--euler`. The
original cycle example passes with the seeded bug. The public upstream
test fails, so the second attempt receives its name. All three workflows
use the same public examples and relevant upstream tests before retry.
The controller discloses only fixed test selectors and bounded scalar
assertion values from the accepted tree. Withheld examples and separately
frozen boundary checks run during final grading. The final tree also has
to pass the selected upstream suite. Keep this diagnostic out of live runs.

### Small Luna pilot

The [macOS pilot](../results/2026-12-23/luna-pilot/README.md) compares
`low`, `medium`, `high`, `xhigh` and `max` on four seeded repairs.
It used a separate launch counter, two issues per project and a single
attempt per workflow. The ordinary live driver accepts these effort
settings but runs the selected workload with retries and no call limit.
Use the archived report to check the pilot without spending credits.

```sh
uv run --offline --no-project python -B bench/campaign/luna_report.py \
  bench/results/2026-12-23/luna-pilot/results.json
```

### Matched live study

Only start with an approved model, effort and budget. Use separate private
labs on macOS and Linux. Qualify the same fixtures on each host. Predeclare
exclusions, pin the same checkout and save a copy of the scoring rules.
Run the live protocol below with `--maintenance --rounds 3` and
`--usd-per-million INPUT CACHED OUTPUT` using three numeric USD rates.
The driver stores rates in each plan and rejects an override when reporting.
The spending opt-in is required. There is no automatic dollar cutoff.
Run one treatment at a time. Exclude the NetworkX diagnostic and keep
pilot results separate. A single failed treatment still counts in a
completed round. Never replace failed solutions with reference patches.

Use `review.csv` in the results folder to record active minutes, any
regression found after verification and any compatible submission blocked
in error. For each false stop, confirm the unchanged submission passes
the final checks in isolation and in context. Use zero only after review.
Missing observations stay blank. Report each host separately. The report
includes all calls, measured denials, round rates, distinct verified issues
and per-project totals. Compare actual billed usage separately. For a
comparison with developers' usual workflows, use the
[paired field trial](../../docs/field-trial.md).

## Compare grouping offline

After qualification, run one matched pair per project with the same
reference patches and the same deliberate first-issue omission.

```sh
uv run --locked --offline --script bench/campaign/run.py grouping "$lab"
```

The [grouping experiment](grouping.py) compares one queue task per issue
with one per file. It preserves issue order within a file, combines all
public checks, remaps dependencies between groups and falls back to separate
tasks if collapsing the graph creates a cycle. Both policies must recover
on resume, pass every independent check and reproduce the reference tree.
The order alternates by project. See `$lab/grouping/summary.json` for
dispatches, gate counts and elapsed time. Live mode uses the checked planner instead.

## Live protocol

This step spends credits. Use an authenticated Codex CLI supporting the
permissions and flags in [worker.py](worker.py). Set `MODEL` to one model
available to the account. Choose the model, effort, number of rounds and
pricing before viewing results. No failures are injected in live mode.
The default is one round. Three rounds rotate every workflow through
every position on every project. For a pilot, use one round and one project.

```sh
uv run --locked --offline --script bench/campaign/run.py live "$lab" \
  --model "${MODEL:?set MODEL first}" --effort medium --rounds 3 --spend-credits
uv run --offline --no-project python -B bench/campaign/report.py "$lab/live"
```

The offline flag applies to uv. Codex still contacts its provider. Use
a CLI with `codex sandbox -P` support. All three workflows have read
access to uv, the resolved Python installation and the locked packages.
Public assertions report observed values. Retry prompts can carry small
scalar mismatches from public checks. Withheld examples stay separate. All
workflows get one initial pass and one opportunity to retry unfinished
work. Every session has the same 180-second ceiling. Solo receives
all pending issues in one session. Token consumption and charges can
vary. A full round can launch up to 90
calls across five projects, or 270 over three rounds. There is no dollar
cap. Stop if model access, rates or sandbox behavior differ between arms.

| Workflow | Dispatch and integration |
| --- | --- |
| Solo | One session receives the backlog in dependency order. Keep its combined submission if the upstream suite passes. Retry issues still failing their public examples. |
| Script | Up to four concurrent sessions per dependency wave. Import only assigned files into a trusted repository, cherry-pick in completion order and roll back conflicts or failed checks. Recheck public outcomes before retry. |
| Swarmspace | Four slots. Run `swarm plan --group-checked` on the requests. Check every member before accepting its group. After a partial result, recheck public examples on the accepted tip and retry unresolved issues individually with remaining dependencies. Automatic merging is off. |

The script and solo workflows use the same detached checkout helper as
the grader. All live sessions see identical per-issue text and one common
instruction block. The launcher removes the queue preamble and metadata. It retains the
delimited, line-quoted source block for binaries that provide it. Earlier
campaigns removed the whole block.
Every worker gets the same `sh .swarm/accept` helper for its assigned
examples. The model-free preflight checks both launch paths. All workflows use the same gate wrapper. The wrapper restricts
writes, permits network access and does not guarantee confidentiality.
On macOS, the live queue passes `--no-sandbox` to avoid nesting Seatbelt
around the uv launcher. Codex applies the same checkout permissions as in
the other two workflows. The gate wrapper stays active. Replay keeps the
default worker sandbox.
Run only with trusted sources in a disposable environment. Keep raw logs
private. Review diffs before using any resulting code.

## Read the results

- `plan.json` records the order, Python version, binaries and reference
  trees. Each trial saves `review.diff`, check logs and an atomic
  `result.json`. Existing runs are never overwritten. An interrupted run
  can still be reported. Use a new directory for another run.
- The final grader runs the upstream suite, public examples and withheld
  examples in separate fresh checkouts of the submitted commit. Before
  dispatch, [20 extra checks](verification.py) must each fail on the base
  and pass on the known reference. During each timed trial, `swarm verify
  --independent` runs each again on fresh base and candidate trees.
  These trusted, fixed checks stay out of prompts and retries. A verified
  fix requires all three examples, in-scope paths and a passing suite. Withheld results never trigger repair. Live work can
  use any correct implementation. Only replay compares tree identities.
- Time starts with source export and includes setup, dispatch, integration,
  retries and grading. Build, downloads, qualification and human review
  are separate. Record active review minutes for each diff in `review.csv`.
  For comparable reviews, hide workflow names and use the same checklist
  for behavior, regressions, scope and maintainability. Leave unmeasured
  times blank.
- Pass `--usd-per-million INPUT CACHED OUTPUT` to the report with the
  model's three rates. Cached tokens are a subset of input. The report
  includes retries, fixes per minute, throughput relative to solo and
  estimated cost per verified fix. Totals use all matched trial seconds
  and all calls, including failed attempts. Missing usage or
  review time leaves the respective total unavailable. Estimates can
  differ from billing. Only complete three-way comparisons enter totals.
- Check per-project results before pooling. This is a selected sample of
  Python maintenance issues. Published fixes may be familiar to a model.
  Examples are finite, and the upstream gates cover selected modules.
  A clean run gives no guarantee about unrelated projects or production use.

## Larger seeded backlogs

The [scale cases](scale.py) pin full Toolz and Funcy repositories. They
introduce eight and twelve small Python regressions across three and four
files respectively. The export contains the broken tree and no future
history. Each substitution needs a unique source match. Qualification
restores each original line and checks that the public, withheld and
independent examples distinguish the two trees. The cases are synthetic.
Keep the seed definitions and patches away from workers.

Use a separate private directory and a saved release-mode build of the
previous planner (the comparison uses `d175d3c`). Build the current CLI
and checkout helper as above. Pass the previous executable's absolute
path in `BASELINE`. Each run records the hash of both binaries. The
previous arm runs its own planner and queue, including retry dispatch.
All arms use the current trusted grader. Without `--baseline` the
parallel script remains the third workflow.

```sh
set -eu
lab=$(mktemp -d /tmp/swarm-scale.XXXXXXXX)
uv run --locked --script bench/campaign/run.py fetch "$lab" --scale
uv run --locked --offline --script bench/campaign/run.py qualify "$lab" --scale
uv run --locked --offline --script bench/campaign/run.py replay "$lab" --scale --baseline "$BASELINE"
uv run --offline --no-project python -B bench/campaign/report.py "$lab/replay"
```

The next command spends credits. Three rounds rotate all three workflows
through each position. In three rounds, up to 252 sessions could run if
both queues dispatch every issue individually twice and solo retries each
backlog. There is no dollar cap. The historical and scale workloads must
use separate directories.

```sh
uv run --locked --offline --script bench/campaign/run.py live "$lab" --scale --baseline "$BASELINE" \
  --rounds 3 --model "${MODEL:?set MODEL first}" --effort medium --spend-credits
uv run --offline --no-project python -B bench/campaign/report.py "$lab/live" --usd-per-million 0.50 0.05 3
```

Intermediate gates require selected upstream controls that pass on the
seeded base. Final grading also runs Toolz's iteration, dictionary and
function tests and Funcy's full selection including the decorator
argument test that fails on the seeded base. Every candidate must pass
these suites for any fixes to count. The separately frozen checks use
fresh checkouts and stay out of retries. The primary comparison includes
all grading time and failed attempts. Use the same prices for all arms.

### Audit completed Funcy trials

The [retrospective audit](scale_audit.py) takes the private campaign
directory after a live run. It does not launch workers or change the
timed scores. It checks the pinned reference and reopens each saved
candidate by tree identity. It runs four extra upstream modules with
Funcy's test dependency and grades two additional cases on the seeded
base and each candidate. The output directory contains `audit.json`
and the pytest logs. Report these results separately, since the probes
were written after inspecting the candidate patches. The two probes are
now also part of the standard independent checks on new Funcy backlogs.
Use a fresh qualification for new runs. The original live scores in the
archive predate these extra probes.

```sh
uv run --locked --script bench/campaign/scale_audit.py "$lab"
```

## Compare worker effort and retry cost

The `matrix` campaign runs the scale backlogs with Luna high, Terra low,
Terra medium and Luna high followed by Terra high on retry. Each policy
applies to both solo and Swarmspace. Each pair runs consecutively.
The order of policies rotates and the first workflow alternates across
projects and rounds. Every trial starts fresh, including the hybrid trials.
Only unfinished work identified by the first pass and its public checks
can trigger another dispatch. Independent results stay private.

Build the release binary and checkout helper as above. Choose a private
location outside shared temporary directories. The sandbox preflight must
deny reads of a sibling marker. The last driver command spends credits.
Three rounds schedule 48 trials. With the two and three groups measured
on these backlogs, that means 84 calls before retries. There is no credit cap.

```sh
set -eu
lab=$(mktemp -d "$HOME/.swarm-effort.XXXXXXXX")
uv run --locked --script bench/campaign/run.py fetch "$lab" --scale
uv run --locked --offline --script bench/campaign/run.py qualify "$lab" --scale
uv run --locked --offline --script bench/campaign/run.py matrix "$lab" --scale --rounds 3 --spend-credits
uv run --offline --no-project python -B bench/campaign/effort_report.py "$lab/matrix"
```

The report also reads an archived JSON file with the plan and ordered
trial results. It requires the whole matrix, prices each attempt separately
using the plan's [standard Codex rates](https://help.openai.com/en/articles/12642688-chatgpt-rate-card-for-plus-pro-and-business)
and includes final grading time. Compare verified fixes per minute and
credits per verified fix against the corresponding solo row. A hybrid
trial with zero retries measures a fresh Luna high run only.

## Persistent sessions and dynamic concurrency

**Reproduction note.** The session and hybrid experiments below require
the archived CLI and drivers at `eb6c767` on `archive/worker-sessions-2026-12-22`.
On the release line, `--complex` runs fresh workers with explicit slots.
Use the ordinary report for those trials. The archived JSON reports remain
readable without running the experiment.

Use `--complex` to generate two new Python packages offline. Booking has
16 scheduling issues across four files. Orders has 32 fulfillment issues
across eight files. In each package half the issues depend on another
module. Each issue describes a missing feature with a public example.
The base contains stubs and API contracts. These synthetic cases exercise
multi-step changes across modules. They do not measure maintenance on an
established upstream codebase.

Use a fresh private directory outside system temporary paths. Build the
CLI and checkout helper as above and save the earlier release build in
`BASELINE` before rebuilding. For `--complex --baseline`, both queues use
the saved planner so a change to grouping cannot remove the handoffs
under test. Use the pre-pairing build from the
[session comparison](../results/2026-12-22/worker-sessions/README.md).
Its plan has four groups on Booking and eight on Orders. The current
planner can combine each pair into a single worker, leaving no session
to resume. Only the current queue enables `--worker-sessions`
and `--dynamic-jobs`, with four jobs maximum. Solo receives the entire
backlog. All arms allow one retry on unresolved public examples.

```sh
set -eu
lab=$(mktemp -d "$PWD/target/sessions.XXXXXXXX")
uv run --locked --offline --script bench/campaign/run.py fetch "$lab" --complex
uv run --locked --offline --script bench/campaign/run.py qualify "$lab" --complex
uv run --locked --offline --script bench/campaign/run.py replay "$lab" --complex --baseline "$BASELINE"
```

Replay deliberately skips one issue and requires the exact reference
tree after recovery. It exercises dispatch and grading without model
calls. A live run spends credits and saves eligible Codex conversations.
Choose rounds and model before starting. Three rounds rotate workflow
order. The live preflight checks that workers can run the public helper
and cannot read an adjacent marker. Keep run directories private.

```sh
uv run --locked --offline --script bench/campaign/run.py live "$lab" --complex --baseline "$BASELINE" \
  --rounds 3 --model gpt-6.1-terra --effort medium --spend-credits
uv run --no-project --offline python -B bench/campaign/session_report.py \
  "$lab/live" "$lab/results.json" --usd-per-million 0.50 0.05 3
```

The final grader checks scope, API controls, an integrated workflow,
each public example, a withheld example and a separate boundary check.
The boundary check also compares 16 deterministic generated inputs per
issue with the trusted reference. The grader freezes expected values
before dispatch and requires every independent check to fail on the base
and pass on the reference. Hidden checks never guide retries. The archive
includes the checks' hashes, target widths and whether both turns reported
the same thread ID. It omits raw IDs, prompts and model output.
Codex CLI 0.179.0 reports thread totals on resume. The session report uses
the difference from the confirmed prior assignment and retains raw usage
counters. Use the audited archive when reviewing runs made with a queue
that still logs cumulative counts. Token prices here are estimates.

## Multi-module Luna workers with Terra retries

The `hybrid` benchmark tests two solo baselines and two queues on Booking
and Orders. Every Luna high workflow can retry unresolved public failures
once with Terra high. The solo Terra medium control stays on Terra medium.
All workflows use a 420-second per-call limit. The two queues use the same
planner, dynamic concurrency and four slots. The cold queue removes source
excerpts from the worker prompt and starts fresh conversations. The
persistent queue includes the checked source excerpts and resumes a
compatible session when possible. This comparison measures the two changes
together. Two rounds reverse each project's run order.

Each final grade runs four lanes concurrently. One runs project controls,
integration, public and hidden examples. Three divide the independent
checks by issue. Each check still requires a failing base and passes or
fails on the submitted tip. The report records intervals for all four
lanes and refuses incomplete evidence. Use the same private directory and
release binaries throughout. Build and qualify as for the complex cases
above. These commands start from a new directory.

```sh
set -eu
lab=$(mktemp -d "$HOME/.swarm-hybrid.XXXXXXXX")
uv run --locked --offline --script bench/campaign/run.py fetch "$lab" --complex
uv run --locked --offline --script bench/campaign/run.py qualify "$lab" --complex
# This step spends credits. Two rounds normally start 56 calls before retries.
uv run --locked --offline --script bench/campaign/run.py hybrid "$lab" --complex --rounds 2 --spend-credits
uv run --offline --no-project python -B bench/campaign/hybrid_report.py "$lab/hybrid" --archive "$lab/results.json"
```

Two optional follow-ups spend additional credits. Use the same qualified
directory, replace `hybrid` in the driver command with the desired mode
and pass the corresponding subdirectory to the report.

- `explicit` supplies the new absolute checkout to Codex with `exec -C`
  and in the resumed assignment. One round uses 12 calls before retries.
- `chains` gives one worker a prerequisite module and its dependent module
  together. It retains every public check, supplies source excerpts and
  splits unresolved issues on retry. Two rounds use 12 calls before retries.

The report uses the standard credit rates stored in each plan. With
Codex CLI 0.179.0 the completed turn reports cumulative usage on resume.
The archive preserves these counters. The report subtracts the previous
turn only for a confirmed thread match in the same queue pass. Recheck
this behavior when changing CLI versions.

To regrade all original tips serially and compare the full check maps,
run the report from the build used for the live trial. Use the campaign's
Python dependencies and a new output path. This executes saved candidate
code in the gate wrapper and does not call a model.

```sh
uv run --offline --no-project --python 3.12 --with pytest==8.4.2 --with pytest-mock==3.15.1 \
  --with simplejson==3.20.2 --with tomli-w==1.2.0 python -B bench/campaign/hybrid_report.py \
  "$lab/hybrid" --serial --archive "$lab/rechecked.json"
```

## Dependency pairs in upstream repositories

Use the archived revision `eb6c767` for the dynamic `live` comparison
below. The fixed-width follow-up and offline reports work on this line.

`upstream.py` builds eight restoration tasks in each of NetworkX, Werkzeug
and Jinja. Each task replaces a real function body with a stub while
keeping its signature and documentation. Four functions have a caller
in a second file. The task definitions declare the four dependencies.
The planner receives individual tasks through `swarm plan --group-checked`.
The driver requires the four expected helper and caller pairs and retains
the actual group mapping. Earlier campaigns that relied on file-only
grouping need their original planner build to reproduce that grouping.

Use a new private directory outside the checkout and the system temporary
directory. Preparation fetches the pinned sources, runs the negative and
positive controls and checks the restored Git tree against upstream.
Live mode checks sandbox isolation and qualifies separate boundary checks
before dispatch. It requires a signed-in Codex CLI with both models.
The default run spends credits on 54 first-pass calls plus any retries.
Use the same optional `--project networkx`, `--project werkzeug` or
`--project jinja` selection for both phases to narrow the run.

```sh
set -eu
cargo build --locked --release -p swarm-cli -p swarm-queue --bin swarm --example campaign_checkout
lab=$(mktemp -d "$HOME/.swarm-upstream.XXXXXXXX")
uv run --locked --script bench/campaign/upstream.py prepare "$lab"
uv run --locked --offline --script bench/campaign/upstream.py live "$lab" --rounds 3 --spend-credits
uv run --offline --no-project python -B bench/campaign/upstream_report.py "$lab/live" --archive "$lab/results.json"
uv run --offline --no-project python -B bench/campaign/upstream_report.py "$lab/results.json"
```

Across three rounds each workflow goes first, second and third once per
repository. Solo workers get the full backlog. Paired workers start fresh
with source excerpts and up to four dynamic slots. Both Luna high workflows
send unresolved public work to Terra high for one retry. Solo Terra medium
uses Terra medium throughout. Every workflow uses four overlapping grading
lanes. The selected upstream suites run only on the combined submission.
A scope violation or failed control disqualifies that submission. Each
remaining repair must pass public, hidden and independent checks.
Final grading never feeds back into a retry.

The report sums all elapsed seconds and all model calls, including failed
submissions. It compares verified repairs per minute and estimated credits
per verified repair. A round meets the target only if both rates are
defined, throughput at least doubles and unit cost falls. Keep the lab
private. The archive contains counters, fingerprints and check outcomes
and excludes conversation logs and diffs.

The optional `fixed` follow-up uses the same planner, checks, model
policy and four slots with dynamic scheduling disabled. It defaults
to one round of paired work only, with 12 first-pass calls across the
three repositories. Report these later trials separately from the
rotating comparison.

```sh
uv run --locked --offline --script bench/campaign/upstream.py fixed "$lab" --spend-credits
uv run --offline --no-project python -B bench/campaign/upstream_report.py "$lab/fixed" --archive "$lab/fixed.json"
```

For a paired NetworkX trial that failed the upstream empty-graph tests,
`recover-euler` can replay the saved submission and run one targeted Terra
high repair. Choose the failed round from your own results. The driver
requires the recorded tree, unchanged independent checks and a failing
public example of the upstream behavior before the model call. Only the
Euler file can change. The full grade runs again. This diagnostic uses
knowledge of the failed test and must stay outside the original comparison.

```sh
uv run --locked --offline --script bench/campaign/upstream.py recover-euler "$lab" --failed-round 2 --spend-credits
```
