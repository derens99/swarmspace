# Using acceptance checks to schedule a project backlog

Swarmspace solved **four more issue attempts in 9.4% less total time** on
Boltons. It used 2.02 times the weighted tokens. Neither workflow produced
a fully correct backlog in any run. The opportunity here is to return more
useful changes per minute for review. The result does not support automatic
merging. A [separate transfer test](faker/README.md) uses a different project.

The experiment covers 20 historical [Boltons](https://github.com/mahmoud/boltons)
changes, divided into three backlogs. We ran each backlog twice in reverse
workflow order. One Codex session handled each solo backlog. Swarmspace
distributed the same backlog across three Codex sessions and returned one
integrated branch. Both used GPT-6 Luna at medium effort.

| Both rounds | Solo Codex | Swarmspace |
|---|---:|---:|
| Issue outcomes passing the grader | 24/40 | 28/40 |
| Backlogs passing every check | 0/6 | 0/6 |
| Total elapsed | 210.67 s | 190.89 s |
| Seconds per passing issue | 8.78 | 6.82 |
| Codex sessions | 6 | 18 |
| Weighted token usage | 1,880,375 | 3,802,885 |
| Completion signals | 3 | 2 |
| Completion signals on incomplete branches | 3 | 2 |

A passing issue needs a valid submission, a passing project gate, its public
example and all its selected upstream regression tests on the same submitted
tree. Each trial has a 360 second and 2.5 million usage unit ceiling.
Each fresh input token costs 10 units, each cached input 1 and each output
token 50. Units do not represent actual charges. Solo completion means the
model said DONE. Swarmspace completion means the coordinator verified all
public checks. Neither signal earns points.

## Paired results

| Batch | Round | Ran first | Solo passed | Team passed | Solo seconds | Team seconds | Solo units | Team units |
|---|---:|---|---:|---:|---:|---:|---:|---:|
| A | 1 | solo | 3/5 | 3/5 | 39.60 | 30.24 | 333,339 | 592,297 |
| B | 1 | team | 5/7 | 6/7 | 30.60 | 31.41 | 247,668 | 567,387 |
| C | 1 | solo | 5/8 | 7/8 | 39.48 | 34.33 | 395,233 | 723,438 |
| A | 2 | team | 3/5 | 3/5 | 31.87 | 34.94 | 281,640 | 606,015 |
| B | 2 | solo | 6/7 | 5/7 | 40.47 | 26.95 | 341,828 | 593,076 |
| C | 2 | team | 2/8 | 4/8 | 28.65 | 33.02 | 280,667 | 720,672 |

| Subset | Solo passed | Team passed | Solo seconds | Team seconds | Team / solo usage |
|---|---:|---:|---:|---:|---:|
| Round 1 | 13/20 | 16/20 | 109.68 | 95.98 | 1.93× |
| Round 2 | 11/20 | 12/20 | 100.99 | 94.91 | 2.12× |
| New issues B and C | 18/30 | 22/30 | 139.20 | 125.71 | 2.06× |

Both rounds favored Swarmspace in aggregate. It was faster in three of six
pairs, solved more in three, tied twice and solved fewer once. It won on
both dimensions in the same pair only once. All four net additional solves
came from batch C, specifically histogram handling and exception rendering
in each round. Remove batch C and both solve 17/24. The second solo C
session stopped after editing two files. Even removing just that pair,
Swarmspace solved 24/32 in 157.87 seconds and solo solved 22/32 in 182.02.
There were three distinct backlogs. The two rounds repeat the same inputs.
Do not treat the 40 issue attempts as 40 independent experiments.

## Failures and scope

| Batch | Round | Workflow | Missed public examples | Missed upstream regressions | Completion signal |
|---|---:|---|---|---|---|
| A | 1 | solo | None | B03, B05 | No |
| A | 1 | team | B05 | B03, B05 | No |
| B | 1 | team | None | B06 | Yes |
| B | 1 | solo | B09 | B06, B09 | Yes |
| C | 1 | solo | B17, B19 | B17, B18, B19 | Yes |
| C | 1 | team | None | B18 | Yes |
| A | 2 | team | B03, B05 | B03, B05 | No |
| A | 2 | solo | None | B03, B05 | No |
| B | 2 | solo | None | B06 | Yes |
| B | 2 | team | B06, B09 | B06, B09 | No |
| C | 2 | team | B13, B16, B20 | B13, B16, B18, B20 | No |
| C | 2 | solo | B13, B16, B17, B18, B19, B20 | B13, B16, B17, B18, B19, B20 | No |

Public tests passed on three solo branches and two Swarmspace branches.
Every one of those five missed an upstream test. One solo run on A reported
access problems despite submitting changes to all five files. The recorded
commands completed without errors. The final grade uses the submitted code.

### What one rejected submission cost

In round two of C the queue rejected three changes from one worker when the
existing file-rotation test failed. A [separate replay](isolation.py) applied
each component to the last accepted tip. Only the name-validation change
passed both its public check and the integration gate. The combined tree
with that change then passed one more upstream regression. [Replay data](isolation.json)
show 4.07 seconds of additional public checks and setup. This used the
original private Git objects and no model calls. It was exploratory and
does not change the live results. Keeping independent changes separately
reviewable inside a worker submission is a promising next step.

## Why try this

Small isolated issues make it hard to earn back the startup cost of planning
and reviewing every patch. The [single-request test](../edit-context/README.md)
showed this even when the first worker could answer in one response.
[Research on scaling agent systems](https://arxiv.org/abs/2512.08296)
suggests that the dependency structure of the work matters. In
[CooperBench](https://github.com/cooperbench/CooperBench), agents can struggle
when edits must fit together. [ChainSWE](https://arxiv.org/abs/2607.02606)
highlights the importance of grading several changes on a shared codebase.
Those results motivate the experiment. They do not establish that this
scheduler will work for a given project.

The new part in Swarmspace is using the same trusted policy for initial
work discovery, file assignment and final acceptance. Each required check
lists the files it may need. The coordinator runs the checks on the original
commit. A failure activates its files. A check that touches multiple active
files links them into one assignment, including through other overlapping
checks. Passing work alone never activates a file. The scheduler packs the
resulting groups into a limited number of Codex sessions, estimated from
file count, issue count and example length. Each worker can see the full
objective and has an exact write scope. The coordinator checks each
integration and retests the combined branch. The team used ordinary
editing. No planner, language-specific edit format, reviewer or correction
round contributed to this comparison.

This only applies to work that is already described by trusted checks and
known file boundaries. An inaccurate map can split a real dependency or
concentrate most of the work on a single worker. These issues came with no
passing tasks at the start. The CLI tests exercise skipping satisfied work.
The timing excludes writing the requests, finding the scopes, authoring
public checks, getting the code onto disk and the external grader. The
coordinator runs the baseline, worker setup, integration and public
verification inside its timer. Solo can read the checkout and perform all
changes in one session. It pays for the same final public tests. Each arm
freezes one submitted tree before private grading. Scoring a partial branch
does not imply that Swarmspace labeled the whole goal verified.

## Check the numbers

The [protocol](protocol.md) describes the commitments made before the first
live session. The [issue descriptions](requests_public.py) use historical
issue titles and behaviors from the [upstream profile](../../../real-repo/boltons.json).
The policy uses the paths changed by each upstream fix. This supplies both
workflows with knowledge that a real maintainer might have to discover.
The base contains the existing tests. The new upstream regression files
and the reference implementations stay outside the coding checkout.
The original gate runs tests for the affected modules and deselects tests
that the historical changes replace. B19 introduced a new test module.
An initial qualification tried to include it in the baseline and failed
with a pytest usage error. The corrected gate considers only existing
modules and reserves the new one for independent grading.

Use [report.py](report.py) to recheck the arithmetic and assignment
invariants from the archived [plan](plan.json), [qualification](controls.json)
and [outcomes](results.json). No model account or network is needed.
Each public and private qualification pair lists the original exit code
followed by the reference exit code. The expected values are 1 and 0.
The existing tests must pass on both.

```sh
d=bench/results/2026-12-16/backlog
uv run --offline --no-project python -B "$d/report.py"
```

## Repeat with live agents

The following POSIX shell commands consume real Codex usage. They require a
trusted macOS machine, uv, Git, Rust 1.87 and an authenticated Codex CLI
in `CODEX_APP_RUNTIME_CLI_PATH`. Run from this checkout. Allow the full
series to finish before running any other suite. Worker calls within the
current team can run concurrently. Results vary with model sampling,
caching and service load.

```sh
set -eu
d=bench/results/2026-12-16/backlog
dest=$(mktemp -d /private/tmp/swarm-backlog.XXXXXXXX)
export SWARM_HOME="$dest/home" UV_CACHE_DIR="$dest/uv"
mkdir "$SWARM_HOME"
cargo build --locked --release -p swarm-cli
uv venv --python 3.12 "$dest/env"
py="$dest/env/bin/python"
uv pip install --python "$py" pytest==8.4.2
url=https://github.com/mahmoud/boltons.git
git init -q --bare "$dest/base.git"
git init -q --bare "$dest/history.git"
git -C "$dest/base.git" fetch --no-tags "$url" \
  1d525271754ed7aea7f2347ed16ddbcedb1097a3:refs/heads/main
revs=$(uv run --no-project python -B -c 'import json
p = json.load(open("bench/real-repo/boltons.json"))
print(p["base"], *(t["revision"] for t in p["tasks"]))')
git -C "$dest/history.git" fetch --no-tags --depth=2 "$url" $revs
uv run --offline --no-project python -B "$d/project.py" "$dest/control" \
  "$dest/base.git" "$dest/history.git" "$py"
uv run --offline --no-project python -B "$d/project.py" "$dest/live" \
  "$dest/base.git" "$dest/history.git" "$py" "$dest/control" \
  "$PWD/target/release/swarm" 2
cp "$dest/control/controls.json" "$dest/live/"
uv run --offline --no-project python -B "$d/report.py" "$dest/live"
```
