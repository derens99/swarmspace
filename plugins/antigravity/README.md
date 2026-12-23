# Swarmspace Plugin for Antigravity

Integrates `swarmspace` into Antigravity as an MCP server, the **Swarm Blocks** MCP App (`aux_pane` and `global` entrypoints), and a planner skill.

Use `swarm --version` to check that the server runs the same 0.4.0-dev code
as this plugin. See [installation](../../README.md#quick-install) and
[migrating earlier runs](../../docs/migration.md). If saved settings are
invalid or require a retired mode, `swarm_resume` stops before dispatch.

See the [shared plugin guide](../common.md) for MCP settings, model examples,
verification, automatic merges and local goal sessions.
For inline MCP tasks, `depends_on` in prompt frontmatter can refer to
another task by its explicit name, even when it resembles a positional
alias such as `agent-1`.
Use separate behavioral assertions for automatic merges. The CLI also offers
[`swarm challenge`](../../docs/challenge.md) to compare fixes without moving a branch.
[Live discovery](../../docs/discovery.md) uses Codex credits to investigate,
reproduce and rank CLI issues in Swarmspace itself.
[Repository discovery](../../docs/repository-discovery.md) also spends
credits. It runs worker-written tests in sandboxed checkouts. Wait for
surviving stages to exit before resuming. New runs reuse checkpointed
investigation and ranking results. Incomplete repairs can spend credits
again. Review the local branch and run [full verification](../../docs/standalone-guide.md#develop)
with `sh scripts/verify.sh` before merging. The script isolates Git settings
and prefers a compatible Apple Git on macOS.
For repeated audits and scoped fixes, use the CLI
[`swarm improve`](../../docs/improvement.md) with a trusted policy and an
explicit worker. It keeps the result on a local review branch. To audit
Swarmspace itself from source run `sh scripts/improve-self.sh` at the repository root.

## Install

1. From the repository root, install `swarm`:
   ```sh
   sh scripts/install.sh --from-source
   ```
2. Load this directory (`plugins/antigravity/`) as an Antigravity plugin.

`mcp_config.json` starts `bin/swarm-mcp`, which looks for the binary in `SWARM_BIN`, `PATH`, `~/.local/bin`, `~/.cargo/bin`, then the checkout's `target/release` and `target/debug`.

## MCP tools

`swarm mcp` exposes 16 public tools (plus seven app-only `app_*` tools):

| Tool | Required arguments | Purpose |
| --- | --- | --- |
| `swarm_init` | `repo` | Zero-token repo onboarding: detect ecosystem, test/check commands, installed runners, optional enhancer CLIs, and starter commands; optionally run `calibrate`. |
| `swarm_calibrate` | `repo`, `full_cmd` | Measure gate performance and resources for `repo` using `full_cmd`. Write `swarm.toml` or, with `local: true`, `.swarm/local.toml`. |
| `swarm_goal` | `repo`, `goal` | Ask a planner to split `goal` into task files for `repo` and analyze dependencies without starting a run. Set `auto_route: true` for zero-token static routing on scoped multi-file goals, or `contract_first: true` to prepend a Wave-0 `contract` stub task. The planner runs in a private checkout of `HEAD`; `out_dir` must be new or empty. |
| `swarm_plan` | `repo`, `tasks` | Predict dependency waves, static coupling, cross-task interface hazards and file conflicts for `tasks` in `repo` without running agents. |
| `swarm_verify` | `repo` | Verify a commit range (`range`, default `HEAD~1..HEAD`) or tracked `run_dir` with baseline tests and diff-targeted mutation auditing (`test_cmd`, `mutation_budget`, `min_kill_pct`, `mutation_timeout_s`), or compare two candidate revisions (`compare: [ref_a, ref_b]`, `probe_cmd`, `probe_inputs`) with the differential disagreement oracle. |
| `swarm_start` | `repo`, `tasks` | Launch `tasks` in `repo` in the background and open Swarm Blocks. |
| `swarm_status` | none | Show progress, guard results, mutation proof (`mutation-proof.json`) and semantic concurrency counts for `run_dir` or the latest run. |
| `swarm_list_runs` | none | List recent active and completed runs. |
| `swarm_resume` | `run_dir` | Retry failed or interrupted tasks from `run_dir`. `post_merge` needs a resume that merges (`auto_merge: true`). |
| `swarm_merge` | `repo`, `branch` | Verify and merge `branch` in `repo` and save a rollback ref. |
| `swarm_land_staged` | `repo` | Fast-forward the `target` branch in `repo` to `refs/swarm/staged/<branch>` when safe. Pass `ref` to choose among several staged tips; the reply lists tips still waiting. |
| `swarm_rollback` | `repo`, `rollback_ref` | Restore `repo` to `rollback_ref`. Commits made after the merge stop it unless `discard_later_commits` is true. |
| `swarm_pr` | `run_dir` | Build a review report for `run_dir`. Set `open: true` to create a GitHub pull request. `push` defaults to `false` (set `push: true` to push the integration branch first); the `swarm pr` CLI pushes unless `--no-push` is given. |
| `swarm_slots` | `repo` | Manage warm workspaces and build caches for `repo`. Set `action` to `status` (default), `prune` or `reset`. |
| `swarm_broker_status` | none | Show build leases, queued builds and resource policy for the machine-wide broker. |
| `swarm_open_blocks` | none | Open Swarm Blocks for `run_dir` or the latest run. |

For `swarm_plan` and `swarm_start`, pass an absolute `repo` path and a nonempty list of `tasks`. Each task can be a Markdown file path or an object with `name` and `prompt`. Optional fields are `depends_on`, `allow_test_changes`, `model`, `runner`, `accept` (one shell line that must exit 0 after the test gate) and `budget_usd` (a finite, non-negative USD number).

You can omit `test_cmd` from `swarm_start` if `swarm.toml` defines `full_cmd` under `[gate]`. Otherwise, supply the verification command in `test_cmd`.

Other start options include `profile` (`fast`, `safe`, `strict`, `proof`), `branch`, `model`, `runner`, `jobs`, `timeout`, `test_timeout`, `auto_merge`, `final_check`, `post_merge`, `prune_workspaces`, `max_cost_usd`, `affected_tests`, `union_mode`, `ssi_mode`, `mutation_gate`, `mutation_budget`, `mutation_min_kill`, `mutation_timeout_s`, `interaction_guard`, `sandbox`, `sidecars`, `eager_workers`, `reuse_landed_baseline` and `restore_failed_edits`. `swarm_start` always bounds a worker: without `timeout` it uses 360 seconds when there is no `swarm.toml`, and four times `[gate] timeout_s` (at least 1800 seconds) when there is one. A value or request `swarm run` would reject (such as `post_merge` without `auto_merge`), or a run that exits at once, is returned as an error instead of "Started".

| `swarm_start` option | CLI flag | Effect |
| --- | --- | --- |
| `gate_cache: true` | `--gate-cache` | Reuse gate results for identical candidate trees. |
| `gate_cache_dir` | `--gate-cache-dir` | Choose where to store cached results. |
| `sync_trunk` | `--sync-trunk` | Follow a branch such as `main` or `origin/main`. Replay and recheck integration commits when it advances. |
| `gate_wrapper` | `--gate-wrapper` | Start every gate, check and acceptance command through this command, for example an OS sandbox. |
| `protect` | `--protect` | Guard these paths (such as `tests`) against erosion by a landing. `protect_mode` `lines`, `semantic` or `strict` is refused without it or `profile` `safe`, `strict` or `proof`. |
| `union_mode` | `--union=<mode>` | Auto-union mode (`off`, `all`, `append-only`, `structural`). |
| `ssi_mode` | `--ssi=<mode>` | Symbol-level SSI write-skew guard (`off`, `escalate`, `strict`). |
| `interaction_guard` | `--interaction-guard=<mode>` | Built-in multi-agent interaction guard (`off`, `report`, `enforce`). |
| `sandbox` / `sidecars` | `--sandbox=<mode>` / `--sidecar` | Default-on OS sandbox (`auto`, `on`, `off`) and ephemeral per-slot sidecars. |
| `mutation_gate` / `mutation_budget` / `mutation_min_kill` / `mutation_timeout_s` | `--mutation-gate` / `--mutation-budget` / `--mutation-min-kill` / `--mutation-timeout` | Diff-targeted mutation auditing (`off`, `report`, `enforce`), mutant budget (default 8), minimum kill rate 0–100 (default 80), and per-mutant timeout in seconds. |
| `eager_workers` / `reuse_landed_baseline` / `restore_failed_edits` | `--eager-workers` / `--reuse-landed-baseline` / `--restore-failed-edits` | Start workers alongside baseline, reuse passing full/train baselines, and restore failed edits on resume. |

Tools that take a `run_dir` also accept runs started from the command line, which register in `$SWARM_HOME/runs.tsv`. `swarm_list_runs` also shows your own `swarm-*` run directories found in `/tmp`, marked untracked; those are never accepted as a `run_dir` or used as the default run.

## Swarm Blocks (`ui://swarmspace/blocks.html`)

Swarm Blocks uses `app_poll_run` to refresh the tower, quarantined blocks, agent workbenches, file-overlap blueprint and Proof Badges (mutation kill rate, collapsible Surviving Mutants inspector, and SSI/monotone/structural merge counts). All seven `app_` tools are app-only.

The **Collaboration** panel shows original and discovered tasks, changed
dependencies, current blockers, agreement versions, and filterable activity
by task, event type, or thread. It shows public summaries, wait time, and
reported cost. Saved `swarm viz` HTML provides the same filters for replay.

| Control | Behavior |
| --- | --- |
| Cost | `$` per agent and total, when runner logs report `total_cost_usd` |
| Log tail | Recent runner output for the selected agent |
| View Diff | Diff of one block (`app_block_diff`) |
| Merge | Verified merge of the run's branch (`app_merge_run`) |
| Rollback | Restores the pre-merge ref (`app_rollback_run`) |
| Kill | Stop the selected worker (`app_kill_worker`) |
| Rescue | Request a fresh worker for the same task with an optional hint (`app_rescue_worker`) |
| Worker selection | Save an approved worker for the next local Autopilot run (`app_set_worker`) |
| Resume | Retry unlanded tasks with the public `swarm_resume` tool |

## Live control plane in a browser

```sh
swarm viz <run-dir> --serve [port]    # http://127.0.0.1:7878/
```

The browser uses HTTP without an MCP host. Open the tokenised URL that `swarm viz --serve` prints; every route requires that token. It supports View Diff, Merge, Rollback, Kill (`/api/kill`), Rescue (`/api/rescue`) and worker selection (`/api/worker`). The Resume run button uses `POST /api/resume` to retry unfinished work.

## Argument checks, run directories and replies

Calibration reports when Swarm skipped the concurrency probe or selected
experimental gate lanes. The CLI and MCP use the same profile settings.

MCP checks calls against each tool's `inputSchema` before starting work.
Errors name the tool and the missing, unknown or mistyped argument. Omit
`runner` to use the default. An explicit runner must be a non-empty array
of strings starting with a program name. A string, `null` or an empty array
is an error. Inline tasks require a unique, non-empty `name` and a `prompt`.

`swarm_start` returns the run ID, directory, branch, PID and log path.
With a custom `--data-dir` or `SWARM_MCP_DATA_DIR`, runs go under
`<data-dir>/runs`. The default is `$SWARM_HOME/mcp/runs`. Set `run_dir` to choose a new
directory. Use `swarm_list_runs` for a summary and `swarm_status` for full
state, including task details.

For collaborative runs, `swarm_status` and `app_poll_run` expose a bounded
`collaboration` object with task dependencies, blockers, decisions, contract
versions and ordered journal event IDs. The IDs carry across resume.
Private question and reply bodies are available through local
`swarm inspect <repo> --run <dir> --private-messages`.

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

## Skill

[`skills/swarmspace/SKILL.md`](skills/swarmspace/SKILL.md) guides the host agent to split work into low-overlap tasks, check them with `swarm_plan`, and choose a profile.

To rebuild the app after editing `app/src/`: `cd app && npm ci && npm run build`.

## Task mail in local CLI runs

Use **Run activity** in Swarm Blocks or `swarm viz <run-dir> --serve`
to see the current bottleneck, task phases, wait causes and next step.
Expand an agent for timing. A quiet runner has no recent event. Its
provider delay is unknown unless the runner reports it. Check the final
verdict even when all tasks have landed. Saved `blocks.html` and
`progress.json` separate elapsed time from concurrent runner time.

Collaboration defaults to `off`. Use `--collaboration messages` with local `swarm run` or ordinary
`swarm goal --execute`. Workers list tasks with `sh .swarm/agents`, send
questions with `sh .swarm/ask <task> "<question>"`, and read mail with
`sh .swarm/inbox`. Use `sh .swarm/reply <message-id> "<answer>"` to answer
and `sh .swarm/ack <message-id>` to acknowledge receipt. Both take the
numeric inbox ID. Each question includes its own reply example. Ask returns
without waiting for the other task to start. `swarm resume <run-dir>`
restores the task mail journal, acknowledgements and original deadlines.

Use `sh .swarm/contract propose <name> <schema.json>` to share a schema
with its consumers and `sh .swarm/contract show <name>` to inspect the
current revision. Consumers can `accept <name> <revision>` or
`reject <name> <revision> "<reason>"` through the same helper. Decisions
carry across resume, and unresolved agreements require review before
automatic publication. Trusted checks still verify the code.

Custom local runner adapters can opt into live message IDs through
`SWARM_MAIL_FD`. See the
[adapter protocol](../../docs/design/0002-agent-communication.md#live-runner-mail-protocol).
Restart, rescue and repair attempts keep their task IDs.
Use `--collaboration adaptive` to let local workers request validated
plan changes with `sh .swarm/propose <proposal.json>`. The run records
the action, revision and reason, and withholds automatic publication
while required work is unresolved. Select a reviewer explicitly with
`--plan-reviewer <executable>` to enable bounded review of unresolved
scope. Adaptive reserves two new task slots when unspecified. An explicit
`--max-spawn 0` still permits existing prerequisites. Adaptive rejects
explicit `--land`. See the
[operator guide](../../docs/agent-communication.md) for the local pilot,
proposal schema, review limits and rollback.

Scripted coordinators embedding the queue library can apply evaluated
plan changes through `RunContext::with_plan_coordinator`. MCP exposes
collaboration status and message metadata. `swarm_goal` prepares tasks, and
`swarm_start` reads repository settings through the local run. Neither
tool has per-call collaboration or reviewer parameters. Real runner
permissions and live notifications under normal sandboxes still need
smoke tests.

In messages or adaptive mode, workers can ask up to 16 other tasks with `sh .swarm/broadcast "<question>"`. Each recipient gets a separate message ID.

## Live worker comparison

The [local benchmark dashboard](../../bench/protocols/README.md#live-worker-comparison)
shows worker activity, test outcomes and per-round usage. The model trials
use a syntax gate to measure raw submissions. For unattended changes, use
a project suite and independent task acceptance checks.
The worker can run `sh .swarm/accept` in its checkout with access to the
check's runtime. The queue checks independently and reports recognized
failure details to the agent on resume.

Use the CLI to group compatible Markdown tasks with
`swarm plan . tasks/*.md --group-checked ../groups --json`. Review the
mapping and submit the generated files together. The planner weighs task
and check length, groups edits to the same file and balances independent
groups. It can pair two complete file groups of up to eight units total
when the prerequisite has only one consumer and that consumer has no
other prerequisite group. Keep tasks separate if you need an integration
gate between them. Checked workers share a symbol index and receive up to 8 KiB of
quoted source context from their own checkout. A group must pass every
member's acceptance check. Keep trusted checks outside the workspace and
run `swarm verify . main..review --independent ../checks/one.md --json`
after integration. Repeat `--independent` for more checks. Each must fail
on the base and pass on the candidate. Set `--gate-wrapper` for isolation.


## MCP request reference

Keep each request within 1 MiB before the newline. The server replies with
`-32600` for oversized frames. Use a review branch by default. Pair automatic
merging with an independent `final_check`. Use `sandbox: "on"` to require
native isolation. A custom gate wrapper replaces native gate isolation.

**`swarm_goal` inputs**

`repo`, `goal`, `max_tasks`, `out_dir`, `runner`, `model`, `auto_route`,
`contract_first`.

**`swarm_start` inputs**

`repo`, `tasks`, `max_cost_usd`, `affected_tests`, `gate_cache`,
`gate_cache_dir`, `sync_trunk`, `fast_test`, `publish_policy`, `protect`,
`protect_mode`, `gate_wrapper`, `union_mode`, `ssi_mode`, `mutation_gate`,
`mutation_budget`, `mutation_min_kill`, `mutation_timeout_s`,
`interaction_guard`, `sandbox`, `sidecars`, `eager_workers`,
`reuse_landed_baseline`, `restore_failed_edits`, `max_builds`,
`max_train_size`, `disk_floor_gb`, `train`, `exclusive_gate`, `use_slots`,
`use_broker`, `use_governor`, `no_slots`, `no_broker`, `no_governor`,
`run_dir`, `test_cmd`, `profile`, `branch`, `model`, `runner`, `auto_merge`,
`final_check`, `post_merge`, `prune_workspaces`, `jobs`, `timeout`,
`test_timeout`.

### Experimental issue audit, repair, and backlog triage

The CLI supports `swarm fix --audit`, `--replay`, `--repair`, and `--issues`
for investigating committed Python/Rust excerpts (including Rust `src/lib.rs`
public exports), reviewing failure/control pairs, connecting approved
reproducers to bounded `swarm improve` repairs on a local review branch, and
triaging local issue backlogs. There is no MCP endpoint yet. See the
[audit guide](../../docs/reproducer.md).
