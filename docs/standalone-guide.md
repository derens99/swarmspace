# Swarmspace standalone guide

Start with the [local quickstart](../README.md). Run project scripts from the
Swarmspace repository root. For the installed binary, use `swarm help <command>`.

- [Command reference](#commands) and [requirements](#requirements)
- [Goals](#from-a-goal-to-a-review-branch), [task files](#planning-dependencies-and-budgets) and [running agents](#run-agents)
- [Profiles](#profiles), [merging](#automatically-integrate-into-local-main) and [review](#review-the-next-action)
- [Worker assists](#worker-assists), [task mail](#task-mail) and [MCP](#visualization-mcp--swarm-blocks)
- [Security](#security-model), [snapshots](#file-snapshots) and [benchmarks](#benchmarks)

## From a goal to a review branch

On a project with a trusted runner and a test command in `swarm.toml`, try

```sh
swarm goal "Add CSV export and document it" . --execute --jobs 2 --no-auto-merge
```

Swarm plans the tasks, checks the starting commit and tests the changes
together. After a successful branch run it prints a Git command to review
the exact diff. Omit `--execute` to stop after planning. Use
`--no-auto-merge` to keep the branch even if local automatic merging is enabled.

Without a project configuration, supply a test command. This example runs
at most two workers and checks the completed feature before you review it.

```sh
swarm goal "Add CSV export and document it" . --execute --no-auto-merge \
  --jobs 2 --test 'make test' --final-check 'make check-csv-export'
```

`--test` overrides `[gate] full_cmd`. The worker limit comes from
`[profile] max_concurrent_agents` when a configuration is loaded, otherwise
it defaults to two. `--jobs` overrides the limit. `--max-tasks` controls how
many tasks the planner can create. Set `--max-tasks 1` to send the request
straight to one worker and keep the queue and checks. For example, with
an authenticated Codex CLI, run

```sh
swarm goal "Add CSV export and document it" . --execute --no-auto-merge \
  --max-tasks 1 --test 'make test' --final-check 'make check-csv-export' \
  -- "${CODEX_APP_RUNTIME_CLI_PATH:-codex}" exec --ephemeral --sandbox workspace-write \
  -c 'model_reasoning_effort="medium"' -
```

A combined check can catch interactions
that pass separate task tests. It runs after all tasks land, including after
a retry, and a failure blocks automatic merging and opening a PR.
If a worker submits no patch and has no task-specific acceptance check,
Swarm prints a warning. The task can still count as complete. Use a
feature-specific `--final-check` to catch a missing implementation.

For a goal another agent can finish, use a [local goal session](goal-sessions.md).
The project supplies named checks for the desired result and existing
behavior. An optional list of files permits one correction of the combined
result. The session keeps one local branch, defaults to at most two workers
and never merges.

```sh
swarm goal "Add CSV export and document it" . --execute \
  --policy "$HOME/.config/swarm/export.json" --test 'make test'
```

Use `swarm inspect . --run <goal-id> --json` to see the next action and
`swarm resume <goal-id>` to continue under the original limits.

To [preview likely source files](goal-sessions.md#preview-source-paths),
use `swarm goal "your request" . --suggest-paths`. Add `--policy <file>`
for per-check suggestions, or use `--draft-policy` to emit a reviewable starter
policy JSON (with `work_paths`, `repair_paths`, and starter `checks`). Both
read-only modes run locally without a model.

When the files are known, add [`work_paths`](goal-sessions.md#give-workers-separate-files)
to the trusted policy. The default is one worker with no planner call.
For independent changes, `--max-tasks 2` lets the planner propose disjoint
file assignments. The queue enforces those assignments and can recheck a
submitted patch after an interruption without calling the model again.
After a failed gate, a retry can correct the saved edits in place.
It gets the failing expression and compiler guidance when available.
A check can opt in to sharing its failure output with the correction worker
using `"feedback": true` (off by default).

For a [backlog with executable checks](goal-sessions.md#schedule-a-backlog),
map each required check to its `paths` within `work_paths`. Swarmspace
assigns files from failing checks, keeps overlapping requirements together,
and runs all checks on the combined result. With this mapping, `--jobs 3`
allows three independent groups to run concurrently without a planner.
Put issue details in each check's `example`. Workers can receive excerpts
from their assigned source files. When a multi-component worker fails the
project gate, the queue salvages passing components independently. With
`repair_paths` set, the correction pass retries only still-failing components
in parallel. If your test runner already reports individual outcomes,
[use a single trusted suite](goal-sessions.md#verify-a-project-suite)
to verify all checks in one fresh checkout per revision (with optional
per-check failure `detail` when a check sets `"feedback": true`). See
[scripts/codex-goal.sh](../scripts/codex-goal.sh) for a scoped Codex runner example.

`swarm inspect`, `swarm next`, `swarm pr` and MCP `swarm_status` report
`goal_verdict` separately from task completion and publication. **Verified**
requires a passing gate and outcome evidence on the candidate. **Failed**
records a mismatch. **Unverified** means the evidence is insufficient.
`swarm inspect` and `swarm pr` also report `outcome_checks_passed`, the number
of outcome checks behind a verified verdict, and warn when it is below two.
A completed queue can still have an unverified goal.

## Quick Install

For the 0.4.0-dev checkout, build the CLI from the repository root.

```sh
sh scripts/install.sh --from-source
export PATH="$HOME/.local/bin:$PATH"
swarm --version
```

The installer writes `~/.local/bin/swarm`. Use `--dir <dir>` to change the
destination. To build without installing, run `cargo build --release --locked
-p swarm-cli` and use `target/release/swarm`.

### Binary archives

Check [GitHub Releases](https://github.com/derens99/swarmspace/releases)
for the tag and your platform first. For a published tag, pass
`--version <tag>` to `sh scripts/install.sh`. Without a version the installer selects the
latest published release, which can lag this checkout. The installer checks
the archive against `SHA256SUMS.txt`. For a private repository, authenticate
with `gh auth login` first. Packages target Apple Silicon and Intel Macs
and x86-64 Linux. Build from source on other supported architectures.

### Homebrew

Copy the [formula](../Formula/swarmspace.rb) into a local tap. Skip the
first command if you already have this tap.

```sh
brew tap-new local/swarmspace
cp Formula/swarmspace.rb "$(brew --repository local/swarmspace)/Formula/"
brew install --HEAD local/swarmspace/swarmspace
```

`--HEAD` builds `main` using your Git access. For the published version,
omit `--HEAD`. The release workflow updates the stable source URL and
checksum after publication. For a private repository, use the
authenticated Git checkout and `sh scripts/install.sh --from-source`
if Homebrew cannot download the source archive.

## Requirements

- **Platform:** macOS or Linux only. The code uses `std::os::unix`.
- **Git:** every run needs Git 2.29 or newer (`swarm` uses
  `git fetch --no-write-fetch-head`). Runs that land with `--gate-lanes` above 1
  outside train mode need Git 2.40 or newer, because they use
  `git merge-tree --merge-base`. `swarm run` checks the `git --version` output
  at startup and fails with "is too old" before doing any work. An unrecognised
  version string is not refused.
- **Build:** Rust 1.87.0, pinned in `rust-toolchain.toml` (`rust-version = "1.87"`).
  The crates have no external dependencies.
- **Shell:** the scripts in `scripts/` and `.swarm/` are POSIX `sh`. The test
  suite needs Git 2.40 or newer and a POSIX `sh` (it passes under `dash`).

## Commands

| Command | Purpose |
| --- | --- |
| `swarm init [<repo>] [--calibrate] [--json]` | Detect repository ecosystem, default test/check commands, installed agent runners, and optional enhancer CLIs (`ctags`, `ast-grep`, `rg`, `cargo-nextest`, `turbo`, `nx`), and optionally run `swarm calibrate` |
| `swarm calibrate <repo> <full-cmd> [--fast <fast-cmd>] [--local] [--budget <secs>] [--skip-concurrency] [--gate-wrapper <cmd>] [--disk-floor-gb <gb>] [--json]` | Measure cold/warm/fast gates, RAM, disk, and lock exclusivity, then write `swarm.toml` (or `.swarm/local.toml`) |
| `swarm run <repo> <new-branch> <run-dir> [<test-command>] [flags] <task-file>... -- <runner> [args...]` | Run agents and integrate their work (`<test-command>` optional when `swarm.toml` configures `[gate]`, or pass it as `--test <cmd>`, with `[gate] full_cmd` or `--test`, a first word that is a task file (a file that is not executable, is named `.md`, `.markdown` or `.txt`, or starts with `---`) is a task file and not the test command. Without them it is refused as a missing test command) |
| `swarm slots <status\|prune\|reset> [<repo>] [--all] [--max-gb <n>]` | Inspect, prune, or reset persistent fixed-path warm slots |
| `swarm broker [status \| --socket <path> --idle-exit <secs>]` | Run or query the Unix-domain-socket priority build broker |
| `swarm heavy [--priority <gate_full\|gate_fast\|repair\|self_check\|background>] [--shim <tool>] [--worker <id>] -- <cmd>...` | Run a heavy build/test command gated through the build broker |
| `swarm land-staged <repo> [--target <branch>] [--ref <staged-ref>]` | Fast-forward a staged publish ref (`refs/swarm/staged/<branch>`) onto `<branch>`. With several pending tips it lists them and needs `--ref` |
| `swarm goal <spec> <repo> [--max-tasks <n>] [--auto-route \| --no-auto-route] [--contract-first] [--out-dir <dir>] [--json] [--execute] [--policy <file>] [--jobs <n>] [--test <cmd>] [--final-check <cmd>] [--profile <fast\|safe\|strict\|proof>] [--eager-workers] [--reuse-landed-baseline] [--auto-merge \| --no-auto-merge] [--open-pr] [--model <name>] [--effort <low\|medium\|high\|xhigh\|max>] [-- <runner> [args...]]` | Slice a high-level goal into dependency-ordered tasks (statically routing scoped multi-file goals with zero planner tokens by default when using the built-in runner, or pass `--no-auto-route` to always call the planner) and optionally run them, printing a non-blocking readiness check on open-ended prompts. `--model` and `--effort` set up the built-in Claude Code runner and are refused with a runner after `--` |
| `swarm challenge <repo> <policy.json> <new-dir> -- <runner> [args...]` | Compare candidate fixes against an independent oracle and [review the resulting patch](challenge.md) |
| `swarm plan <repo> <task-file>... [--group-checked <dir>] [--json]` | Predict dependency waves, co-change coupling, cross-task interface hazards, and conflicts without running agents |
| `swarm verify <repo> [<base>..<head> \| --run <dir>] [--test <cmd>] [--mutation-budget <n>] [--min-kill <pct>] [--mutation-timeout <seconds>] [--gate-wrapper <cmd>] [--json]` / `swarm verify <repo> <base>..<head> --independent <file> [--independent <file>]... [--gate-wrapper <cmd>] [--json]` / `swarm verify <repo> --compare <ref-a> <ref-b> --probe <cmd> [--input <val>]... [--inputs-file <path>] [--gate-wrapper <cmd>] [--json]` | Verify a diff or recorded run with diff-targeted mutation proofs (default `HEAD~1..HEAD`), run independent checks on both revisions, or compare two candidate revisions across probe inputs with the differential disagreement oracle |
| `swarm inspect <repo> [--run <dir>]... [--goal run-clarity] [--json]` | Check final task outcomes, local Git history, destination and cost. Without `--run` it uses the most recent run recorded for the repository and names it on stderr |
| `swarm improve <repo> --policy <file> [--goal <text>] [--json] [--execute --test <cmd> --jobs <n> --max-rounds <n> --max-cost-usd <usd> -- <runner> [args...]]` | [Audit and fix mapped requirements on a review branch](improvement.md) |
| `swarm next <repo> [--autopilot \| --policy <file>] [--goal run-clarity] [--run <dir>]... [--observation <file>]... [--json]` | [Review the next action](#review-the-next-action) or find out why to stop. With none of `--run`, `--observation`, `--autopilot` and `--policy` it uses the most recent run recorded for the repository |
| `swarm autopilot <repo> [--goal run-clarity] [--policy <file>] [--run <dir>]... [--execute [--auto-merge \| --no-auto-merge]] [--max-iterations <1..=100>] [--until-empty] [--timeout <seconds>] [--max-cost-usd <usd>] [--on-failure <pause\|skip>] [--repair]` | [Preview or run unattended local tasks](autopilot.md) with pinned checks, quarantine, cumulative budgets, and file permissions |
| `swarm autopilot <repo> --acknowledge <attempt>` | Acknowledge an earlier Autopilot attempt |
| `swarm feedback <repo> --history [--json]` | Read local decisions |
| `swarm feedback <repo> [--autopilot \| --policy <file>] [--run <dir>]... [--observation <file>]... [--goal run-clarity] (--accept\|--reject\|--defer\|--reopen) <id> --reason <text> [--until YYYY-MM-DD] [--json]` | Record a decision on a proposal (same inputs as `next`) |
| `swarm memory <repo> [--memory-dir <dir>]` | Show what earlier runs on a repository learned: conflict-prone files, flaky tests, learned file-to-test sensitivity edges, gate times, notes |
| `swarm pr <run-dir> [--open] [--base <branch>] [--title <title>] [--draft] [--out <file>] [--no-push]` | Write a run report. Add `--open` to create a pull request through `gh` |
| `swarm resume <run-dir> [--auto-merge \| --no-auto-merge] [--final-check <cmd>] [--post-merge <cmd>] [--prune-workspaces] [-- <runner> [args...]]` | Retry tasks that did not land, optionally with a different runner |
| `swarm merge <repo> <branch> [--run <dir>] [--final-check <cmd>] [--post-merge <cmd>]` | Merge a finished run branch into the checked-out branch and print the rollback ref |
| `swarm rollback <repo> <rollback-ref> [--discard-later-commits]` | Undo a merge or publish that Swarm made. Saves the current tip under `refs/swarm/pre-rollback/` first |
| `swarm viz <run-dir> [--out <html-path>] [--serve [port]]` | Visualize a run |
| `swarm mcp [--data-dir <dir>] [--app-html <path>]` | Serve MCP over stdio |
| `swarm workspace create\|list\|changes\|destroy` | Manage [file snapshots](#file-snapshots) (`--apfs`, `--overlay`, `--lazy`) |
| `swarm --version`, `swarm help [<command>]`, `swarm <command> --help` | Version, command list and per-command help |

## Maturity

Serial landing and `--land` (the `fast` profile default) are the measured
defaults. Gate lanes and dynamic `.swarm/spawn` tasks are experimental.
The built-in Claude runner allows the `.swarm/note`, `.swarm/notes`,
`.swarm/spawn` and `.swarm/blocked-on` helper commands. Custom runners retain
their own permissions. Codex dynamic-DAG workers receive write access only to
their private worker slot through `--add-dir`. Runners must support that flag
to use spawn and blocked-on requests.
Shared notes have one live run, and gate lanes and dynamic tasks have none.
`--tournament`, `--baton`, `--radar`, `--witnesses`,
`--commutativity-check`, `--commutativity-probe` and `--cross-audit` were
removed after `v0.2.0`: in the one live n=3 sweep, plain `--land` took 108 s,
against 234 s for `--tournament` and 152 s for `--baton --radar`, and the three
integrity options had only scripted evidence. `swarm run` now rejects them as
unknown options. See [Project status](status.md) for what has been
measured.

Library callers can apply evaluated plan changes through
`RunContext::with_plan_coordinator`. A blocking prerequisite saves the
requester's draft and queues one restart behind verified prerequisite work.
Resume uses the manifest's committed revision to recover the change.
See [Design 0002](design/0002-agent-communication.md).

## Run agents

Build the CLI and give each agent a task file. The runner receives its task on
stdin and starts in a private clone of the source repository's committed HEAD.
The following command uses an authenticated Codex CLI.

```sh
cargo build -p swarm-cli
target/debug/swarm run /path/to/repo integration/first-run /tmp/swarm-first-run \
  'cargo test --locked' /path/to/tasks/{1,2,3,4,5}.md -- \
  codex -a never exec --sandbox workspace-write -
```

Use a new local branch name and a new run directory outside the source
repository. The runner can leave edits on disk or commit them. Swarm stages all
fetches and worktree commits in an isolated bare `<run-dir>/objects.git` (using
read-only alternates to the source repository), keeping the source repository's
object store untouched until the final publish. By default, Swarm packages each
successful runner's final tree, cherry-picks submissions in arrival order, and
tests each candidate against the last accepted commit. The test command must
pass on the starting commit and leave tracked files intact. It runs in a clean
checkout of that commit, without ignored or untracked files such as
`node_modules` or `.venv`, so it must install what it needs (for example
`'npm ci && npm test'`). The runner's program is checked before anything runs:
a name is looked up on `PATH`, and a relative path such as `./agent.sh` is
resolved in the directory where `swarm` was started. A local runner file must
be executable unless you invoke it through an interpreter such as `sh`.

The finished run publishes the accepted commits to the new local branch in one
ref update. If a task conflicts, fails its tests, or its runner fails, Swarm
records the rejection, continues with the other tasks, and exits with status 1
after publishing. A command line that cannot be read (an unknown option, a
missing argument or a bad value) exits with status 2 and prints the usage line.
A request that is refused before any work starts, such as a runner program that
cannot be found, a task file that does not exist or a run directory that
already exists, exits with status 1 and names what was wrong. Review the branch
with ordinary Git commands. The run directory contains worker checkouts,
agent and test logs, and `results.tsv` with checkout, agent, queue, merge and test
times, conflict rate, and landed changes per hour. An initial `accepted` row can
be superseded if full verification quarantines that task. The final publication
record gives the destination ref and commit. `# published` identifies the updated
branch, `# staged` points to work available through `swarm land-staged`, `# noop`
records an unchanged destination, and `# conflict` records a failed publication.
`summary.json` exposes the same destination under `publication` and distinguishes
the fully verified commit (`verified_tip`) from the most recent candidate (`fast_tip`).
A `# task` comment maps the worker ID to the task name. A `# task_final`
comment updates the outcome or detail of an existing task row.
For a direct publish that moves an existing branch, look for `rollback_ref=`
on the publication line. When reusing a branch that differs from `HEAD`,
workers still start at `HEAD`. Replaying their work can leave the branch
unchanged even when the queue accepted tasks.

All `swarm run` flags below go after the test command and before `--`.

## Review the next action

Use the directory from a local run. For a small example with scripted workers,
`sh scripts/try-local.sh` prints commands for a partial run and its retry.
After the retry, inspect the `run-resume` directory. The three task checks
and the independent combined check should give a `verified` verdict.

```sh
swarm inspect . --run /tmp/swarm-first-run --json
swarm next . --goal run-clarity --run /tmp/swarm-first-run
```

Both commands are read-only. They use local Git and the selected records.
They never contact a model, run a check, create a task or trigger a merge.
A completed run ends with “Run finished”, each `Why` line behind a goal
verdict that is not `verified`, and `Next step` lines with the command to review,
merge (`swarm merge`), open a pull request for or roll back the work. A task
that submitted no changes and has no `accept:` command is counted and named
instead. After `swarm rollback`, both say so and name the
`refs/swarm/pre-rollback/...` ref that holds the work. If the run is incomplete,
review the evidence before deciding whether to resume it. A retry linked
to the original run updates the recommendation automatically.

To record your decision, repeat the inputs and supply the current proposal ID.
Accepting a recommendation records a preference only. The existing automatic
merge setting still applies when you explicitly launch a run.

```sh
swarm feedback . --run /tmp/swarm-first-run --accept "$id" --reason "Keep the verified work"
swarm feedback . --history
```

See [Local decision review](local-review.md) for observations, deferrals,
reopening a decision and the five-decision trial.

### Let Swarmspace choose and finish a task

After [setting up the local policy](autopilot.md), preview the next
choice or start one bounded session from clean local `main`.

```sh
swarm autopilot .
swarm autopilot . --execute --auto-merge
```

Swarm checks the baseline, dispatches one worker in a private checkout
and requires an in-scope change that passes both the project and goal
checks. It verifies the final tree again before moving local `main`.
Omit `--auto-merge` to keep a branch for review. The policy, checks and
worker must be trusted. Nothing is scheduled.

The [local policy](autopilot.md#discover-work) can also scan recent runs,
marked follow-ups and gaps in the plugin guides. Use `swarm next . --autopilot`
to see the evidence. In Swarm Blocks, **Next Autopilot run** lets you choose
a trusted worker for this checkout. Saving a selection leaves the current
run alone.

## Profiles & Automated Lifecycle

### Automatically integrate into local main

Automatic merging requires a caller-supplied `--final-check` that exercises
the combined behavior independently of the project gate and task checks.
This applies to `run`, `goal --execute`, merging resumes and the local Git
preference below. In MCP, set `final_check` on `swarm_start` or `swarm_resume`.
A partial run can supply its saved check on resume. Autopilot uses the
trusted policy's project and goal checks.

Keep the check outside the worker checkout when possible. Exercise the
built program with inputs that the workers' tests do not supply. Swarmspace
rejects missing or blank checks, common no-ops such as `true`, and literal
copies of the project gate or a task's `accept:` command. The caller remains
responsible for what an arbitrary shell command actually proves.
If there is no independent check, use `--no-auto-merge` and review the branch.

Enable automatic integration once in the checkout where you want it.

```sh
git config --local swarm.autoMergeMain true
```

Start on a clean `main` and give `swarm run` a separate integration branch
as usual. Swarm advances local `main` only after every task lands and the
checks pass. Partial runs keep their integration branch. A successful
`swarm resume` inherits this preference and the original final check.
If `main` advances independently, Swarm tests the combined tree and reruns
the saved task checks in a temporary checkout before updating `main`.
A conflict, branch switch or dirty checkout stops the merge. Swarm saves a
rollback ref and prints `# merged` on success. It never pushes by default.

Use `--no-auto-merge` to review a single run before merging, or
`git config --local swarm.autoMergeMain false` to disable the default.
The preference also applies to `swarm goal --execute` and MCP runs.
`--open-pr` keeps the goal branch for review. In MCP, pass `auto_merge: false`
to opt out. Other branches and other clones keep their existing defaults.

If several Codex versions are installed, use
`git config --local swarm.codexPath /absolute/path/to/codex` to choose the
executable for bare `codex` runner commands. Explicit executable paths win.

### Profiles

`--profile <fast|safe|strict|proof>` fills in defaults. Flags you pass explicitly win.

| Profile | Adds |
| --- | --- |
| `fast` | `--land` (unless `--train`), `--warm-workers`, `--union=append-only` |
| `safe` | `fast` plus `--protect tests --protect-mode semantic` |
| `strict` | `fast` plus `--protect tests --protect-mode strict` |
| `proof` | `fast` with `--union=structural`, `--protect tests --protect-mode identity`, `--ssi=escalate`, `--mutation-gate report`, `--eager-workers`, `--restore-failed-edits` |

- `--auto-merge` merges the result into the source repository's checked-out
  branch when every task lands and the independent check passes. The worktree must be clean. It saves
  `refs/swarm/pre-merge/<slug>` first and deletes the integration branch after
  merging.
- When a run with more than one task is complete, every landed task's
  `accept:` command runs again on the final commit: before an auto-merge, or
  on a branch-only run in an isolated local clone. A task that landed later can
  undo what an earlier task's command proved, with no conflict and a passing
  test gate. If a command fails, nothing is merged, the branch is kept and the
  run exits nonzero. The failing task is named, with its output in
  `merge-accept-<n>.log` or `branch-accept-<n>.log` in the run directory. Each
  command therefore runs once more per run. The results and the commit they
  were checked on are recorded in `final-acceptance.tsv`.
- `swarm pr <run-dir>` has a Verification section: one row for the test gate,
  one per task's acceptance check and one for the final check, each with its
  result on the final commit and the run record it was read from, plus a
  `Mutation proof` row and `Semantic concurrency` summary when present. It ends
  with "Ready for review" or a list of what is unresolved: a task that did not
  land, a task with no `accept:` command, a check that failed, surviving
  mutants from `mutation-proof.json`, or a check not run on the final commit.
  It does not print the test command.
- `--final-check <cmd>` checks the combined result once all tasks land. With
  auto-merge it runs on a fresh checkout of the proposed commit, isolated
  from artifacts left by task checks. Failure keeps the integration branch
  for inspection and writes `final-check.log`. On a branch-only run, it checks the
  recorded commit in an isolated local clone and leaves the branch available
  for review. Set `--test-timeout` to bound runtime. Make the command exit
  nonzero for a missed target, including a performance budget.
  A branch check failure stops the run with a nonzero exit. Read
  `branch-final-check.log` and use `swarm next <repo> --run <run-dir>` to
  regroup. Pending tasks carry the check forward on resume. When no tasks
  remain, `swarm resume <run-dir> --final-check '<cmd>'` checks the original
  commit without starting any workers.
- `--post-merge <cmd>` (needs `--auto-merge` or `swarm.autoMergeMain`, refused otherwise) runs after the merge. If it fails,
  the merge stays and the error names the rollback ref.
- `--prune-workspaces` deletes worker trees, checkpoints and object stores from
  the run directory, keeping logs and reports.

```sh
swarm run . integration/feature /tmp/swarm-feature 'cargo test --locked' \
  --profile safe --auto-merge --final-check 'sh /trusted/check-export.sh' \
  tasks/*.md -- codex -a never exec --sandbox workspace-write -
```

`swarm resume <run-dir>` retries pending tasks from the run's verified commit, on branch
`<branch>-resume` with run directory `<run-dir>-resume`. It accepts
`--auto-merge`, `--no-auto-merge`, `--final-check`, `--post-merge` and `--prune-workspaces`.
A runner after `--` (`swarm resume <run-dir> -- <runner> [args...]`) replaces the
saved runner for this resume and later ones, for a first run whose runner was
wrong or broken. A resume does not repeat the first run's `--auto-merge`: unless
you pass it again or automatic merging through `swarm.autoMergeMain` applies,
a successful retry explains how to merge the resumed branch. If the directory does not exist,
is not a run directory, or holds a run that stopped at its baseline test, the
error says which.
If you repeat the command on the original directory, Swarm checks the retry's
saved parent, repository and branch. When they match, it exits with status 1
and suggests how to retry unfinished work or review the completed run. If that
retry was itself resumed, the suggestion names the latest run in the chain.
New runs save task-file snapshots, resolved dependencies, spawned task IDs and
effective run flags. A resume reuses them even if the original files have been
edited or removed. Completed prerequisites stay satisfied on later resumes.
Older runs use their recorded input paths. Manifests without saved flags fall
back to `--land --union=append-only --warm-workers`, a 360-second worker timeout,
and a 240-second test timeout.

`swarm merge <repo> <branch>` merges a branch that a finished run left for
review into the checked-out branch, as `--auto-merge` would have: the checkout
must be clean, the tip before the merge is saved at
`refs/swarm/pre-merge/<branch-slug>` and printed, and the run branch is deleted.
Pass `--run <run-dir>` so the run's record is checked against the branch, its
multi-task acceptance checks run again and `swarm inspect` sees the merge.
The run must have a matching publication and no failed or unfinished branch
check. Policy goal sessions stay branch-only. If the
checked-out branch has moved on, the two are combined and the run's test command
must pass on the result, which needs `--run` or a `--final-check <cmd>`. A plain
`git merge` saves no rollback ref, so `swarm rollback` cannot undo it. Given a
ref that does not exist, `swarm rollback` lists the rollback refs that do.

`swarm rollback <repo> <rollback-ref>` hard-resets the checked-out branch to a
saved pre-merge ref (full ref or slug) or a full pre-publish ref and saves
the tip it leaves under
`refs/swarm/pre-rollback/<slug>`. It requires a clean worktree. If commits were
made after the merge, or the ref has no merge record, it stops without changing
anything unless you pass `--discard-later-commits`.

## Calibration, Warm Slots, Gate Trains & Broker (`v0.2.0`)

For repositories with heavy or exclusively locked build/test gates (such as
Xcode/SwiftPM, large Cargo workspaces, or monorepos), `v0.2.0` adds seven
coordinated mechanisms controlled through `swarm.toml` (overridable via
`.swarm/local.toml`, `$SWARM_HOME`, and CLI flags):

- **Black-box calibration (`swarm calibrate` & `swarm.toml`)**: Measures
  cold, noop, warm, and optional `--fast` gate timings, peak RSS, build-artifact
  disk growth, CoW support, nested Xcode/SwiftPM/Cargo/Node/Python ecosystems,
  and concurrent-gate lock exclusivity, then writes a calibrated `swarm.toml`
  (or `.swarm/local.toml` with `--local`) deriving `landing_mode`,
  `publish_policy`, timeouts, slot budgets, and broker settings automatically.
  Calibration can enable experimental gate lanes and `swarm plan` can
  recommend them. A `landing_mode` of `land` does not by itself pass
  `--land` to workers. Paths beginning with `~/.swarm` use `SWARM_HOME`
  when set. Swarm prints the socket and idle timeout when starting a
  background build broker.
  `--skip-concurrency` records the gate as exclusive without measuring it, which
  limits workers to one build at a time. The settings to change by hand are
  `[calibration] exclusive` and `[profile] max_concurrent_builds`.
  A value of the wrong type in `swarm.toml` or `.swarm/local.toml` (such as
  `timeout_s = "900"`) or an unknown spelling of `[protect] mode`,
  `[protect] mutation_gate`, `[profile] publish_policy`, `[profile] landing_mode`,
  `[profile] union_mode`, `[profile] ssi` or `[broker] self_check`
  is an error that names the file, table and key. An unknown key in a known
  table is ignored with a warning.
  Commit `swarm.toml` before a run with `--auto-merge`, which needs a clean
  working tree. `--local` adds `.swarm/local.toml` to the repository's
  `.git/info/exclude`, and the clean-tree check ignores that file.
- **Persistent fixed-path warm slots (`swarm slots`)**: Reuses fixed-path
  `gate/` and clean `worker-*` checkout slots across trains and runs (keeping
  incremental `DerivedData` / `target/` caches warm without cloning gigabytes of
  ignored build artifacts into workers), bounded by `--disk-floor-gb` and
  managed via `swarm slots status|prune|reset` (disable with `--no-slots`).
- **Gate trains** (`--train`, `--max-train-size <n>`, `--exclusive-gate`)
  group ready submissions behind one build. A `# train` line lists the
  number and IDs of the submissions in each train. A train can have one
  submission when no others are ready. `--train` takes precedence over
  `--land`. When a group fails, the queue
  tests smaller subsets to identify which tasks can land. With `--repair`,
  an isolated test failure from a finished worker gets one solo retry on
  the latest tip, followed by a full gate and protection checks. A missing
  protected test stays blocked. `swarm next` names it and the waiting tasks.
  In tiered runs, `watermark.tsv` tracks fast-passing submissions awaiting
  full verification.
- **Tiered fast/full watermark (`--fast-test <cmd>`)**: Runs the fast gate per
  train to keep landing latency low while advancing a verified full-suite
  watermark (`full_cmd`) behind it, backed by `gate_cache` v2 content-addressed
  verdicts. A full verification holds the gate until it ends, so while workers
  are still running the queue waits up to one full-gate time for them to
  submit before it verifies on an idle queue. Three unverified landings, or no
  running worker, start it at once. A fast command that passes without running
  a test is noted once a run.
- **Worktree-safe moving-`main` CAS publish (`--publish-policy <ff-clean|stage-ref|detach-blocked>`, `swarm land-staged`)**:
  Publishes verified tips onto a moving target branch (including a checked-out
  `main` with unrelated dirty or untracked files) via compare-and-swap rebase
  and safe index/worktree updates (`ff-clean`), or stages them under
  `refs/swarm/staged/<branch>` (`stage-ref`) for later fast-forwarding with
  `swarm land-staged <repo> [--target <branch>]`.
- **UDS priority build broker & resource governor (`swarm broker`, `swarm heavy`, `--max-builds <n>`)**:
  Serializes or caps concurrent heavy builds across workers and gates over a
  Unix-domain socket (`$SWARM_HOME/broker.sock`) with strict priority ordering
  (`gate_full` > `gate_fast` > `repair` > `self_check` > `background`), while a
  background resource governor monitors live RAM, macOS swap, and free disk
  pressure to shed worker self-checks and throttle concurrency automatically
  (opt out with `--no-broker` / `--no-governor`).
- **Test-identity integrity, delegated affected tests & co-change coupling**:
  `--protect-mode identity` ratchets executed test identities from
  `$SWARM_TEST_MANIFEST` / Xcode `.xcresult` / test stdout (Layer 1) alongside
  diff assertion-balance checks (Layer 2). Gates receive `SWARM_BASE_SHA`,
  `SWARM_CHANGED_FILES`, `SWARM_DERIVED_DATA`, and `SWARM_TEST_MANIFEST` so
  repo-native verify scripts can run delegated affected tests.
  `CoChangeGraph` mines Git history to surface implicit file coupling in
  `swarm plan` and `gate_pool`.

```sh
swarm calibrate /path/to/repo 'scripts/verify full' --fast 'scripts/verify fast'
swarm run /path/to/repo main /tmp/swarm-run tasks/*.md -- \
  codex -a never exec --sandbox workspace-write -
```

## Proof-carrying verification, semantic concurrency & zero-token routing

Built on `main` after `v0.2.0` (bundled under `--profile proof`, or enabled individually by flag or `swarm.toml`):

- **Diff-targeted mutation proofs (`--mutation-gate`, `swarm verify`):**
  `--mutation-gate <off|report|enforce>` mutates only changed source lines up to
  `--mutation-budget <n>` (default 8) with a `--mutation-min-kill <pct>`
  threshold (0–100, default 80) and `--mutation-timeout <seconds>` (defaulting
  to `[protect] mutation_timeout_s`, `[gate] fast_timeout_s` / `timeout_s`, or
  30 s when uncalibrated). Mutation runs propagate `[cache.env]` / `[worker.env]`
  (`SWARM_DERIVED_DATA`, `SWARM_SPMS_DIR`, etc.), use delegated `fast_cmd` with
  exit-86 escalation to `full_cmd`, serialize through the build broker when
  active, and read `$SWARM_TEST_MANIFEST` / Swift Testing failures alongside
  stdout. Standalone `swarm verify` also reuses the repository's warm `gate/`
  slot when available. Mutants that fail to compile (`Uncompiled`) are
  excluded from the kill-rate denominator so syntax or type errors cannot
  inflate scores. Timeouts count against the kill rate. Enforcement requires
  at least one effective mutant. The proof records the tree and command hashes.
  `report` audits `base..verified_tip` at run end and writes
  `<run-dir>/mutation-proof.json`. `enforce` also audits every candidate after
  tests and protection checks (including cache hits) and rejects weak suites
  with exact `file:line: before -> after` surviving-mutant diagnostics.
  Enforcement defers incremental publication until the combined change
  passes its audit. A rebase triggers fresh integrity checks and an audit
  of the replacement candidate before publication. Use
  `swarm verify <repo> [<base>..<head> | --run <dir>]` to run the same mutation
  proof standalone, or `swarm verify <repo> --compare <ref-a> <ref-b> --probe <cmd> [--input <val>]... [--inputs-file <path>]`
  for the differential disagreement oracle (feeding each input on stdin and
  `SWARM_PROBE_INPUT` and exiting 1 on any stdout, stderr, or exit-code
  divergence). `swarm inspect` and `swarm pr` surface `mutation-proof.json` kill
  rates, surviving-mutant warnings (even on `verified` runs when `survived > 0`),
  and semantic concurrency counts (`ssi_hazards`, `monotone_landings`,
  `structural_merges`).
- **Structure-aware 3-way merge (`--union=structural`):** Extends diff3 union
  merging beyond pure empty-base appends (`|base| == 0`) to resolve common
  non-empty-base (`|base| > 0`) conflicts across import/`use` blocks,
  trailing-comma delimited lists/enums/arrays, and JSON/TOML key-value
  manifests, while leaving genuine in-place semantic rewrites as conflicts for
  the agent or `--repair`. Works in the queue and in `.swarm/land`.
- **Symbol-level SSI concurrency guard (`--ssi[=off|escalate|strict]`):**
  Tracks per-commit symbol cones and diff monotonicity (`AdditiveOnly`,
  `InternalBodyOnly`, `InterfaceMutating`) across serial, `--land` (including
  parallel `--gate-lanes`), and `--train` runs to catch cross-file write-skew
  (CAID) even when `git cherry-pick` produces zero textual conflicts. Bare
  `--ssi` enables `escalate`, which forces a full-suite test gate on a hazard
  and attaches peer-attributed hazard diagnostics. `strict` rejects immediately
  so the worker or repair step rebases against the peer edit.
- **Zero-token static routing (`--auto-route` / `--no-auto-route`), RepoMap context packs & effort tiering:**
  On `swarm goal`, zero-token static routing is enabled by default (unless
  `--no-auto-route` or an explicit `-- <runner>` is passed), running a static
  dual-layer codebase and goal-text coupling analyzer (imports/symbols,
  `CoChangeGraph`, run-memory conflict hotness, and goal coupling cues) when a
  goal names multiple tracked files, routing coupled work to one worker or
  separable files into deterministic parallel tasks with zero planner tokens.
  `swarm goal` also runs a non-blocking readiness pre-flight (`assess_goal_readiness`)
  to warn on overly vague prompts without `--final-check` or concrete targets.
  `--contract-first` prepends a Wave-0 `contract` stub task that locks public
  types and signatures before Wave-1 tasks implement business logic in parallel
  (`depends_on: [contract]`). `swarm plan` also reports cross-task
  `interface_hazards` (`expand-contract` or `contract-first`), static
  coupling, and deterministic per-task `effort` recommendations (`low`,
  `medium`, `high`). When the default runner is `codex exec` and omits
  the reasoning effort, the queue applies these recommendations to user
  tasks. Explicit runner settings and task overrides take precedence.
  During `swarm run`, workers mentioning tracked files
  can receive a brief with source signatures from their own checked-out
  revision. Local edits in the caller's working tree stay out of the brief.
  Generating it takes no model calls, but the text counts toward model input.
  Test repairs compress raw compiler/test output (JUnit XML, Cargo JSON, `cargo fmt`,
  `tsc`, `go test`, pytest) via `repair_digest`. Acceptance failures also
  direct repair workers to missing requirements and zero-test matches.
- **Learned file-to-test sensitivity, failed-edit restore & `swarm.toml` keys:**
  `RunMemory` appends causal `file -> test_id` edges from killed mutants and
  red gates to `<memory-dir>/sensitivity.tsv`, shown in `swarm memory`, used by
  `--affected-tests`, and exported to gate commands via `$SWARM_LEARNED_TESTS`.
  `--restore-failed-edits` saves failed candidate trees
  (`refs/swarm/failed/<agent>`) and restores their edits when resuming on the
  same base. Additional run capabilities include built-in interaction hazard
  guards (`--interaction-guard[=off|report|enforce]`), default-on OS sandboxing
  (`--sandbox[=auto|on|off]`, `--no-sandbox`), managed
  ephemeral per-slot sidecars (`--sidecar <name:kind[:template_or_sql]>`),
  shared coordinator `.swarm/test` service (`swarm heavy --test`) with
  `FileAccessTracer` read-set `TraceLedger`, singleflight broker coalescing, and
  token-to-USD estimates when the runner reports usable usage. A missing
  usage report prevents cost enforcement.
  Each rider must pass its own protection checks. After a gate has reported
  test identities, an absent candidate manifest fails identity protection.
  An approved test removal changes the baseline for later tasks.
  A fast train releases dependent tasks only after full verification.
  File traces are advisory and never
  justify skipping the shared test command on a changed snapshot.
  `--sandbox=on` requires Seatbelt or bubblewrap. `auto` can run without
  native isolation when unavailable. gVisor and Firecracker are unsupported.
  The writable shared build directory is `{cache_dir}`, now the `build-cache/`
  child of the repository cache. Use `{slot_dir}/derived` for per-slot outputs.
  Local PostgreSQL and Redis services require native isolation and use private
  Unix sockets and generated passwords. Database templates and initialization
  scripts are restricted to SQLite. Redis without a local server supplies
  a key prefix only.
  All defaults can be configured in `swarm.toml` or `.swarm/local.toml`:
  - `[profile]`: `union_mode` (`off|all|append-only|structural`), `ssi` (`off|escalate|strict`), `eager_workers`, `static_routing`
  - `[gate]`: `reuse_landed_baseline`
  - `[protect]`: `mutation_gate` (`off|report|enforce`), `mutation_budget`, `mutation_min_kill`, `mutation_timeout_s`, `interaction_guard` (`off|report|enforce`)
  - `[sandbox]`: `mode` (`auto|on|off`), `gate_network`, `worker_network`, `cpu_quota_pct`, `memory_max_mb`
  - `[sidecars.<name>]`: `kind` (`sqlite|postgres|redis|kafka`), `template`, `init_sql`
  - `[pricing.<model>]`: `input_per_m`, `cached_per_m`, `output_per_m`
  - `[worker]`: `max_budget_usd` (per-worker USD cap, also `SWARM_CLAUDE_MAX_BUDGET_USD`)

```sh
swarm verify . HEAD~1..HEAD --test 'cargo test --locked' --min-kill 80 --json
swarm verify . --compare branch-a branch-b --probe 'python3 probe.py' --input 50 --input -9223372036854775808
```

### Native affected-test checks

Set `SWARM_NATIVE_CHECKS=1` in the coordinator environment alongside
`--affected-tests` to request an extra check before running a reduced gate.
This setting is off by default. It does not change delegated gates or skip a
required full check. A check can take up to ten seconds.

- Cargo checks workspace members and dependency edges using
  `cargo metadata --offline --no-deps` on copied manifests and placeholder sources.
- For direct Python test edits, an isolated interpreter launched by offline
  `uv` parses the copied files with `ast` without importing them.
- For exactly `go test ./...`, edits confined to one package's test files
  can select that package if offline `go list` confirms every edited test file.

Probes use the gate launcher and its configured wrapper. A missing tool,
timeout, disagreement, unsafe path or unsupported selection falls back to the
full command. That includes JS and TS when this extra check is requested.
These checks never establish whether the tests themselves pass.

## Worker assists

Runs can enable worker assists through flags or `swarm.toml`. A task's
`accept:` command applies whenever its task file defines one.

| Mechanism | Flag | `swarm.toml` |
| --- | --- | --- |
| Compile-only check tier | `--check <cmd>` | `[gate] check_cmd` |
| Flake detection | `--flake-retry <n>`, `--flake-rerun <cmd>` | `[gate] flake_retries`, `flake_rerun_cmd` |
| Per-task acceptance checks | `accept:` in task frontmatter | — |
| Run memory | `--memory`, `--memory-dir <dir>`, `--no-memory` | on when the repository has a `swarm.toml` |
| Shared notes, task mail and plan changes | `--collaboration <off\|messages\|adaptive>` | `[worker] collaboration` |
| Optional plan reviewer | `--plan-reviewer <executable>` | `[worker] plan_reviewer` |
| Dynamic tasks | `--max-spawn <n>` | `[worker] max_spawn` |

### Task mail

For a first run, the local collaboration and spawn pilot, rollback, and evidence
required before changing shared defaults, see the
[agent communication operator guide](agent-communication.md).

Use `--collaboration messages` with local `swarm run` or ordinary
`swarm goal --execute`. The flag overrides the project setting. The default
is `off`. Messages and adaptive both enable shared notes.

```sh
sh .swarm/agents
sh .swarm/ask backend "Which field identifies the logged-in user?"
sh .swarm/broadcast "Which modules consume the login response?"
sh .swarm/inbox
sh .swarm/reply 42 "Use user_id, a UUID string."
sh .swarm/ack 43
```

The roster shows task names and IDs. An ask accepts either and returns the
message ID once the coordinator records it, including when the recipient is
queued. Reply and ack use the number at the start of the inbox entry.
Broadcast creates a separate question for each eligible recipient, up to
16 recipients. Each has its own message ID. If a later delivery fails, the
coordinator reports how many succeeded. Each question includes a reply
example with its message ID. Ack confirms
receipt and removes that message from the task's unread mail. Workers receive unread mail
at startup and bounded updates at check and land checkpoints. Text from peers
is information to verify. Keep working after sending an ask. Unanswered
questions expire after 30 minutes, and the next inbox read or checkpoint can
report the expiry to the asker.

Stock Codex, Claude, Gemini and shell runners use checkpoints and the inbox.
A custom runner can opt into live message IDs through the local
`SWARM_MAIL_FD` [adapter protocol](design/0002-agent-communication.md#live-runner-mail-protocol).
Use the inbox to read the message and `sh .swarm/ack <id>` to acknowledge it.
Startup prompts, checkpoints and explicit inbox reads are available on every
runner.

Use `sh .swarm/note` and `sh .swarm/notes` for shared discoveries. Direct
mail stays in the run journal. A restarted, rescued or repaired worker uses
the same task ID and receives its unread mail. Retrying the same answer to the
same message returns the original reply ID.

`swarm resume <run-dir>` restores the saved mail mode and copies the validated
journal into the retry directory. Acknowledgements, question deadlines and
mail limits carry over. The original run remains available for inspection.
A corrupt record reports its path and blocks dispatch. Older runs without
task mail resume with mail off.

In messages and adaptive modes, workers can coordinate on a versioned interface agreement.
The proposing task owns the agreement. For example, save this JSON within
the worker checkout as `schema.json`:

```json
{"consumers":["web","mobile"],"fields":{"user_id":"string"}}
```

```sh
sh .swarm/contract propose login-response schema.json
sh .swarm/contract show login-response
sh .swarm/contract accept login-response 1
sh .swarm/contract reject login-response 2 "Existing clients need user_id"
```

Use task names or IDs in `consumers`. The original consumer list is fixed
for an agreement. Field types are `string`, `boolean`, `integer`, `number`,
`object` and `array`. To propose a revision, set `base_version` to the last
agreed revision, or 0 if none has been agreed. To replace a still-pending
proposal, also set `supersedes` to that pending revision. Each consumer
must accept the current revision explicitly. Mail receipt is a separate
acknowledgement.

Consumers and the owner receive revised fields and rejection reasons in
task mail. Startup prompts show the current revision and any pending action,
including after `swarm resume`. With `--contract-first`, the existing Wave 0
task can propose an agreement for its dependents to review when they start.
Workers can continue while decisions are pending. Swarm keeps landed tasks
closed and records unresolved agreements in `results.tsv` with publication
status `review_required`. Verified commits remain in the run's object store.
Trusted acceptance and final checks still decide compatibility.

### Adaptive collaboration

Set `--collaboration adaptive` on local `swarm run` or ordinary
`swarm goal --execute` to add validated plan changes to task mail. The
flag takes precedence over `[worker] collaboration`. The run saves its
effective mode, follow-up limit and reviewer for resume. Adaptive mode
requires workers to finish their attempt before submitting changes. It
rejects explicit `--land`. A profile can still
set gate and protection defaults. Policy-based goals and Autopilot use
their existing execution modes.

Read the current revision from `.swarm/plan-revision`, write a proposal
inside the checkout, and run `sh .swarm/propose <proposal.json>`. Stage
one request per attempt and exit normally so the queue can package the
draft. An example blocking request looks like this.

```json
{
  "kind": "prerequisite",
  "name": "rate-limiter",
  "reason": "The login endpoint needs a rate limiter before it can accept requests.",
  "paths": ["src/rate_limiter.rs"],
  "depends_on": [],
  "blocking": true,
  "revision": 0
}
```

Use `existing_dependency` with the existing task name or roster ID and
empty `paths` and `depends_on` lists, or run
`sh .swarm/blocked-on <name-or-id>`. Use `follow_up` with
`"blocking": false` for separable work. The legacy adaptive
`sh .swarm/spawn <task.md>` helper stages a follow-up from a Markdown
file with `name`, `paths` and optional `depends_on` in its frontmatter.
Each new assignment is limited to its declared repository-relative files.
Adaptive mode reserves two new task slots by default. Set
`--max-spawn 0` or `[worker] max_spawn = 0` to allow existing
dependencies while disabling new assignments. With collaboration off
or messages, the legacy assists keep their existing positive
`max_spawn` requirement.

The queue validates ownership, revision, dependency cycles and limits.
An accepted prerequisite releases the job slot and restarts the
requester once on the verified tip. Use `.swarm/rescue.patch` to recover
its earlier edits. The requester and affected tasks receive the action,
revision and reason in task mail. The same decision appears in
`results.tsv`. A refused optional follow-up leaves the original
submission eligible. Unresolved required work yields `review_required`
and withholds automatic publication. The existing gate still verifies
the combined changes.

Use `--plan-reviewer <executable>` or `[worker] plan_reviewer` to opt in
to bounded suggestions for unresolved scope. The executable reads a
framed prompt on stdin in a private checkout and returns one proposal
as JSON on stdout. The queue revalidates the suggestion. Review has a
three-attempt limit across resumes, a 30-second maximum per invocation,
and a 16 KiB output limit. A cost cap defers review because the queue
has no pricing data for the reviewer executable. An unavailable
reviewer or an unresolved ownership dispute leaves the reason in the
decision record.

#### Collaboration status

`swarm inspect <repo> --run <dir>` explains task blockers and plan decisions.
Use `--json` for the versioned `collaboration` object. The run's
`summary.json`, MCP `swarm_status` and the state returned by
`app_poll_run` expose the same projection. The summary captures queue
finalization, while inspection and polling read the current records.
The MCP start and goal tools have no collaboration or reviewer parameters.
`swarm_start` delegates to `swarm run`, which reads repository configuration.
The projection shows original and discovered
task IDs and dependencies, outstanding questions, contract versions,
deferred work, recorded restarts, time spent waiting and reviewer attempts.
Queue status, publication and the verified goal verdict are distinct fields.
Reported worker cost is `null` when unknown and `0` when reported as zero.

Journal event IDs are ordered within a run lineage and stay stable on
resume. Status includes the latest 64 events and bounded task, blocker,
contract and question lists. Historical runs without collaboration records
return `null`. A damaged journal yields a diagnostic and an unverified
goal verdict.

For local message detail, run
`swarm inspect <repo> --run <dir> --private-messages` with one explicit run
directory. Default inspection, run summaries, MCP responses and exports
omit private question and reply bodies and contract schemas. Polling and
HTML exports omit worker prompt excerpts and log tails for runs with task
mail because runners can echo delivered messages.

Both `sh .swarm/check` and `sh .swarm/accept` write their output and timing
logs under the worker checkout's ignored `.swarm/` directory. Their temporary
files use `.swarm/tmp/`. A sandboxed worker only needs write access to its own
checkout. The coordinator collects the timing logs before reusing a slot and
runs the task's acceptance command independently after the integration gate.
Write acceptance commands against the files on disk so they also work before
the worker's edits are committed.

- **Check tier.** `--check 'cargo check'` (or `swift build`, `tsc --noEmit`)
  installs `.swarm/check` in every worker. It runs in the worker's own checkout
  and bypasses the build broker, so it is never queued behind or shed by a gate.
  `.swarm/land` runs it first and refuses to queue work that fails it, so a
  change that does not compile never takes a gate run or a train seat. The
  command must be safe to run while a gate is building.
- **Flake detection.** With `--flake-retry 1`, a red gate that names failing
  tests is rerun once on the same tree. Tests that pass the rerun are recorded
  as flaky, the gate counts as green, and the first failure is kept as
  `<log>.flake-1.log`. A build error names no tests and is never rerun. A
  failure that repeats is believed, and the same failing set is not rerun again
  in that run. Known flaky tests are listed to workers and exported to gate
  scripts in the file named by `$SWARM_FLAKY_TESTS`. `--flake-rerun <cmd>` uses
  a cheaper command for the rerun, with the failing test IDs in the file named
  by `$SWARM_RERUN_TESTS`. Test IDs come from `$SWARM_TEST_MANIFEST`, Xcode
  results, or unittest, pytest, Go, Cargo and Swift output.
- **Acceptance checks.** `accept: <shell command>` in a task's frontmatter is
  run by the queue in the integration checkout after the test gate passes. The
  task lands only if it exits 0. For a cheap, repeatable check, add
  `accept_first: true` to also run it **before** the candidate gate in an
  isolated checkout with `SWARM_ACCEPT_PREFLIGHT=1`. A failure skips that gate
  and feeds the normal isolation and repair path. Success never replaces
  the gate or post-gate acceptance. The baseline is unchanged.
  `--no-accept-preflight` disables both kinds of preflight. See
  `accept_first_runs` and `accept_first_failures` in `summary.json` for the
  coordinator checks. For this workspace, see the
  [exact Rust test helper](self-hosting.md#writing-a-task-file).
  The worker gets `sh .swarm/accept`, which
  contains the check in its own checkout. The sandbox also needs read
  access to the runtime and packages used by the check. Under `--land`,
  `.swarm/land` runs a separate copy first
  and refuses to queue work that fails it, so a miss costs seconds instead of
  a gate run. The command must therefore work in a
  checkout where the gate has not run yet. It sees `SWARM_ACCEPT_PREFLIGHT=1`
  there, and `--no-accept-preflight` turns the early run off. The default
  serial queue records a failed acceptance check as `tests_failed` and prints
  the task name, command and absolute log path to stderr. The row detail
  distinguishes a failed acceptance check from a failed test gate. The `swarm pr` report
  identifies the failure and log without including the command. In a gate train
  a failed acceptance check identifies which submissions to set aside first.
  The queue tests the remaining group together, then retries the suspects on
  the updated tip. This also applies when a smaller group fails another
  check. If task IDs cannot split the group, the queue uses file diagnostics
  or bisects it. If full verification removes a change, the queue reruns
  acceptance checks for each subset it replays. Batch candidates run the
  checks for the tasks in each subset.
  A task that produces no change must also pass its check. Batch runs check
  those tasks against the final integration tip, which can include a peer's fix. Only the
  task files supplied by the user can define acceptance commands, because the
  queue runs them outside the runner's sandbox.
- **Run memory.** Each run appends its task outcomes, changed files, conflicted
  files, gate times, caught flakes, and learned causal `file -> test_id`
  sensitivity edges (`sensitivity.tsv`) to `$SWARM_HOME/cache/<repo-id>/memory`.
  `swarm memory <repo>` and `swarm plan` print it, `--affected-tests` uses the
  learned edges (also exported to gates via `$SWARM_LEARNED_TESTS`), and workers
  are told which files agents collided in during at least two earlier runs.
- **Notes.** With `--collaboration messages` or `adaptive`, `sh .swarm/note "<fact>"` shares one line with the other agents.
  Notes appear in the prompts of workers that start later, after a failed
  `.swarm/land`, and through `sh .swarm/notes`. With run memory
  on they carry into later runs, ranked by how many runs repeated them.
- **Dynamic tasks (experimental).** With `--max-spawn <n>`, a worker can hand a separable
  piece of work to another agent with `sh .swarm/spawn <task.md>` (up to `n`
  per run, and `depends_on: [self]` makes it wait for the parent to land), and a
  worker that cannot finish until another task lands can run
  `sh .swarm/blocked-on <task-name>` and stop. It is restarted once on top of
  that task's landed work with its earlier edits saved as `.swarm/rescue.patch`.

`summary.json` reports `check_runs`, `check_land_rejections`, `flake_reruns`,
`flakes_caught`, `accept_runs`, `accept_failures`, `accept_preflight_runs`,
`accept_land_rejections`, `notes`, `spawned` and
`requeued`. A runner must allow the `.swarm/*` commands it is meant to use.
`swarm resume` restores the effective assist settings saved by the original
run. Older manifests can fall back to the repository configuration.

## Visualization, MCP & Swarm Blocks

Run `swarm viz <run-dir> --serve` and open the printed local URL. In
**Run activity**, the top line shows how many tasks landed, what is
holding up completion and what happens next. Expand an agent for its
time breakdown. **Verification only** means the queue is checking work
without an active runner. A final check can still fail after every task
lands. A quiet indicator means a minute has passed without a matching
event. It does not establish that a worker stalled.

The panel works with ordinary and adaptive runs. It shows declared and
discovered prerequisites, worker and build slots, memory pressure,
repairs, tests, and pending agreements when recorded. An unread question
does not by itself block a task. The saved `blocks.html` and
`progress.json` retain the breakdown. Older event logs without timing
markers omit the panel.

- Elapsed time counts each interval once, with tests taking priority over
  overlapping work. Queue time in this panel excludes recorded test time.
  The old `results.tsv` queue column still measures end-to-end queue latency.
- Runner time sums concurrent sessions and includes their local tools.
  It can exceed elapsed time. A session's duration cannot tell you how
  much time was spent editing, generating a response, or waiting on a network.
- The coordinator samples bounded runner JSON lines for file changes,
  known test commands, and Swarm helpers. Brief operations can fall
  between samples. Unclassified intervals stay visible. Activity records
  contain categories, never command arguments, reasoning, or message bodies.
  A custom runner may emit `{"type":"swarm.activity","phase":"provider_wait"}`
  on its own line and `{"type":"swarm.activity","phase":"running"}` when
  the wait ends. These optional hints never affect scheduling or verification.

The **Collaboration** panel in Swarm Blocks and `swarm viz` shows original and
discovered tasks, current blockers, changed dependencies, and agreement
versions. Select a task or its thread to filter the chronological activity.
The panel shows the most recent 64 journal events alongside the total count,
prerequisite and question wait time, and reported run cost. Shared views and
saved HTML show public metadata. Question and reply bodies are available only
through explicit local inspection. Runs without collaboration records omit
the panel. See the [manual keyboard and narrow-screen check](design/0002-agent-communication.md#manual-dashboard-check).

`swarm viz <run-dir>` writes `<run-dir>/blocks.html`. `--out <path>` changes the
destination. `--serve [port]` serves a live control plane on `127.0.0.1`
(default port 7878):

| HTTP route | Action |
| --- | --- |
| `GET /`, `GET /data.json` | Live page and run state |
| `GET /api/diff?commit=<hex>` | Diff of one block |
| `POST /api/worker` | Save a named Autopilot worker from the current local policy for the next session |
| `POST /api/merge` | Merge the run's branch after rerunning its test command |
| `POST /api/rollback` | Restore the pre-merge ref |
| `POST /api/kill`, `POST /api/rescue` | Stop a running worker or request a clean-slate rescue (optional steering hint) |
| `POST /api/resume` | Start `swarm resume` for the run's pending tasks and return `409` when nothing is pending |

The served page has a Resume run button. It appears when the run has stopped
with tasks still pending, and like the other run buttons it needs two clicks
to confirm.

`swarm viz --serve` prints a URL with a per-launch token
(`http://127.0.0.1:<port>/?token=…`). Open that URL. Every route requires the
token, and scripted requests send it in an `X-Swarm-Token` header. `POST`
requests need `Content-Type: application/json` and an origin that matches the
served address.

**Live status** comes from the run process through the final checks.
Swarm Blocks also displays the Git destination from `swarm inspect`, so a
completed merge stays visible after its temporary branch is deleted.
The queue replay covers the worker and test queue. The Autopilot total
includes the initial problem check and final integration.

**Live Kill and Rescue:** `swarm run` records each worker's PID under
`<run-dir>/<agent>/worker.pid` and watches for kill/rescue control markers
written by `swarm viz --serve` (`/api/kill`, `/api/rescue`) or the Swarm Blocks
app (`app_kill_worker`, `app_rescue_worker`). Killing terminates the worker's
process group. Rescue starts a fresh clone with an optional steering hint.

`swarm mcp` exposes 16 public tools. It handles long calls on four worker
threads with up to 32 queued requests. Clients must match responses by
JSON-RPC ID. Ping, status, polling and kill remain available while tools run.

MCP task objects for `swarm_plan` and `swarm_start` accept `effort` values
`low`, `medium`, `high`, `xhigh` and `max`. Set it once per task. The default
MCP state directory is `$SWARM_HOME/mcp` (normally `~/.swarm/mcp`). Use a
private directory owned by the current user. Runs live in its `runs/` subdirectory.
Use `sandbox: "on"` to require the native backend. Swarm rejects gVisor and
Firecracker until those backends support the requested command and checkout.

| Tool | Arguments (**required**) |
| --- | --- |
| `swarm_init` | **`repo`**, `calibrate`, `local` |
| `swarm_start` | **`repo`**, **`tasks`**, `test_cmd`, `profile` (`fast`, `safe`, `strict`, `proof`, default `fast` without repo config), `branch`, `model`, `runner` (argv array), `jobs`, `timeout`, `test_timeout`, `auto_merge`, `final_check`, `post_merge`, `prune_workspaces`, `max_cost_usd`, `affected_tests`, `gate_cache`, `gate_cache_dir`, `sync_trunk`, `fast_test`, `publish_policy`, `protect`, `protect_mode`, `gate_wrapper`, `union_mode`, `ssi_mode`, `mutation_gate`, `mutation_budget`, `mutation_min_kill`, `mutation_timeout_s`, `eager_workers`, `reuse_landed_baseline`, `restore_failed_edits`, `max_builds`, `max_train_size`, `disk_floor_gb`, `train`, `exclusive_gate`, `use_slots`, `use_broker`, `use_governor`, `run_dir` (a new directory for the run) |
| `swarm_calibrate` | **`repo`**, **`full_cmd`**, `fast_cmd`, `local`, `budget_s` (default 600), `skip_concurrency`, `disk_floor_gb` |
| `swarm_goal` | **`repo`**, **`goal`**, `max_tasks` (default 6, minimum 1), `out_dir`, `runner`, `model`, `auto_route`, `contract_first` |
| `swarm_plan` | **`repo`**, **`tasks`** |
| `swarm_verify` | **`repo`**, `range` (default `HEAD~1..HEAD`), `run_dir`, `test_cmd`, `mutation_budget` (default 8), `min_kill_pct` (default 80), `mutation_timeout_s`, `compare` (`[ref_a, ref_b]`), `probe_cmd`, `probe_inputs` |
| `swarm_pr` | **`run_dir`**, `open`, `base`, `title`, `draft`, `push` |
| `swarm_status` | `run_dir` (default: latest) |
| `swarm_list_runs` | none |
| `swarm_resume` | **`run_dir`**, `auto_merge`, `final_check`, `post_merge`, `prune_workspaces` |
| `swarm_merge` | **`repo`**, **`branch`**, `base`, `run_dir`, `final_check`, `post_merge`, `prune_workspaces` |
| `swarm_land_staged` | **`repo`**, `target` (default current branch, or `main` if detached), `ref` (the staged tip to land when several wait) |
| `swarm_rollback` | **`repo`**, **`rollback_ref`**, `discard_later_commits` |
| `swarm_slots` | **`repo`**, `action` (default `status`, also `prune` or `reset`), `max_gb` (prune cap in GiB) |
| `swarm_broker_status` | `socket_path` |
| `swarm_open_blocks` | `run_dir` |

Calibration reports when Swarm skipped the concurrency probe or selected
experimental gate lanes. The CLI and MCP use the same profile settings.

MCP checks calls against each tool's `inputSchema` before starting work.
Errors name the tool and the missing, unknown or mistyped argument. Omit
`runner` to use the default. An explicit runner must be a non-empty array
of strings starting with a program name. A string, `null` or an empty array
is an error. Inline tasks require a unique, non-empty `name` and a `prompt`.

`swarm_start` returns the run ID, directory, branch, PID and log path.
With a custom `--data-dir` or `SWARM_MCP_DATA_DIR`, runs go under
`<data-dir>/runs`. The default is `$SWARM_HOME/mcp/runs` (normally `~/.swarm/mcp/runs`). Set `run_dir` to choose a new
directory. Use `swarm_list_runs` for a summary and `swarm_status` for full
state, including task details.

The baseline can fail after `swarm_start` replies. Check `swarm_status`
or `swarm_list_runs` for the reason, fix the starting check and call
`swarm_start` again. For a partial run, `swarm_status` reports how many
tasks remain and when to use `swarm_resume`. While a run is active,
`swarm_pr` labels the report incomplete and refuses `open`.

Pass `run_dir` to `swarm_merge` to check the saved publication and see a
warning if tasks remain. A divergent merge needs a run or a `final_check`.
Swarm refuses to merge the checked-out branch into itself. A successful
merge removes the integration branch. If `post_merge` fails, the reply
includes the rollback ref and confirms that the merge took effect.

A custom `swarm_goal` planner reads the prompt on stdin. It can write
`=== TASK: <slug> ===` blocks with optional frontmatter and task text, or
JSON such as `{"tasks":[{"name":"parser","prompt":"Add a parser"}]}`.
Use unique slugs containing lowercase ASCII letters, digits, `-` or `_`.
Tasks can include `depends_on` and `model`. Swarm discards planner-supplied
`accept` and `runner` fields.

`swarm_goal` writes and analyzes dependency-ordered task files without starting
a run. Set `max_tasks` to 1 to write the goal as one task without a planner.
Pass those paths or inline `{name, prompt, depends_on?}` objects as
`tasks` to `swarm_plan` or `swarm_start`. Inline tasks for `swarm_start` also
accept `allow_test_changes`, `model` and `runner`. Inline tasks for both tools
accept `accept` (one shell line that must exit 0 after the test gate)
and `budget_usd` (a finite, non-negative USD number).

`swarm_calibrate` measures gate performance and writes `swarm.toml` or, with
`local: true`, `.swarm/local.toml`. For `swarm_start`, you can omit `test_cmd`
when `[gate] full_cmd` is configured. Set `gate_cache` to reuse results for
identical trees, `gate_cache_dir` to choose the cache directory and `sync_trunk`
to specify the trunk ref to sync.
`swarm_start` and `swarm_resume` refuse `post_merge` unless the run will merge (`auto_merge: true`, or `git config swarm.autoMergeMain true`). `swarm_rollback` stops when commits were made after the merge. Set `discard_later_commits: true` to drop them. `swarm_start` always bounds a worker: without `timeout` it uses 360 seconds when there is no `swarm.toml`, and four times `[gate] timeout_s` (at least 1800 seconds) when there is one.
`protect` names the paths to guard (`swarm run --protect`). `protect_mode` `lines`, `semantic` or `strict` is refused without `protect` or `profile` `safe`, `strict` or `proof`.
A value or request `swarm run` would reject (a repository that is not one, a bad branch name, an existing run directory), or a run that exits at once, is returned as an error instead of "Started", and no run is created.

The tools that take a `run_dir` accept runs this server started and runs
started from the command line (`swarm run`, `swarm resume`, `swarm goal
--execute`, Autopilot), which register themselves in `$SWARM_HOME/runs.tsv`.
Each registration drops entries whose run directory has been removed and keeps
one entry per directory. Any other directory is refused.
`swarm_list_runs` also shows your own `swarm-*` run directories found in `/tmp`, marked untracked. Those are never accepted as a `run_dir` or used as the default run.

`swarm_slots` manages warm slots and build caches. `swarm_broker_status` reports
build leases and queued builds. `swarm_land_staged` fast-forwards the target
branch to its staged ref when safe.
When several staged tips wait for one branch, `swarm_land_staged` lists them. Pass one as `ref` to land it. After a landing it lists the tips that still wait.

The default runner is `SWARM_DEFAULT_RUNNER` if set, else Claude Code (`claude` on
`PATH`, then `~/.claude/local/claude`, then `~/.local/bin/claude`, with default model
`sonnet`, `--max-budget-usd 1` per agent), else Codex CLI when `codex` is on `PATH`
or `git config swarm.codexPath` is set. With none of these, `swarm goal`,
`swarm_goal` and `swarm_start` stop with an error instead of starting workers. The
run-level `model` argument only affects that Claude default. On the command
line it is `swarm goal --model <name>` (for example `haiku`), with
`--effort <level>` for the reasoning effort. An explicit CLI `--model` takes
precedence over model suggestions in the planner's output and is saved in
the task files. `SWARM_DEFAULT_RUNNER` is a command
line split at spaces. `swarm goal` prints the runner and model it chose before
the planner starts. The Claude default
may run `git`, `ls`, `cat`, `mkdir`, `make`, `cargo`, `python3`, `swift`,
`xcodebuild`, `./scripts/verify*` and the `.swarm` helpers, plus the tools of the
ecosystem found in the repository: `npm`, `npx`, `pnpm`, `yarn` and `node` for
Node, `pytest`, `uv` and `python` for Python, `go` for Go. Pass your own runner
to allow anything else.

App-only tools include `app_set_worker`, `app_poll_run`, `app_merge_run`, `app_rollback_run`,
`app_block_diff`, `app_kill_worker`, `app_rescue_worker`.

The **Swarm Blocks** app (and static `blocks.html` / `swarm viz --serve`) shows
live progress, `$` cost (when runner logs report `total_cost_usd`), log tails,
per-block diffs, and **Proof Badges** (mutation kill rate, collapsible
**Surviving Mutants** inspector, and SSI hazard, monotone landing, and
structural merge counts) with Merge, Rollback, Resume, Kill, and Rescue
controls. `swarm_status` also attaches `mutation_proof` and semantic concurrency
counts when present.

## Agent IDE Plugins

- [Antigravity](../plugins/antigravity/README.md)
- [Claude Code](../plugins/claude-code/README.md)
- [Codex](../plugins/codex/README.md)

## Planning, dependencies, and budgets

Use `swarm plan . tasks/*.md --group-checked ../groups --json` to write
a new directory of checked tasks. Inspect the mapping before submitting
all groups together. Pairing can put a prerequisite and its only consumer
in one worker. Keep them separate if you need a gate between the changes.
Each worker receives bounded source excerpts from its own checkout.
Use `swarm verify . main..review --independent ../checks/first.md --json`
to test trusted checks kept outside the checkout. Repeat `--independent`
for more files. Each check must fail on the base and pass on the candidate.

- **`swarm goal`** (and MCP `swarm_goal`) asks a planner runner to slice a
  high-level specification into dependency-ordered task files, validates the DAG
  with `swarm plan`, and with `--execute` launches the run using `--test` or the configured gate (plus
  optional `--auto-merge` or `--open-pr`). On the command line, a spec
  that is one word and looks like a path (starts with `/`, `./`, `../` or `~`,
  or ends in `.md`, `.txt` or `.markdown`) is read as a file, which must exist,
  or the command fails and names the path. Any other text is taken as the goal
  itself. MCP `swarm_goal` always takes the goal as text. The planner runs in
  a private checkout of `HEAD` that is removed afterwards, so it cannot edit
  your working tree and sees committed files only. The repository needs at
  least one commit. `--out-dir` (MCP `out_dir`) must be a new or empty
  directory, so task files from an earlier plan are never mixed with the new
  ones. A limit of one writes the request directly and still runs the
  static plan checks.
- **Task frontmatter** (`name`, `depends_on`, `model`, `effort`, `runner`, `budget_usd`, `accept`, `accept_first`, `allow_test_changes`)
  builds a cycle-checked DAG. `swarm run` starts tasks in dependency order and
  applies per-task `model`, `effort` (`low|medium|high|xhigh|max`), and `runner`
  overrides. `swarm resume` automatically escalates reasoning effort on retries
  without downgrading, and `.swarm/land` runs a repeated-failure loop watchdog
  that flags identical rejections after three attempts. It warns about unknown
  keys, including likely misspellings of `accept`. `swarm plan` previews
  dependencies and looks for likely new file paths in plain text and backticks.
- `swarm plan` (and MCP `swarm_plan`) adds a "Tasks without an acceptance check"
  section when a task has no `accept:` command: such a task lands on the test
  gate alone. `swarm plan --json` lists the same names in `tasks_without_accept`.
  This is advice only. The exit status and `swarm run` are unchanged.
- `--affected-tests` can narrow Cargo targets and direct changes to Python
  or JS/TS tests. Changes to Python or JS/TS source run the full command
  because a matching test filename does not identify every importer.
- `--max-cost-usd <usd>` limits the spend reported in runner logs. If a
  token report omits the model, the tracker and final `cost.json` use the
  task's runner settings. Both `gpt-6.1-terra` and the older spelling
  `gpt-6.1-tera` have built-in rates. Reports can arrive after a charge,
  so use provider limits for a hard ceiling. Goal cost and wall time exclude
  the planner call.
- Each worker gets `SWARM_WORKER_ID`, `SWARM_WORKER_INDEX`, `SWARM_PORT_BASE`,
  `SWARM_PORT_STRIDE` and `SWARM_TEST_DB` to keep local services apart.
  `--port-base <port>` and `--port-stride <n>` (default 100) set the ports.

### Execution limits, caching, and signals

- `--jobs <n>` limits concurrent primary workers. The app's **Rescue**
  control requests a fresh attempt with an optional hint.
- `--timeout <seconds>` kills a worker's runner process group (`setpgid`/`killpg`)
  if it is still running after that many whole seconds, including while awaiting
  a queue verdict. That task is recorded as `worker_failed` with the reason in
  `worker-error.log`, and the remaining tasks continue. A repair run that exceeds
  the limit is killed too and counts as a failed repair. Values must be positive
  whole numbers. Otherwise Swarm exits with status 2.
- `--test-timeout <seconds>` kills a test command that runs too long and counts
  that run as failed.
- `--gate-wrapper <cmd>` (or `[gate] wrapper = "<cmd>"` in `swarm.toml`) starts
  every command the queue runs on worker-authored code (the test gate,
  `--fast-test`, `accept:` and final checks and coverage runs) as `<cmd> sh -c '<command>'`. `<cmd>` is
  shell text followed by the command as separate arguments, so an OS sandbox
  fits. The first example is the script this repository ships,
  `--gate-wrapper 'sh /absolute/path/to/scripts/gate-sandbox.sh'`: it runs each
  command under `sandbox-exec` on macOS or `bwrap` on Linux, allowing file
  writes only under the checkout, `$TMPDIR`, the Cargo and Rustup homes,
  `$CARGO_TARGET_DIR` and the directories listed in `SWARM_GATE_SANDBOX_WRITE`.
  Its environment variables: `SWARM_GATE_SANDBOX=1` (already sandboxed: run the
  command directly), `SWARM_GATE_SANDBOX_WRITE` (extra writable directories,
  colon-separated) and `SWARM_GATE_SANDBOX_OPTIONAL=1` (if the sandbox tool is
  missing, warn and run unsandboxed instead of exiting 126). Other examples:
  `--gate-wrapper 'srt'`, `--gate-wrapper 'sandbox-exec -f gate.sb'`,
  `--gate-wrapper 'bwrap --ro-bind / / --bind "$PWD" "$PWD" --'`. The wrapper's
  exit status is the command's. It is off by default and is saved with the run
  so `swarm resume` and a later merge keep it. `swarm calibrate` starts its
  probes through `[gate] wrapper` too (or its own `--gate-wrapper <cmd>`, which
  it also writes to `swarm.toml`), and `swarm autopilot` uses it for the goal
  baseline check. Runners (the worker, repair, rescue and planner command
  lines) are deliberately not wrapped: a runner is your own command line, so
  put the sandbox in it. Cached gate verdicts are keyed by the wrapper text and
  by the contents of the files it names (the wrapper program when it is a
  file, and any argument that is a file of at most 1 MiB, such as a sandbox
  profile), so editing the script or the profile invalidates them.
- Test commands run in a checkout whose `.git` is a stand-in: `HEAD` at the
  commit under test, an index and the object directories, enough for
  `git rev-parse HEAD`, `git status` or `git log` in a build script. It is not
  a linked worktree (`.git` is a directory), it is rewritten before every gate
  command, and nothing a test does to it reaches the queue or your repository.
  The `--final-check` and `--auto-merge` checkouts are made the same way and
  do not inherit your repository's local Git configuration.
- The test command keeps Git-ignored build output between runs (`git clean -ffd`)
  so it can build incrementally. `--cold-gate` removes ignored files after every
  run (`git clean -ffdx`) instead.
- `--warm-workers` publishes a baseline-seeded MVCC copy-on-write checkpoint of
  the verified integration tree (via directory-level APFS `clonefile` on macOS,
  or overlay/copy fallback) and refreshes it after accepted landings (never
  after failed gates). Worker clones and repair checkouts seed from the latest
  checkpoint and automatically rebase Cargo `.fingerprint` and `.d` depfile
  paths so agents inherit incremental build caches instead of compiling cold.
- `--eager-workers` starts the agents while the baseline test run is still
  going, instead of after it, so a run is shorter by up to one test run. No
  submission is read until the base has passed. If the base fails, the agents
  are stopped, nothing is published and the run exits with status 1, so use it
  when the base is expected to be green: agent time spent before a red
  baseline is lost. Kill/Rescue markers wait for the baseline. It has no
  effect with `--warm-workers` outside
  persistent slots, where agent checkouts are seeded from the baseline's build
  output. `swarm` says so and starts the agents after the baseline.
- `--gate-cache` (with optional `--gate-cache-dir <dir>`) reuses
  gate verdicts for matching trees, commands, tiers and path selections.
  The v4 key includes the detected toolchain, worker and cache environment,
  extra gate variables, wrapper, sandbox policy and sidecar inputs.
  Older keys miss. Train isolation and eviction can reuse test results,
  and each rider still faces its acceptance and integrity checks.
  A cached test run also preserves the executed-test manifest when one
  was captured. Identity checks use the same evidence on a warm run. Legacy
  verdict-only entries trigger a fresh test when that evidence is required.
  A failed verdict older than one hour is a miss, so a transient failure is
  retried. At startup the queue prunes entries older than 30 days.
  The baseline normally has its own cache entries because a gate can run
  different tests depending on the tier or changed files.
- `--reuse-landed-baseline` enables gate caching and lets the baseline use
  a passing train or full result for the same tree, command and toolchain.
  Fast, narrowed and failed results are excluded from this lookup. Use this
  only if the full command runs the same checks regardless of `SWARM_TIER`,
  `SWARM_BASE_SHA` and the changed paths. To share verdicts between runs,
  use a persistent cache or the same `--gate-cache-dir <dir>`. A hit appears
  in `base.log`. A resume inherits the option.
- `--sync-trunk <spec>` replays integration commits onto an advanced
  `<remote>/<branch>` or local branch and reruns the verification gate.
- An interrupt (Ctrl-C) or termination signal stops agent and test process
  groups. The queue publishes or stages the last fully verified commit according
  to the publication policy and exits with status 1. The run's object store
  retains any later fast tip for recovery. A second signal ends the process immediately.
  When the terminal or pipe the run was printing to is gone (a closed SSH
  session, `swarm run | head`), the run stops printing instead of failing.

<a id="conflict-resolution-batching-and-causal-diagnostics"></a>

### Conflict resolution and causal diagnostics

- `--union` (or `--union=all`) resolves any textual conflict by keeping both
  sides' lines (`git merge-file --union`). `--union=off` disables union merges.
- `--union=append-only` uses hunk-geometry 3-way diff3 analysis to auto-union
  only pure insert-insert append hunks (`|base| == 0`), leaving clean diff3
  conflict markers on in-place rewrites or deletions (`|base| > 0`) for the
  agent or repair step. Works in the queue and under `--land` (via POSIX `awk`
  in `.swarm/land`).
- `--union=structural` additionally resolves structured non-empty-base
  (`|base| > 0`) conflicts across import/`use` blocks, trailing-comma delimited
  lists/enums/arrays, and JSON/TOML key-value manifests, while leaving genuine
  in-place semantic rewrites unresolved.
- `--repair` gives a remaining conflict, or a candidate that fails the test
  command, to the runner once in the worker's private clone with the task text
  and failure diagnostics on stdin. The repaired result must still pass the test
  command. `results.tsv` records resolution and repair time per task.
- **Causal peer-intent trailers & error-anchor diagnostics:** Every packaged
  and landed commit attaches deterministic Git trailers (`Swarm-Task`,
  `Swarm-Intent`, `Swarm-Changes`) summarizing the task, intent, and structural
  symbol/signature mutations. Repair prompts (`repair.md`) and `.swarm/land`
  conflict responses inject a bounded (`<= 15`-line) causal peer-delta brief for
  overlapping landed commits alongside error-anchor diagnostics extracted from
  failing test logs instead of blind tail truncation.

### Concurrent landing and scheduling

- `--land` lets workers land their own work while still running. Each worker's
  prompt gains a short preamble and its clone gains `.swarm/land`, which merges
  landed work, leaves unresolved conflicts for the agent, and asks the queue to
  test and land the checkout. With `--union` or `--union=append-only`,
  `.swarm/land` resolves qualifying conflicts before asking the agent. Workers
  that exit without landing fall through to the queue. The runner must allow
  `sh .swarm/land`.
- `--gate-lanes <n>` (experimental) enables up to `n` concurrent CoW test-gate lanes backed by
  a TicToc dependency-cone ledger (`read`/`write` paths and symbols). Submissions
  whose cones are disjoint from active gates and newer commits compose in memory
  with `git merge-tree` and verify concurrently. When the tip moves, the
  recomposed tree must pass verification before the queue accepts it.

### Semantic integrity

- `--protect <pathspec>` guards protected paths (such as test suites) against
  erosion during both `--repair` and `--land`. Under `--land`, `.swarm/land`
  records the worker's initial pre-merge commit in `land-origin` so provenance
  is preserved across merges.
- `--protect-mode <lines|semantic|strict|identity>` sets the enforcement level
  for `--protect` (default `lines`). Every mode but `identity` needs a pathspec:
  giving one without `--protect` or `--profile safe|strict|proof` is refused.
  - `lines` rejects removing a landed line under `<pathspec>` other than lines
    the task's own change removed.
  - `semantic` enforces monotone test and assertion cardinality across Python,
    Rust, Go, and JS/TS test files (blocking additive sabotage such as
    `@unittest.skip`, `#[ignore]`, `.skip()`, or early returns with zero deleted
    lines) and checks delta-coverage non-erosion across previously landed
    executable lines using Python, Rust (`cargo llvm-cov`), Go (`coverprofile`),
    and JS/TS (Istanbul/LCOV) coverage collectors. Changes that share one gate
    run (a train) are also checked against each other, in
    the order they were applied.
  - `strict` adds counterfactual test-grafting, running the tip's unmodified
    protected tests against the candidate's non-test tree in an isolated
    checkpoint/worktree.
  - `identity` ratchets executed test identities (from `$SWARM_TEST_MANIFEST`,
    Xcode `.xcresult`, or runner stdout) together with diff assertion-balance
    checks so tests cannot be silently dropped or hollowed out across any
    language/toolchain. For an intentional removal, list the test IDs or file
    paths in the task's `allow_test_changes` frontmatter. Gate trains verify
    that task separately with the full suite so other tasks cannot use its
    permission. If the baseline test run names no test, the run says so:
    without names a deleted or renamed test goes unnoticed.

Swarm assigns task files in the order supplied and starts one process per task.
Trust the repository, runner and test commands as you would when running them
directly. Configure agent permissions through the runner.

## Security model

The repository, runner and test, check and accept commands are trusted and run
with your permissions. Workers are semi-trusted and should run under a
sandboxing runner. The coordinator never runs Git against a worker's own `.git`
(in task checkouts or persistent slots), nor
against the `.git` of a checkout that test code ran in, and never writes
through a link a worker planted. The test gate and acceptance checks execute
worker-authored code outside the runner's sandbox: an
unwrapped gate runs that code unsandboxed, with your permissions. Put an OS
sandbox around it with `--gate-wrapper <cmd>` or `[gate] wrapper` in
`swarm.toml`. The repository ships a wrapper script, `scripts/gate-sandbox.sh`,
for macOS and Linux, but it is still off by default. `swarm viz --serve` binds `127.0.0.1` and is a local control
plane. Notes, spawned tasks and peer-change summaries are other agents' text,
shown between explicit markers, and can still carry prompt injection. See
[SECURITY.md](../SECURITY.md) for the full model and how to report a vulnerability.

## File snapshots

```sh
swarm workspace create /tmp/workspaces agent-1 /path/to/base --apfs
swarm workspace list /tmp/workspaces
swarm workspace changes /tmp/workspaces agent-1 /path/to/base
swarm workspace destroy /tmp/workspaces agent-1
```

`list` prints the workspace names under the root, one per line, sorted. A
missing root prints nothing.

The default strategy copies files. `--apfs` uses $O(1)$ directory-level
`clonefile` on a shared APFS volume on macOS (falling back cleanly on
cross-device or unsupported filesystems). `--overlay` uses Linux overlayfs and
needs mount privileges and a Git-free snapshot, such as a directory populated by
`git archive`. Overlay base and root paths must be UTF-8 and free of commas,
colons, backslashes, double quotes and newlines. Keep the base stable while a
snapshot is in use.

`changes` lists additions, modifications, and deletions while ignoring `.git`
metadata and root `target/` build output. On `--overlay` workspaces, `changes`
scans only the overlay upper directory ($O(|\text{upper}|)$) instead of walking
the full merged tree, handling char-0/0 whiteouts, `.wh.<name>` markers,
`.wh..wh..opq`/opaque directory xattrs, and unchanged copy-ups.

The `swarm-workspace` crate also exposes `CheckpointStore` (MVCC CoW snapshots)
and `rebase_cargo_paths` (rewriting Cargo `.fingerprint` and `.d` paths) used by
`--warm-workers`, `--gate-lanes`, and `--protect-mode strict`.

## Benchmarks

- [Breakthrough offline proof suite](../bench/breakthrough/README.md) runs six
  deterministic before-vs-after mechanism proofs (`bench/breakthrough/proof_bench.py`)
  against the compiled `swarm` binary with zero model calls: diff-targeted
  mutation gating (`--mutation-gate` and `swarm verify`), cross-file SSI
  write-skew (`--ssi=escalate` / `--ssi=strict`), `--union=structural`,
  zero-token static routing (`--auto-route`), differential probe comparison
  (`swarm verify --compare`), and learned causal sensitivity (`sensitivity.tsv`).
- The [Rust comparison linked in the ablation guide](../bench/autonomy/ablation.md#commands)
  compares solo Codex, one queued worker and a planner with up to two workers.
  All solved the four shared goals. Including two additional pairs across
  the two builds, one worker and solo both solved 6/6. One worker took
  6.0% less total time and used 6.8% more weighted tokens. For a smaller comparison use
  [`ablation.py --solo-vs-one`](../bench/autonomy/ablation.md#commands).
- [Whole-goal autonomy](../bench/autonomy/README.md) compares a solo agent with
  a Swarmspace session on five goals per repository. The
  [ten-pair pilot](../bench/results/2026-12-14/autonomy/README.md) includes
  interrupted runs, independent checks and two controls. The
  [four-pair follow-up](../bench/results/2026-12-15/scoped-goals/README.md)
  compares both versions of the goal queue. A
  [three-arm pilot](../bench/results/2026-12-15/ablation-pilot/README.md)
  separates the queue from the second worker on four goals.
- [Matched Codex comparison](../bench/head_to_head/README.md) runs the same
  workloads through Swarmspace, regular Git worktrees and Gas Town. The
  [18-trial report](../bench/results/2026-12-14/head-to-head/README.md) covers
  time, estimated model cost, correctness and follow-up work.
- The [self-hosted replay](../bench/selfhost/README.md) lands Swarmspace's own
  nine self-hosted tasks again with serial landing and with gate trains, under
  the project's full gate.
  [Result](../bench/results/2026-12-14/selfhost-serial-vs-train/README.md): one
  run per arm, trains 16% faster with scripted workers and 27% faster with
  live Haiku workers.
- [Planted regressions](../bench/planted/README.md) gives scripted workers tasks
  where one breaks another's behaviour without failing the test suite, then
  checks `main`.
  [Result](../bench/results/2026-12-14/planted-regressions/README.md): Swarmspace
  stopped 7 of 7 and merged 3 of 3 controls. A worktree script that checks
  each task at landing shipped 4 of the 7. It uses no models.
- The [real-repository pilot](../bench/real-repo/README.md) compares serial landing
  and bounded trains on pinned Boltons and Faker workloads. It measures worker
  overlap and checks the published trees against upstream regression tests.
- [Protocol lab & fixtures](../bench/protocols/README.md) — `repeat.py` (default
  `n=5` runs with median/mean/p95/min/max summaries in Markdown, TSV, or JSON),
  20 registered protocol arms in `lab.py arms`, the 6-task colliding and harder
  fixtures, the 12-task `fixture-scale` workload, the 4-case `fixture-sabotage`
  integrity & order-race suite, and `exclusive_train_bench.py` (synthetic
  exclusive-lock slow-gate benchmark comparing serial `v0.1` vs `v0.2` tiered
  gate trains, warm slots, `ProtectMode::Identity`, and moving-`main` `ff-clean`
  publishing).
- [Replay benchmark and warm-base probe](../bench/README.md) — cold worktrees,
  warm worktrees, sccache, APFS clones, and Linux overlayfs comparisons.

## Version

```sh
swarm --version
```

`swarm --version` and `swarm -V` print `swarm <version> (<commit>)` and exit with
status 0. `<commit>` is the 12-character Git commit the binary was built from.
The value `commit unknown` means the build had no Git repository to read.

## Develop

Run `sh scripts/verify.sh` for the full local check. It checks plugin skill
consistency, runs the offline Python suites with `uv` and isolates Swarmspace
state in a temporary directory. The script uses a minimal Git template and
ignores global and system Git configuration for its temporary repositories.
On macOS it uses the Git executable from `xcrun --find git` when that version
is at least 2.40. Otherwise it uses Git on `PATH`. On Macs with 10–13 logical
CPUs, the script defaults to 14 Rust test threads to overlap subprocess waits.
Set `RUST_TEST_THREADS` to choose another count. Test binaries still run in
sequence.

To run only the Rust steps with your usual Git, use a temporary `SWARM_HOME`
as well.

```sh
(
  export SWARM_HOME="$(mktemp -d)"
  unset SWARM_BROKER_SOCK
  cargo fmt --all --check &&
    cargo clippy --all-targets --locked -- -D warnings &&
    cargo test --locked --all
)
```

On Linux with bubblewrap, use `sh scripts/verify.sh` for integration tests.
The [test harness](../scripts/linux-fixtures.sh) mounts a private temporary
directory for marker files shared by scripted test processes. The sandbox
then applies its read-only repository and coordinator mounts. This grant
exists only for fixtures. For an additional check with production mounts,
run `cargo test --locked -p swarm-cli --test cli_workflows sandbox_and_sidecars::`
with a temporary `SWARM_HOME`. Two trusted tests of checkout swaps and
hard links explicitly bypass the sandbox so the filesystem defenses can be
exercised even on systems where those operations are blocked at the mount.

The 100-workspace scale test needs a copy-on-write backend. The Linux
fixture uses a temporary filesystem inside a private user and mount namespace
to support kernel OverlayFS even in a container without `/dev/fuse`. It needs
`unshare`, `mount`, `mountpoint` and `umount`. Production lazy workspaces try
`fuse-overlayfs` first, then kernel OverlayFS if already permitted, then
clones, reflinks or independent copies. Only Git-free snapshots with safe
mount paths qualify for overlays. The full-copy fallback cannot meet the
scale test's storage budget. If unmounting fails, clear the busy mount
before retrying cleanup.
The Linux container script also requires nested bubblewrap support, including
a mountable `/proc`. Check host namespace policy if its preflight fails.

See [AGENTS.md](../AGENTS.md) for invariants and [CONTRIBUTING.md](../CONTRIBUTING.md).
Swarmspace also develops itself and checks the candidate CLI with offline
scripted workers before merging. See the [self-hosting guide](self-hosting.md).

Dual-licensed under [MIT](../LICENSE-MIT) or [Apache 2.0](../LICENSE-APACHE).

## Reproduce, repair, and triage reported issues

The experimental `swarm fix` command supports:

- `swarm fix --audit <issue> [<repo>] -- <runner> [args...]` (investigate,
  independently review, classify uncertainty, run failure/control twice under
  native isolation, record in `$SWARM_HOME/ledgers/`, include Rust `src/lib.rs`
  public exports, print JSON).
- `swarm fix --replay <report.json> [<repo>]` (run approved reproducer on
  `HEAD` without model calls).
- `swarm fix --repair <report.json> [<repo>] [--test <cmd>] [--jobs <1..16>] [--max-rounds <1..100>] [--budget <usd>] [--json] -- <runner> [args...]`
  (connect approved reproducers to bounded `swarm improve` repairs on a local
  review branch).
- `swarm fix --issues <file-or-dir> [<repo>] [--execute] [--repair-runner <command>] [--test <cmd>] [--jobs <1..16>] [--max-rounds <1..100>] [--budget <usd>] [--json] -- <runner> [args...]`
  (local issue backlog ingestion, duplicate/dependency validation, strict scope
  and prerequisite enforcement, pinned base commit, optional combined repair,
  non-zero exit on errors/incomplete repairs, and review report or single JSON).

See the [audit guide](reproducer.md) for runner setup and limitations.
