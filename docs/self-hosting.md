# Self-hosting

Swarmspace is developed with Swarmspace. `scripts/self-host.sh` takes the task
files in `selfhost/backlog/`, runs them as one `swarm run` on this repository,
gates the work with the commands in `swarm.toml`, and merges the result into
local `main` when every task lands and the independent behavioral check
passes. Nothing is pushed.

For unknown CLI issues, use [live discovery](discovery.md). Both
`sh scripts/discover-self.sh --audit` and `--execute` spend model credits.
Only the latter dispatches repairs.

For multi-cycle investigations across the repository, see
[repository discovery](repository-discovery.md). It runs worker-written
source probes in sandboxed gates and carries verified changes forward
in a private mirror. Review and merge the result separately.

Run `sh scripts/improve-self.sh` to audit the CLI without a model.
For a campaign driven by failing behavior checks, see
[Run an improvement campaign](improvement.md#try-it-on-swarmspace).
It leaves a review branch and can run from a feature branch.

## Commands

Preview the run without starting workers:

```sh
sh scripts/self-host.sh --plan
```

Run it (default Claude Code workers, or set `SWARM_SELFHOST_RUNNER=codex`
with optional `CODEX_BIN` for Codex workers):

```sh
sh scripts/self-host.sh
SWARM_SELFHOST_RUNNER=codex sh scripts/self-host.sh
```

With persistent slots and a known green baseline, workers can start while
the baseline is running. For example, to run four independent Codex tasks
with sandboxed gates and per-task effort, use

```sh
SWARM_SELFHOST_RUNNER=codex SWARM_SELFHOST_SANDBOX=1 \
  SWARM_SELFHOST_FLAGS=--eager-workers sh scripts/self-host.sh
```

The queue waits for the baseline to pass before processing submissions.
Overlapping this work can put more finished tasks in the first train.
If the baseline fails, workers stop and nothing is published. Any model
time already spent is lost. Keep the default when the baseline is uncertain.
The cost cap only works when the runner reports dollar costs.

Retry a run that did not fully land, and archive what did:

```sh
sh scripts/self-host.sh --resume <run-dir>
```

Watch a run in the browser:

```sh
swarm viz <run-dir> --serve
```

The script prints the run directory and the `swarm viz` command when it starts.

On success, the script merges the run into local `main`, moves the task files
it ran from `selfhost/backlog/` to `selfhost/landed/` with `git mv`, and makes
one commit for the move. It does not push. If you pass task files from
elsewhere, they are not moved.

## Before a run

The checkout must be on `main` with no uncommitted changes. Task files must be
committed too; the script refuses a dirty checkout. The script stops with an
error if the checkout is on another branch or a detached HEAD.

The script runs the installed `swarm` (on `PATH`, or the path in `SWARM_BIN`),
not the binary built from this working tree. Its own comment says why: the
installed release is used on purpose, so a broken working tree cannot break the
tool that fixes it.

In every mode the script first prints which commit the installed `swarm` was
built from and how many commits behind `HEAD` that is, for example
`self-host: swarm was built from 5675b13d7658, 6 commit(s) behind HEAD.` It
does not stop the run: an older binary is allowed. A binary that does not name
its commit gets a line saying the script could not tell.

After you change the source and want the installed `swarm` to match, reinstall
it from the current checkout:

```sh
sh scripts/install.sh --from-source
```

**Disk space.** A run keeps its own build output: each worker slot and the gate
slot hold a little over 1 GiB each on this repository, according to
`swarm slots status`. Before a real run starts, the script measures the free
space on the filesystem that holds the run root and stops if it is below
`SWARM_SELFHOST_MIN_FREE_GB` (default 20 GiB). The project's tests themselves
need the default 8 GiB floor to be free while they run, so a run on a disk that
is nearly full fails its gates. Free space with `swarm slots prune --all`, or
remove old run directories under the run root. `--plan` does not check.

## Writing a task file

A task file is Markdown with YAML frontmatter, one file per task. The frontmatter
keys that exist are `name`, `depends_on`, `model`, `effort`, `runner`, `budget_usd`,
`accept`, `accept_first` and `allow_test_changes` (see "Task frontmatter" in
[README.md](../README.md)). Every task file in `selfhost/backlog/` has `name`
and `accept`. The body is the prompt the worker receives.

Make each task one change that can land on its own. Name it after the behaviour
it adds, such as `broker-tests-ignore-ambient-lease`, not after a phase or a
ticket. In the body, name the files and functions involved, say which tests to
add, and say which documentation to update. Tell the worker not to run the whole
test suite, because the merge queue runs it. The task files follow this shape;
[`selfhost/landed/broker-tests-ignore-ambient-lease.md`](../selfhost/landed/broker-tests-ignore-ambient-lease.md)
is a complete example.

Every task has an `accept:` command: one shell line that the queue runs in the
integration checkout after the test gate passes. The task lands only if it exits
0. Add `accept_first: true` for a cheap, repeatable command. The coordinator
then also checks the candidate in a disposable checkout before running the
project gate. A failing check skips that gate even if the worker never ran
`sh .swarm/accept`. Keep checks independent of artifacts from the full suite.

For Rust tasks, name every new regression test in the prompt and in the
one-line check. For example, a task adding a new queue unit test might use

```yaml
accept_first: true
accept: sh scripts/accept-rust-test.sh swarm-queue lib run::tests::new_behavior
```

Replace `lib` with the integration test target for an integration test. List
additional test names separated by spaces. The helper requires Cargo to
succeed and each exact name to report `ok`. A missing or ignored test fails
even if all existing tests pass. Confirm the check fails on the starting
commit. Use `sh .swarm/accept` in the worker checkout for local feedback.
Early checks see `SWARM_ACCEPT_PREFLIGHT=1`.

A documentation task is usually checked by searching the text for the
sentences it must contain, as the `self-hosting-guide` task does with `grep`.

Two things rejected sound work in the third batch, and a task file can avoid
both:

- Do not ask a worker to rename or delete a test. `swarm.toml` sets
  `[protect] mode = "identity"`, which rejects a change when a test that
  passed on the baseline is missing afterwards. Ask for the test's body to
  change under its existing name. For an intentional rename, preapprove
  the exact old ID in that task's frontmatter, for example
  `allow_test_changes: [suite::old_case]`. The train tests that task alone.
  Review a rejection with `swarm next . --run <run-dir>`.
- Tell the worker to run `cargo fmt --all` as the last command before
  `sh .swarm/accept`, after its final edit. Both the early worker check
  and the full gate start with `cargo fmt --all --check`.

## Checking a change locally

Run `sh scripts/verify.sh` for plugin consistency, offline Python tests and
the Rust checks. The self-hosting gate itself uses `swarm.toml`.
For exact acceptance checks, `scripts/accept-rust-test.sh` accepts the
original integration file stem and test name even when the file now runs
inside a grouped Cargo target.

## What the run does

The script calls `swarm run` with these options. The descriptions below follow the
flag help in `crates/swarm-cli/src/main.rs`, except where the script comment says otherwise.

- `--train --max-train-size 4`: ready submissions wait and land together behind
  one gate run, at most four per train. When a task fails acceptance, the
  queue first tries the other submissions together, then checks the failed
  task again on the resulting tip. This keeps passing submissions together
  even when the failure output names an unrelated file.
- With `--repair`, the queue can recall an exited worker once after isolating
  its failing submission, including a submission that skipped `.swarm/land`.
  The repair faces the full gate again. A protected test rejection, a
  missing command or a live landing request gets no automatic repair.
- `--union=append-only`: a textual conflict is resolved by keeping both sides
  only when they are pure appends.
- `--warm-workers`: worker checkouts are seeded from a copy-on-write checkpoint of
  the verified tree and its build artifacts.
- `--gate-cache` reuses matching gate results, including during train isolation.
  Changes to the command, toolchain, configured environment, sandbox or
  sidecar inputs invalidate the v4 key. Task acceptance still runs.
- `--jobs $SWARM_SELFHOST_JOBS`: at most this many workers run at once.
- `--timeout 2400`: a worker's runner is killed after 2400 seconds.
- `--max-cost-usd $SWARM_SELFHOST_COST`: the run stops when the cost reported by
  the runners reaches this amount.
- `--auto-merge` requires a separate `--final-check`. Both runners and
  `--resume` use the source checkout's [behavioral check](../scripts/check-self-host.sh).
  It builds the proposed CLI in a fresh directory and runs it against a
  temporary repository with a stand-in for Codex. It verifies that unrelated
  Codex settings preserve the planned effort and that an unrelated repair
  gets the correct acceptance diagnostic without the original task's test
  names. Scripted adaptive workers also exchange a targeted field question
  and reply, then add a decoder prerequisite and resume the frontend. The
  check runs the combined branch's frontend and independently verifies the
  two-job and one-spawn bounds. These fixtures make no model calls.
  A run uses the probe from the source checkout. Probe changes in the
  candidate take effect only in subsequent runs once they reach the source
  checkout. Keep the source checkout trusted throughout the run.

  To exercise just the collaboration fixture against a built CLI, run
  `sh scripts/check-self-host.sh --collaboration-probe /absolute/path/to/swarm`.
  The [operator guide](agent-communication.md) covers local use and rollout evidence.
- A failed behavioral check leaves `main` and the backlog untouched. Review
  `final-check.log` and the integration branch. When all tasks already landed,
  a resume has no pending worker to fix the result. Correct the issue on a
  review branch and verify again before merging.
- `$SWARM_SELFHOST_FLAGS`: extra options split on spaces, placed before the task
  files. The script's example is `--no-broker`, which turns off routing of heavy
  builds through the build broker.

The worker command follows `--`. With `SWARM_SELFHOST_RUNNER=codex`, the script
runs Codex in a writable workspace sandbox with access to the warm slots.
By default the queue selects the reasoning effort for each task using
`swarm plan`. Set `SWARM_SELFHOST_EFFORT=high` to request a fixed default,
or set `effort:` in a task file to override it for one task.

The default runner uses Claude Code in print mode with
`--model` and `--effort` from the environment, `--max-budget-usd 1.5` per
worker, `--permission-mode acceptEdits`, `--strict-mcp-config`,
`--output-format json`, and an allowlist: `Read Edit Write Glob Grep` and the
Bash commands `cargo`, `sh .swarm/*`, `sh scripts/*`, `sh -n`, `git`, `grep`,
`ls` and `mktemp`.

Some settings come from `swarm.toml` rather than the script. `[gate] full_cmd`
is the test gate. `[gate] timeout_s` (472 in this file) is its time limit, `[gate] check_cmd` is the
format and compile check that `.swarm/land` runs first, and `[gate] flake_retries`
reruns red tests. `[profile] landing_mode = "train"` matches the `--train` flag.
Set `SWARM_SELFHOST_SANDBOX=1` to sandbox gates as well as the Codex workers.

## After a run

A run exits 0 only if every task landed and main moved. Review what landed:

```sh
git log --stat -N
```

`N` is the number of task files plus one for the archive commit. Then run the
three checks from the "Verify" section of [AGENTS.md](../AGENTS.md):

```sh
cargo fmt --all --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked --all
```

Fix by hand anything the gate could not see, such as a documentation claim the
accept command did not cover.

When the run exits nonzero, the script prints the commands for the next step.
`swarm next . --run <run-dir>` shows why tasks did not land. The script moves task
files only on success, so after a failed run they are still in `selfhost/backlog/`.

Use `sh scripts/self-host.sh --resume <run-dir>` from a clean `main`.
Give it the directory of the failed attempt. The script checks that the run
belongs to this checkout, repeats the mandatory behavioral check, and confirms the
retry's published commit is on `main` before archiving any tasks. If the
retry also fails, inspect `<run-dir>-resume` and use that directory for
the next retry. A baseline failure has no work to resume. Fix the cause
and start a fresh run.

The `# merged` line prints the rollback ref. By default `swarm rollback`
refuses to discard later commits, including the script's archive commit.
Review the history before considering `--discard-later-commits`, which
discards **all** commits after the merge along with the merge itself.

## Limits

- The runner is not sandboxed beyond its tool allowlist and `acceptEdits`
  permission mode. A worker can still change any file the process can write.
- The gate runs worker-written test code with your permissions unless a gate
  wrapper is set (`--gate-wrapper` or `[gate] wrapper`). The committed
  `swarm.toml` sets none. Configure one if worker-written tests should not run
  with your permissions.
- Do not run a second test suite on the machine while a run is in progress.
  Integration tests spawn the real `swarm` binary and real Git, and some have
  wall-clock bounds, as [AGENTS.md](../AGENTS.md) explains.
- The script assumes the `claude` executable exists at `CLAUDE_BIN` or
  `$HOME/.claude/local/claude`, and it fails before starting if it does not.
- The script refuses a real run when the run root has less free space than
  `SWARM_SELFHOST_MIN_FREE_GB` (default 20 GiB). It does not check space while
  the run goes on, so a run that is started with room to spare can still fill
  the disk. See "Disk space" under "Before a run".
- `SWARM_SELFHOST_SANDBOX=1` passes the reviewed `scripts/gate-sandbox.sh` as the
  gate wrapper. It is off by default. On macOS it has gated several [self-host runs](status.md). It has not gated a run on Linux.

Environment variables the script reads:

| Variable | Default | Meaning |
| --- | --- | --- |
| `SWARM_BIN` | `swarm` on `PATH` | The `swarm` executable used for `--plan` and the run |
| `SWARM_SELFHOST_RUNS` | `${SWARM_HOME:-$HOME/.swarm}/selfhost` | Where run directories are created |
| `SWARM_SELFHOST_JOBS` | `4` | Workers running at once (`--jobs`) |
| `SWARM_SELFHOST_RUNNER` | `claude` | Select `claude` or `codex` |
| `CODEX_BIN` | `CODEX_APP_RUNTIME_CLI_PATH` or `codex` | Codex executable |
| `SWARM_SELFHOST_MODEL` | `haiku` for Claude, CLI default for Codex | Worker model |
| `SWARM_SELFHOST_EFFORT` | `medium` for Claude, per-task plan for Codex | Default worker reasoning effort. An explicit Codex value is passed as a single TOML setting. |
| `SWARM_SELFHOST_COST` | `14` | Cost cap for the whole run, in USD (`--max-cost-usd`) |
| `CLAUDE_BIN` | `$HOME/.claude/local/claude` | Claude Code executable for workers |
| `SWARM_SELFHOST_FLAGS` | empty | Extra `swarm run` options, split on spaces |
| `SWARM_SELFHOST_MIN_FREE_GB` | `20` | Refuse a real run unless this many GiB are free under the run root; not checked by `--plan` |
| `SWARM_SELFHOST_SANDBOX` | `0` | `1` adds `--gate-wrapper` for `scripts/gate-sandbox.sh`; the checkout path must have no quote or space |

Related: [CONTRIBUTING.md](../CONTRIBUTING.md) describes the checks and how
changes are made by hand.
