# swarmspace

Swarmspace runs coding agents in parallel on one Git repository. Each worker
gets a private clone. The `swarm` CLI tests each proposed change on top of
the work already accepted and publishes the passing changes to a local branch.

**Try it locally** with Git, Rust and a POSIX shell. From a checkout, run
`sh scripts/try-local.sh`. The [demo](#try-a-local-run) creates a temporary
repository and needs no model credentials. One task deliberately fails its
acceptance check so you can see how the queue handles dependent work.

[Compare measured results](docs/status.md) across real and synthetic backlogs,
or [measure hands-on time](docs/field-trial.md) with your own workflow.

[Install](#quick-install) · [Run agents](#run-agents) ·
[Full CLI reference](docs/standalone-guide.md#commands) ·
[Project status](docs/status.md) · [Roadmap](docs/roadmap.md) · [Security](SECURITY.md)

## Requirements

Use macOS or Linux with a POSIX shell, Git 2.29 or newer and Rust 1.87.0.
Use Git 2.40 or newer for the full test suite or multiple gate lanes outside
train mode. The Rust workspace uses only the standard library.

## Quick Install

Build from the checkout to get the commands in this guide. If you already
have the repository, start in its root and skip the first two lines.

```sh
git clone https://github.com/derens99/swarmspace.git
cd swarmspace
git --version
rustc --version
sh scripts/install.sh --from-source
export PATH="$HOME/.local/bin:$PATH"
swarm --version
```

The checkout pins Rust 1.87.0. If you use rustup and the toolchain is
missing, run `rustup toolchain install 1.87.0`. The installer writes
`~/.local/bin/swarm`. Keep the PATH setting in your shell profile if needed.

### Version

This checkout builds **Swarmspace 0.4.0-dev**. Check for `swarm 0.4.0-dev` and a
commit ID. If another version runs, check `command -v swarm`.

The [installation guide](docs/standalone-guide.md#quick-install) covers
Homebrew, release archives and custom install directories. Use the source build
above for these examples. See the [migration guide](docs/migration.md)
before upgrading a project with existing runs.

## Try a local run

From the Swarmspace root, run the [local exercise](scripts/try-local.sh).

```sh
sh scripts/try-local.sh
```

The script builds a debug CLI, clones the committed project under
`/tmp/swarm-local.*`, removes the clone's remote and sets a temporary
`SWARM_HOME`. All task edits and branch updates stay in that scratch clone.
Keep the printed scratch path. The script leaves the run there for review.

Two shell workers start together. A third task needs both of their outputs.
The project check is `cargo check --locked --offline -q`. The first two
tasks check that their requested files exist. The index task checks that
both links appear in README.md. A separate final check verifies the content,
the links and the absence of `docs/typo.md`.
Automatic merging is disabled.

| Task | First attempt | Why |
| --- | --- | --- |
| `intro` | Lands | The worker creates `docs/intro.md`. |
| `guide` | Fails acceptance | The worker writes `docs/typo.md` instead of `docs/guide.md`. |
| `index` | Waits | It needs both documents before it can link them. |

**Expect `ACCEPTANCE CHECK FAILED` on the first attempt.** The project
still compiles with a missing guide. The task check catches that mistake.
The script verifies this outcome and prints commands with your actual paths.

## Review the next action

Follow the printed commands from the same directory. The examples below
use the CLI built by the script. Replace the example scratch path once.

```sh
lab=/tmp/swarm-local.XXXXXXXX
SWARM_HOME="$lab/home" target/debug/swarm inspect "$lab/repo" --run "$lab/run"
SWARM_HOME="$lab/home" target/debug/swarm next "$lab/repo" --run "$lab/run"
cat "$lab/run/agent-2/test.log"
git -C "$lab/repo" diff --stat HEAD integration/docs
```

`inspect` reports the outcomes and destination. `next` recommends an action.
Both read local records without starting agents. The diff should contain
only the introduction. Look in the test log for the failed file check.

### Retry the unfinished tasks

The scripted worker looks for a marker on its second attempt. Create it
and resume the saved run. This fix is specific to the exercise. The final
check is deferred on the partial run and restored automatically on resume.

```sh
touch "$lab/retry"
SWARM_HOME="$lab/home" target/debug/swarm resume "$lab/run" --no-auto-merge
SWARM_HOME="$lab/home" target/debug/swarm inspect "$lab/repo" --run "$lab/run-resume"
SWARM_HOME="$lab/home" target/debug/swarm next "$lab/repo" --run "$lab/run-resume"
git -C "$lab/repo" diff HEAD integration/docs-resume
git -C "$lab/repo" log --oneline HEAD..integration/docs-resume
```

Look for a verified goal verdict, both documents and the links in README.md.
The introduction should appear once in the commit history. The retry kept
the accepted work, corrected the guide and unblocked the index. The result
remains on `integration/docs-resume` for review.

When you're done, use the cleanup command printed by the script after
checking the scratch path. This removes the example branches and logs.
See [local decision review](docs/local-review.md) to record feedback on
recommendations or [repeat the local exercise](#try-a-local-run).

## Security model

Before using a real runner, choose a repository you trust. Review its
`swarm.toml`, task files, runner and test commands. Use a sandboxed runner
and keep credentials out of worker checkouts.

**Tests can execute worker-written code with your permissions.** Runner
sandboxing ends at the runner. The coordinator isolates its checks separately.
Default `auto` mode warns before falling back to direct execution. Require native isolation
with `--sandbox=on` or supply a trusted `--gate-wrapper` or `[gate] wrapper`
for checks. A wrapper takes precedence over native gate isolation. The supplied
[gate wrapper](scripts/gate-sandbox.sh) restricts writes and allows network
access. Read the [security model](SECURITY.md) before choosing a wrapper.

## Run agents

For your first project run, choose a small change with an observable result.
Start in a trusted repository with at least one commit. Workers see committed
`HEAD`. Commit any prerequisites first, including files the test command needs.

This example assumes a Rust project with a committed Cargo.lock, an
authenticated Codex CLI and no existing `docs/intro.md`. Substitute your
project's test command and the absolute path to the wrapper you reviewed.

```sh
wrapper=/absolute/path/to/swarmspace/scripts/gate-sandbox.sh
work=$(mktemp -d)
branch="integration/intro-$(basename "$work")"
cat > "$work/intro.md" <<'TASK'
---
name: intro
accept: test -s docs/intro.md
---
Create docs/intro.md with the steps to build and test this project.
Use commands from the repository. Leave other files unchanged.
TASK

swarm plan . "$work/intro.md"
```

`plan` previews dependencies and potential conflicts without starting a
worker. Check the plan, then use the same shell for the run.

```sh
swarm run . "$branch" "$work/run" 'cargo test --locked' \
  --jobs 1 --no-auto-merge --gate-wrapper "sh \"$wrapper\"" \
  "$work/intro.md" -- codex -a never exec --sandbox workspace-write -
```

- Use a fresh branch name and a new run directory outside the repository.
- The test command must pass on the starting commit in a clean checkout.
  Include setup such as `npm ci && npm test` if you need ignored dependencies.
- The command after `--` reads the task on stdin. The worker can leave
  edits on disk or commit them. Model calls may incur charges.
- `--no-auto-merge` keeps the result on a review branch even when local
  automatic merging is enabled.

### Check what landed

```sh
swarm inspect . --run "$work/run"
swarm next . --run "$work/run"
swarm pr "$work/run"
git diff HEAD "$branch"
```

`swarm pr` writes a report locally. Opening a pull request requires `--open`.
Check that the documented commands actually work. The acceptance check here
only proves that the file exists and has content.

For tasks with an `accept:` command, workers can run `sh .swarm/accept`
entirely inside their checkout. Give the sandbox access to the required
runtime. The queue checks the submitted change independently. For a task
that names one source file and provides an acceptance check, Swarmspace
uses a short excerpt of that file instead of scanning related files.

A partial run can exit 1 and still publish passing tasks. Check the destination
in `summary.json` before diffing. For a failed task, read its worker and test
logs, address the cause and use `swarm resume "$work/run" --no-auto-merge`.
On resume, agent prompts identify the previous failure stage and include
recognized assertion values when available. Review the destination reported
by the retry. If the baseline failed or
the runner was missing, fix that setup before starting a fresh run.

To add a second worker, give it another task file before `--` and set
`--jobs 2`. Declare prerequisites with `depends_on: [intro]` when a task
needs the introduction. See the [task file format](docs/self-hosting.md#writing-a-task-file)
and [run records](docs/standalone-guide.md#run-agents).

## From a goal to a review branch

If you have a desired outcome but no task files, preview likely source paths
locally without calling a model.

```sh
swarm goal "Add CSV export and document it" . --suggest-paths
```

For a project with a trusted default runner and gate wrapper configured,
replace these Make targets with your project tests and an independent
end-to-end check of the export.

```sh
swarm goal "Add CSV export and document it" . --execute --jobs 2 \
  --no-auto-merge --test 'make test' --final-check 'make check-csv-export'
```

Omit `--execute` to stop after planning. Planning can call a model.
Use `--max-tasks 1` to send the request directly to one worker.
The final check exercises the combined result. A completed queue can still
have an unverified goal. Read the verdict with `swarm inspect .`.

See [goal sessions](docs/goal-sessions.md) for scoped edits, named checks,
repair limits and resumable work. Overlapping checks keep related edits
together.

For a scoped repair with an independent input generator and oracle, run
`swarm challenge <repo> <policy.json> <new-dir> -- <runner> [args...]`.
It compares two fixes, tests a synthesis and leaves a patch for review.
Check `accepted` and the unknown cases in [the report](docs/challenge.md)
before using the patch. No branch moves.

## Discover issues in Swarmspace

From the repository root, run `sh scripts/discover-self.sh --audit` for a
ranked list of reproducible CLI issues, or `sh scripts/discover-self.sh --execute`
to discover and repair them on a review branch. Both modes use Codex credits.
Investigators write the examples and controls. A separate reviewer ranks
the findings. See [discovery limits and evidence](docs/discovery.md).

For [repository discovery](docs/repository-discovery.md), run
`sh scripts/discover-repo.sh --audit` to sample three source areas, or
`sh scripts/discover-repo.sh --execute --cycles 8 --minutes 150` to attempt
one rotation with repairs. Use `--start 1` through `--start 8` to choose
the first group. Continue an interrupted run with
`sh scripts/discover-repo.sh --resume /absolute/path/to/repository.run`.
Wait for any surviving stage to exit first. New runs reuse completed
investigation and ranking stages from saved Git commits. A stage interrupted
before its checkpoint and any unfinished repair can spend credits again.
Both modes use Codex credits and run worker-written tests in sandboxed
checkouts. Use a trusted, isolated development machine.
Review the resulting local branch and run [full verification](docs/standalone-guide.md#develop)
with `sh scripts/verify.sh` before merging. On macOS the script prefers Git
2.40 or newer from the active Apple developer tools.
The [24-cycle follow-up campaign](bench/results/2026-12-20/repository-discovery-reliability/README.md)
completed unattended and remains on a local review branch.

## Run a bounded improvement campaign

Use [`swarm improve`](docs/improvement.md) to audit committed code against
an external policy, then fix the failing requirements on one local review
branch. The audit runs the policy checks without starting a worker.

```sh
swarm improve . --policy "$policy" --json
swarm improve . --policy "$policy" --execute --jobs 2 --max-rounds 5 --max-cost-usd 5 \
  --goal "Fix the failing reliability checks" --test 'make test' -- /path/to/worker
```

The policy sets editable paths, independent checks and a time limit. Review
the report and diff before merging. For this repository, the
[`v1_readiness` example](docs/improvement.md#try-it-on-swarmspace) exports
a small offline suite that tests the built CLI in disposable repositories.
Run `sh scripts/improve-self.sh` for the local audit. Add `--execute` to
enable bounded Codex repairs after reviewing the checks and cost limits.

## Choose a workflow

Run `swarm init` to see the checks and runners available in your project.

| What you have | Where to start |
| --- | --- |
| Written task files | Preview with `swarm plan`, then use `swarm run` on a local review branch. |
| A specification | Use [`swarm goal`](docs/goal-sessions.md) to draft tasks or start a resumable session. |
| A backlog with checks and file assignments | Audit with [`swarm improve`](docs/improvement.md) before authorizing repair rounds. |

Use `swarm inspect` to see the outcome, `swarm resume` for unfinished tasks,
and `swarm pr` for a report. See the [migration guide](docs/migration.md)
before upgrading scripts or resuming earlier runs.

### Group checked tasks and verify a candidate

For short Markdown tasks with an `accept:` command, plan into a **new**
directory outside the checkout. Inspect the JSON mapping before handing
the generated files to `swarm run`.

```sh
swarm plan . "$work"/issues/*.md --group-checked "$work/groups" --json
swarm run . review "$work/run" 'cargo test' --no-auto-merge \
  "$work"/groups/*.md -- codex -a never exec --sandbox workspace-write -
swarm verify . main..review --independent "$work/checks/first.md" --independent "$work/checks/second.md" --json
```

The planner groups edits to the same tracked file, then pairs a prerequisite
file with its sole consumer when that consumer has no other prerequisite
group. For example, a parser and the one command that depends on it can
land together. It pairs from the start of a chain, at most two files per
pair. It keeps edges at forks and joins and skips files split across groups.
It then balances independent groups across batches.

Each task costs one unit plus one per complete 640 bytes of body and one
per complete 1,024 bytes of check. A same-file group can use six units.
A dependency pair can use eight units in total. An independent batch has
six units including one per additional file. Oversized tasks and tasks
without a single clear tracked edit target stay separate.
These estimates are static. Check the mapping before starting workers.
Name edit targets in prose or inline code, outside fenced examples.
Only `name:`, `depends_on:` and `accept:` are supported. The planner
preserves dependency order inside each group and rewrites external edges.
Each group lands as a unit and must pass every member's check. An internal
dependency loses its separate integration gate. Leave tasks separate when
that checkpoint matters.

Checked Markdown workers share a run-local index of tracked source paths
and definition locations at the same base revision. Each worker receives
up to 8 KiB of quoted excerpts and related signatures from its own checkout.
The index scans up to 400 source files and 8 MiB, skipping files over
512 KiB and symlinks. Treat repository text as untrusted input. Shell
runners and mapped goal checks keep their own prompt handling.

Use fresh workers and set the concurrency limit with `--jobs`.

Keep trusted independent checks outside worker reach. Each Markdown file
supplies an `accept:` shell command and an optional unique `name:`.
Each command gets a fresh checkout of each pinned commit and must exit
1 on the base and 0 on the candidate. Other exits and timeouts (90 seconds
per execution) are errors. Use `--gate-wrapper` to isolate checks. Inspect
the cause of a base failure before trusting a check. A failing exit alone
cannot distinguish the intended bug from a broken fixture.

## Commands

Use `swarm help` to list commands and `swarm help run` for individual flags.
The [standalone guide](docs/standalone-guide.md#commands) covers the full CLI,
including calibration, verification, publishing and rollback.

### Let Swarmspace choose and finish a task

[Autopilot](docs/autopilot.md) previews work from a trusted local policy.
Review its allowed files, checks and budgets before enabling execution.

## Profiles & Automated Lifecycle

### Automatically integrate into local main

Keep automatic merging off until you have an independent `--final-check`.
The coordinator rejects common no-ops, masked failures and repetitions of
the gate or task check. Final acceptance reruns get separate clean trees
so their files cannot satisfy the outcome check. You still need an assertion
that exercises the intended behavior.
[Automatic integration](docs/standalone-guide.md#automatically-integrate-into-local-main)
covers clean checkout requirements, moving branches and rollback refs.

### Profiles

[Compare profiles](docs/standalone-guide.md#profiles) and their defaults
for verification, protected files and worker behavior.

- <a id="planning-dependencies-and-budgets"></a>[Dependencies and budgets](docs/standalone-guide.md#planning-dependencies-and-budgets) ·
  <a id="execution-limits-caching-and-signals"></a>[Limits and caching](docs/standalone-guide.md#execution-limits-caching-and-signals) ·
  <a id="hedged-rescue-and-model-escalation"></a>[Manual Rescue](docs/standalone-guide.md#visualization-mcp--swarm-blocks)
- <a id="calibration-warm-slots-gate-trains--broker-v020"></a>[Calibration, warm slots and broker](docs/standalone-guide.md#calibration-warm-slots-gate-trains--broker-v020) ·
  <a id="file-snapshots"></a>[File snapshots](docs/standalone-guide.md#file-snapshots)
- <a id="conflict-resolution-batching-and-causal-diagnostics"></a>[Conflict resolution and diagnostics](docs/standalone-guide.md#conflict-resolution-and-causal-diagnostics) ·
  <a id="concurrent-landing-and-scheduling"></a>[Concurrent landing](docs/standalone-guide.md#concurrent-landing-and-scheduling)
- <a id="proof-carrying-verification-semantic-concurrency--zero-token-routing"></a>[Verification and routing](docs/standalone-guide.md#proof-carrying-verification-semantic-concurrency--zero-token-routing) ·
  <a id="semantic-integrity"></a>[Semantic integrity](docs/standalone-guide.md#semantic-integrity)

With `--affected-tests`, set `SWARM_NATIVE_CHECKS=1` to [check selections with
Cargo, Go or Python](docs/standalone-guide.md#native-affected-test-checks).

## Worker assists

[Worker assists](docs/standalone-guide.md#worker-assists) cover acceptance
checks, repair hints and coordination between workers.

### Task mail

Use `sh .swarm/broadcast "<question>"` to ask up to 16 other tasks in messages or adaptive mode.
Use [task mail](docs/standalone-guide.md#task-mail) for questions between
workers. See the [operator guide](docs/agent-communication.md) for examples.

<a id="adaptive-collaboration"></a>
<a id="collaboration-status"></a>

See [adaptive collaboration](docs/standalone-guide.md#adaptive-collaboration)
for automatic assignments and [collaboration status](docs/standalone-guide.md#collaboration-status)
for progress and diagnostics.

## Visualization, MCP & Swarm Blocks

`swarm viz <run-dir>` writes `blocks.html` for local review. Adding `--serve`
starts a local control server. See the [activity and MCP argument reference](docs/standalone-guide.md#visualization-mcp--swarm-blocks).

`swarm mcp` serves these tools over stdio.

| Purpose | Tools |
| --- | --- |
| Setup | `swarm_init`, `swarm_calibrate`, `swarm_slots`, `swarm_broker_status` |
| Plan and run | `swarm_goal`, `swarm_plan`, `swarm_start`, `swarm_resume` |
| Review | `swarm_list_runs`, `swarm_status`, `swarm_open_blocks`, `swarm_verify`, `swarm_pr` |
| Integrate | `swarm_merge`, `swarm_land_staged`, `swarm_rollback` |

## Agent IDE Plugins

[Antigravity](plugins/antigravity/README.md) ·
[Claude Code](plugins/claude-code/README.md) · [Codex](plugins/codex/README.md)

## Maturity

Start with serial landing. Read [project status](docs/status.md) for measured
defaults and [experimental options](docs/standalone-guide.md#maturity) before
changing how the queue schedules work.

## Benchmarks

The [offline rehearsal](bench/results/2026-12-23/roadmap-replay/README.md)
tests retry and final grading on 60 seeded Python and JavaScript repairs.
It uses reference patches. The [field trial](docs/field-trial.md) measures
active developer time separately from model usage and waiting.

On [larger seeded backlogs](bench/results/2026-12-22/context-batching/README.md)
the new planner and shared source context delivered 1.12× solo throughput
at 76.6% higher estimated model cost per fix. All workflows passed the
initial checks. Two additional Funcy probes reduced the new queue's score
to 58/60, versus 57/60 for solo and 59/60 for the previous queue.

The [five-project campaign](bench/campaign/README.md) compares solo Codex,
a parallel script and Swarmspace on 20 historical fixes. In the
[grouped comparison](bench/results/2026-12-21/campaign-adaptive/README.md),
Swarmspace and solo each verified 60/60, while the script verified 57/60.
Swarmspace delivered 1.23× solo throughput at 22.5% higher estimated model
cost per verified fix. The throughput ratio fell to 1.07× in the ten
project rounds without sandbox denials. These are repeated Python tasks.
The [earlier rerun](bench/results/2026-12-21/campaign-recheck/README.md)
used different worker instructions and checks.

The [benchmark index](docs/standalone-guide.md#benchmarks) separates scripted
checks from live agent comparisons. See the [scripted polyglot and collaboration
results](bench/results/2026-12-18/p2-local/README.md) for reproducible offline examples.
The [live comparison](bench/results/2026-12-18/autonomous-correctness/README.md)
includes withheld tests and a replay of shared mistakes. The
[experiment archive](bench/README.md) covers model-specific trials and the
[local dashboard](bench/protocols/README.md#live-worker-comparison).

## Reproduce, repair, and triage reported issues

The experimental `swarm fix` command supports four modes:

- `swarm fix --audit <issue> [<repo>] -- <runner> [args...]` investigates
  one issue using committed Python or Rust excerpts (including Rust
  `src/lib.rs` public exports), independently reviews the expectation,
  classifies uncertainty, runs the failure/control pair twice under native
  gate isolation, records the outcome in `$SWARM_HOME/ledgers/`, and prints JSON.
- `swarm fix --replay <report.json> [<repo>]` runs an approved reproducer on
  `HEAD` without model calls.
- `swarm fix --repair <report.json> [<repo>] [--test <cmd>] [--jobs <1..16>] [--max-rounds <1..100>] [--budget <usd>] [--json] -- <runner> [args...]`
  re-verifies an approved reproducer on `HEAD` and repairs it via
  `swarm improve` on a local review branch.
- `swarm fix --issues <file-or-dir> [<repo>] [--execute] [--repair-runner <command>] [--test <cmd>] [--jobs <1..16>] [--max-rounds <1..100>] [--budget <usd>] [--json] -- <runner> [args...]`
  loads a local JSON/Markdown issue backlog, rejects duplicate IDs and cycles,
  enforces explicit `paths` scope and declared `depends_on` prerequisites, pins
  one base commit across audit and repair, optionally repairs actionable defects
  on one local review branch, exits non-zero on errors or incomplete repairs,
  and prints a review report (or a single JSON document with `--json`).

See the [audit guide](docs/reproducer.md) for runner setup, repository
adapters, finding ledger prioritization, and limitations.

## Develop

Read [the crate map](docs/crates.md), [AGENTS.md](AGENTS.md) and [CONTRIBUTING.md](CONTRIBUTING.md).
See [development checks](docs/standalone-guide.md#develop), the
[self-hosting guide](docs/self-hosting.md), [design notes](docs/design/0001-shared-workspace.md)
and [launch post](docs/launch-post.md).

Dual-licensed under [MIT](LICENSE-MIT) or [Apache 2.0](LICENSE-APACHE).
