# Run an improvement campaign

Use `swarm improve` when you can show what a better version does. Give it
a goal in plain language and an external [goal policy](goal-sessions.md#schedule-a-backlog)
with checks in priority order. Swarmspace audits the starting commit, assigns
failing requirements to workers, and runs all checks again on the combined
result after each round. The result stays on a single local review branch
even if `swarm.autoMergeMain` is enabled.

## Try it on Swarmspace

From a trusted Swarmspace checkout, run a model-free audit with one command.

```sh
sh scripts/improve-self.sh
```

Read `failed` in the JSON output. The helper builds the coordinator and
probes from your local Rust sources and tests committed HEAD. It saves a
private copy of the binaries, policy and run records under
`$SWARM_HOME/self-check.*` (default home `~/.swarm`). On Linux use a
location outside `/tmp` so Bubblewrap can read the exported probe.

After reviewing the [checks](../crates/swarm-cli/examples/v1_readiness.rs)
and project gate, use `sh scripts/improve-self.sh --execute` to let Codex
repair failures. This can spend credits. The helper uses two jobs, four
rounds, a one-hour policy and a $2 estimated spend limit. It runs
formatting, Clippy and the CLI unit tests. The full
process suite needs signals and sockets that the outer sandbox can block.
Run `sh scripts/verify.sh` separately on the reviewed changes. Set
`CODEX_BIN` to an absolute executable path to choose a specific Codex CLI.
Every invocation freezes new probes, so review changes to the helper and
probes before rerunning. To reuse the same policy, pass its printed path
directly to `swarm improve`.

## Run the individual steps

From the repository root, build a coordinator and export a copy of the
offline CLI probes to a fresh private directory. The installed version of
`swarm` may predate the command. Use Rust 1.87 and keep enough disk space for
the project tests and the worker checkouts.

```sh
# Linux workers and gates may have their own private /tmp.
work=$(mktemp -d "$HOME/swarm-improve.XXXXXXXX")
export SWARM_HOME="$work/home"
cargo build --locked --bin swarm
cp "${CARGO_TARGET_DIR:-target}/debug/swarm" "$work/swarm"
cargo run --locked -p swarm-cli --example v1_readiness -- "$work/checks"
policy="$work/checks/policy.json"
"$work/swarm" improve . --policy "$policy" --json
```

The audit runs code. Read the [probe source](../crates/swarm-cli/examples/v1_readiness.rs)
and the exported policy first. It builds the CLI from committed source and
uses disposable Git repositories, a scripted worker and no model calls.
It checks that an explicit one-task cap holds, a broken baseline stops
Autopilot, conflicting policy selectors are rejected, and help catches
unexpected input. It also checks the effect of a red project gate on the
backlog and verifies that changing a policy changes the audit fingerprint.
A normal two-task run and valid CLI commands serve as controls.
Keep the exported program and policy unchanged throughout the run.
An all-green result covers these cases only.

To work on failing cases with Codex, use its absolute executable and an
explicit workspace sandbox. The following command can spend model credits.
Run it only after reviewing the allowed files and project gate.

```sh
"$work/swarm" improve . --policy "$policy" --execute --jobs 2 --max-rounds 4 \
  --max-cost-usd 2 --goal "Fix the failing CLI checks. Preserve existing behavior and tests." \
  -- "$(command -v codex)" -a never exec --ephemeral --sandbox workspace-write -
```

This example uses the repository's `[gate] full_cmd`. For a smaller
development gate, pass `--test '<command>'` before `--` and run
`sh scripts/verify.sh` separately on the reviewed result. Avoid simultaneous
runs of the test suite. Keep the state directory until review is complete.

## Choose the boundaries

- Use an absolute external `--policy` bound to the checkout. Set
  `work_paths` to exact editable files and map each non-preservation check
  to its `paths`. Keep trusted tests outside editable paths. A passing
  `preserve: true` check protects existing behavior. A failing one at
  baseline stops the campaign. Both individual commands and a single
  [suite](goal-sessions.md#verify-a-project-suite) are supported.
- Each check exits 0 for success, 1 for a demonstrated mismatch, and
  another code for a broken probe. Errors stop work. Use `example` to
  explain the expected behavior. Workers receive the objective, their
  assigned requirements and file scope. Only the policy supplies commands.
- `--jobs` (default 1, maximum 16) bounds requirements selected per round
  and concurrency. Overlapping files can reduce the worker count.
  `--max-rounds` (default 5, maximum 100) and the policy's `timeout_s`
  (default 1200, maximum 86400) bound the campaign. Only a check fully
  covered by `repair_paths` can be attempted twice. A retry can see a bounded
  diagnostic excerpt only for a check with `feedback: true`. The campaign stops
  when a round makes no progress. It never expands the policy.
- Optional `--max-cost-usd <amount>` passes the remaining budget to each
  round. Unknown spend under a cap stops the campaign. Reported or
  estimated costs can arrive after a worker has spent money. Use provider
  limits for a hard billing ceiling. Without a cap, unknown spend appears
  as `null` in `cost_usd`.
- Use a trusted repository, sandboxed runner and isolated checks. Git
  isolation alone cannot contain a worker or candidate test. Keep secrets
  out of prompts and runner arguments. Use the [project security guidance](../SECURITY.md).

## Review the result

The directory printed on stderr contains `report.json`, baseline
`goal-checks.json`, and per-round logs and evidence in `run/`, `round-2/`,
and so on. The report lists the files assigned and failing checks before
and after each completed round in `history`. On errors inspect `error` and
the affected check names in `errors`. Compare `policy_hash` with the
check evidence before relying on a report. Use `--json` for the final report.
Check the exact commit IDs before reviewing with `git diff <base> <tip>`.
A review branch may contain
partial or regressed work. It is never merged, pushed or installed by
this command.

| Status | Meaning |
| --- | --- |
| `audit` | Checks ran without editing. Read `failed` even on exit 0. |
| `verified` | All supplied checks and the project gate passed at the reported tip. An already-green baseline needs no worker. |
| `limit` | Some findings remain at the round limit. |
| `stalled` | A round made no progress or no authorized work remains. |
| `regressed` | A previously passing check now fails. |
| `incomplete` | An attempt was interrupted or work remains unfinished. |
| `error` | Inspect the diagnostic and logs before starting over. |

Only `verified` returns success in execution mode. After an interruption,
inspect the last saved report, the branch and the per-round logs. A new
invocation audits the current committed HEAD and creates a separate campaign.
There is no background scheduler or automatic restart.
