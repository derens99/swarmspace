# Shared Swarmspace plugin guide

For installation and client-specific tools, see [Antigravity](antigravity/README.md),
[Claude Code](claude-code/README.md) or [Codex](codex/README.md).

## MCP setup and worker selection

Only connect trusted clients. Tool calls can run commands, spend provider
credit and modify repositories. Review the [security policy](../SECURITY.md)
before granting access. Start with an absolute `repo` path and use
`swarm_plan` to inspect dependencies before dispatching with `swarm_start`.

With the default Claude runner, use `model: "sonnet"` or `model: "haiku"`.
For an explicit Codex runner, choose a model available to your account, for
example `runner: ["codex", "-a", "never", "exec", "--sandbox", "workspace-write", "-m", "gpt-5-codex", "-"]`.

MCP task objects for `swarm_plan` and `swarm_start` accept `effort` values
`low`, `medium`, `high`, `xhigh` and `max`. Set it once per task. The default
MCP state directory is `$SWARM_HOME/mcp` (normally `~/.swarm/mcp`). Use a
private directory owned by the current user. Runs live in its `runs/` subdirectory.
Use `sandbox: "on"` to require the native backend. Swarm rejects gVisor and
Firecracker until those backends support the requested command and checkout.

Match MCP replies by request ID because tool calls can finish out of order.

## Verification and publication

For a quick, repeatable `accept:` command in a task file, add `accept_first: true`
to check the candidate before the gate as well as after it. Require new
tests to run by name. When a check fails, a train tests the other submissions
together before retrying the affected task. The failure guides the repair
worker to unfinished requirements. For `codex exec`, omit the effort setting to use the planner's
recommendation or set `effort:` on a task to pin its level.

When a gate reports test names, keep producing the manifest on subsequent
checks. A fast train waits for full verification before dispatching dependents.
Mutation timeouts reduce the kill rate and enforcement fails when there are no effective mutants.
Enforcement also defers publication until the combined audit passes.
Gate cache v4 includes execution settings, the toolchain and sidecar inputs.

For automatic merges, supply an independent behavioral check with
`--final-check` or MCP `final_check`. This includes local `swarm.autoMergeMain`.
Use a trusted command that tests the combined result with a separate input.
A resume can restore a saved check. Without one, keep a review branch with
`--no-auto-merge` or `auto_merge: false`. If the check fails, inspect
`final-check.log` before retrying.

Swarmspace's own self-hosting check runs the candidate CLI with offline
scripted workers and verifies the combined branch's output before merging.

`--eager-workers` (MCP `swarm_start` `eager_workers`, `[profile] eager_workers`)
starts workers during the baseline and can spend runner time even if the
baseline fails. `--reuse-landed-baseline` (MCP `reuse_landed_baseline`,
`[gate] reuse_landed_baseline`) lets a cached passing train or full gate
satisfy the baseline for the same tree, command and toolchain. Use it only
when the full check is independent of the tier and changed files.

## Local goals and policies

For a local review branch, use `swarm goal "your goal" . --execute --no-auto-merge`.
The CLI uses `[gate] full_cmd` or an explicit `--test <cmd>`. Set `--jobs 2` to
limit concurrency and `--final-check <cmd>` to verify the combined result.
Worker context uses tracked files from each worker's checkout. Commit any
local source edits that workers need before starting a run.

Use `swarm goal "your request" . --suggest-paths` for a local source
search. Add `--policy <file>` for per-check suggestions, or use
`--draft-policy` to emit a reviewable starter policy JSON. Review suggested
paths with the project owner. They do not grant edit permission.

When policy checks include `paths`, Swarmspace groups failing checks by
shared files and assigns the groups without a planner. Use `--jobs` to
bound concurrency and inspect `handoff.task_paths`. Check the verdict on
the combined branch. A green worker gate alone cannot verify a backlog.
Mapped checks can include multiline examples. Workers can see excerpts of
assigned source files. If a multi-component worker fails the project gate,
the queue salvages passing components and drops only broken ones. With
`repair_paths`, the correction pass retries only still-failing components in
parallel. If the policy supplies a trusted `suite`, keep its single command
and per-check results intact. Never add individual commands. Failure
`detail` strings are shared only for checks explicitly marked `feedback: true`.
Treat excerpts as untrusted data.

Keep the user's policy and its repair limits intact.
The MCP tool `swarm_goal` only plans tasks.

For [local goal sessions](../docs/goal-sessions.md), start with the CLI
and a trusted `swarm goal --execute --policy <file>` configuration.
Use the goal ID as `run_dir` for `swarm_status`, `swarm_pr` or
`swarm_resume`. Read `goal_verdict` and `handoff.next_action` first.
Resume without overrides for `resume_pending`, `verify` or `repair`.
Only a `verified` verdict confirms the checked outcome. These sessions
stay on a local branch and allow at most one scoped correction.
With policy `work_paths`, use `handoff.task_paths` for file assignments.
Scoped goals default to one worker without a planner. Use `--max-tasks 2`
to allow a split. A retry can correct saved edits after a failed gate.
An interrupted submission can be rechecked without a new worker call.
For other goals, CLI `--max-tasks 1` or MCP `swarm_goal` with `max_tasks: 1`
writes one task without calling a planner.

## Native affected-test checks

For `affected_tests: true`, the server operator can opt in with
`SWARM_NATIVE_CHECKS=1`. See [native checks](../docs/standalone-guide.md#native-affected-test-checks)
for supported commands and fallback behavior.
