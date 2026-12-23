# A matched Codex comparison

[Read the December 14 results](../results/2026-12-14/head-to-head/README.md)
or reproduce the summary from this repository's root without using any models.

```sh
archive=bench/results/2026-12-14/head-to-head
uv run --offline --no-project python bench/head_to_head/report.py "$archive"
uv run --offline --no-project python bench/head_to_head/test_report.py
```

On macOS, add `--replay` to the `report.py` command to apply every archived diff to the fixture in a
temporary Git index, verify its tree ID and rerun the visible and independent
checks. This executes code from the archive. Review patches first and use
only a trusted archive. The wrapper denies network and file writes and
removes credentials from the environment. It does not isolate every local
file. Replaying requires Git, uv, Python and `sandbox-exec`. It needs no
Codex account, Gas Town installation or Swarmspace binary.

## What the experiment measures

One small Python storefront, [seven tasks](../protocols/fixture-scale/tasks)
and two workloads. Tasks 01 and 02 add inventory and coupon modules. Tasks
03 to 07 add currency conversion, audit logging, warehouse routing and two
discounts. Both discount workers edit the same code, tests and specification.
Every worker gets one task. The difference between workloads includes both
more workers and harder integration. It cannot isolate the effect of worker
count.

Each trial starts at the same commit. [The worker](worker.py) uses Codex
with GPT-6 Luna at medium effort, one ephemeral turn, no web search or
subagents, the same filesystem rules and no model API keys. The controller
substitutes the same instructions about testing and commits at the end
of each task. Workers leave changes on disk. The controller owns the tests
and commits. Task file hashes are matched across treatments. Paths, tool
context, generated text and prompt cache hits can differ.

- **Swarmspace** runs its own scheduler, isolated clones, test gate and
  integration queue. It uses `swarm run` with one job per task, no memory,
  broker, slots or automatic merge. It retries failed tasks with `swarm resume`.
  If the initial run records an empty patch as complete, the harness can
  submit the outstanding set in a fresh run at the verified tip.
- **Codex worktrees** uses ordinary detached Git worktrees in a reusable pool.
  A Python controller launches Codex, commits each patch, cherry-picks it in
  completion order and runs the suite before keeping the change. It handles
  failures and retries. This is a scripted worktree baseline. A developer
  working manually would have to do some of those steps.
- **Gas Town** uses a fresh rig and crew branches, a local file remote,
  Beads issues, `gt mq submit`, `gt refinery ready`, `gt refinery claim` and
  `gt mq post-merge` or `gt mq reject`. The controller checks the issue,
  rig, branch and tip and performs the same Git and test steps as the
  worktree baseline in the Refinery checkout. Headless operation leaves
  tmux nudges unanswered. No Mayor, Witness, autonomous Refinery agent or
  extra model turns are included.

The controller runs a baseline and gates individual candidates. A conflict,
failed gate or empty patch gets at most one new worker turn from the accepted
tip with the original task. The independent grader never triggers a retry.
It checks the integrated tree after each attempt using the visible suite,
[held-out feature cases and a regression case](../protocols/fixture-scale/scoring/score_scale.py).
For five tasks it also requires ten items priced at 1,001 cents with gold
membership to total 8,559 cents after applying both discounts in order.
The task score counts only the feature cases. A complete trial passes
every check. These cases sample the specification and cannot prove full
correctness.

Time is the sum of `wall_s` across attempts, from the baseline through
integration, including worker time and retries. Independent grading time
and initial provisioning are separate. Swarmspace creates its worker clones
inside the timer. For the other two workflows `workspace_setup_s` covers
resetting the existing pool or creating the rig and crew. All exclude
one-time installation, pool creation, starting the database, preparing
the fixture and creating the initial integration repo. Failed trials stay
in the timing and cost summaries.

Cost uses [standard API rates](https://developers.openai.com/api/docs/pricing)
in USD per million tokens. The formula is
`((input - cached) * 0.10 + cached * 0.01 + output * 0.50) / 1_000_000`.
Codex reports total input including cached tokens. This estimates the
model cost of every worker turn, including failed attempts. It excludes
hardware, developer time and any real ChatGPT plan charges.

The operator makes no patch edits, conflict decisions or retry choices
during a trial. Count automated retries and work still failing checks
after the retry separately. Unresolved trials indicate follow-up work.
The experiment cannot rank human minutes, setup effort or review burden.

## Repeat the live experiment

The commands below consume real Codex usage. Use a fresh scratch directory,
a free localhost Dolt port, and the versions in the linked report. Have
`gt`, `bd`, `dolt`, Git and uv on PATH. Set `MATCH_CODEX` to the absolute
path to a Codex CLI logged in with ChatGPT. Use a machine with no other
active test suite. On macOS in a shell at the repository root, run

```sh
set -eu
export LAB="$(mktemp -d /private/tmp/ssmatch.XXXXXXXX)"
export SWARM_HOME="$LAB/swarm_home"
export MATCH_POOL="$HOME/.codex/worktrees/$(basename "$LAB")"
export MATCH_CODEX="${MATCH_CODEX:-$CODEX_APP_RUNTIME_CLI_PATH}"
cargo build --release --locked -p swarm-cli
mkdir "$LAB/home" "$LAB/bin"
cp target/release/swarm "$LAB/bin/"
export PATH="$LAB/bin:$PATH"

(
  export HOME="$LAB/home" GIT_CONFIG_NOSYSTEM=1 GIT_TERMINAL_PROMPT=0
  export DOLT_CLI_DISABLE_METRICS=1 GT_TELEMETRY_DISABLED=1 BEADS_NO_DAEMON=1
  git config --global user.name 'Test Operator'
  git config --global user.email bench@example.invalid
  dolt config --global --add user.name 'Test Operator'
  dolt config --global --add user.email bench@example.invalid
  cp -R bench/protocols/fixture-scale/repo "$LAB/trial"
  cd "$LAB"
  git init -q -b main trial
  git -C trial add .
  GIT_AUTHOR_DATE='1797227944 -0500' GIT_COMMITTER_DATE='1797227944 -0500' \
    git -C trial commit -qm base
  gt install hq --dolt-port 24368
)
for n in 1 2 3 4 5; do
  git -C "$LAB/trial" worktree add --detach "$MATCH_POOL-$n/storefront" main
done
```

Each workflow occupies every position once per workload. Run the following
sequentially. Each new trial requires a fresh output directory. A missing
completion or a missing usage record stops the experiment.

```sh
for group in "2 1 swarm worktrees gastown" "5 1 gastown worktrees swarm" \
             "2 2 worktrees gastown swarm" "5 2 swarm gastown worktrees" \
             "2 3 gastown swarm worktrees" "5 3 worktrees swarm gastown"
do
  set -- $group
  workers=$1
  rep=$2
  shift 2
  for arm in "$@"; do
    uv run --offline --no-project python bench/head_to_head/compare.py \
      "$LAB" "$arm" "$workers" "$rep"
  done
done
uv run --offline --no-project python bench/head_to_head/report.py \
  "$LAB/archive" --collect "$LAB" --replay
```

Collection checks the identity of each trial, the exact tasks retried, the
task and log hashes, the usage counters, the cost estimates and the recorded
Git trees. Keep only the archive for sharing. The raw logs can contain
local paths and worker messages. After checking the archive, stop the
temporary database and remove the clean benchmark worktrees.

```sh
(cd "$LAB/hq" && HOME="$LAB/home" gt dolt stop)
for n in 1 2 3 4 5; do
  git -C "$LAB/trial" worktree remove "$MATCH_POOL-$n/storefront"
done
```
