# Finish a goal across local sessions

Give the agent a goal and a set of examples the project can check. It can plan,
run workers in parallel, test the combined result, and make one
authorized correction. A second agent on the same machine can continue with
the goal ID. The result stays on one local review branch.

## Authorize the checks

Use a trusted runner, checkout and state directory. Review the test command,
the gate wrapper and every policy command before starting. These commands
execute code from the candidate. Private checkouts isolate Git state. For OS
isolation, configure a trusted absolute `[gate] wrapper` and sandbox the
runner separately. Keep the policy and `SWARM_HOME` outside the checkout
and away from workers. The private session record contains the objective,
runner arguments and test command. Keep secrets out of them.

For example, save this as `$HOME/.config/swarm/export.json`. Replace the
repository path with the absolute root of your checkout. This example
assumes a project with a tracked `README.md`, a `make test` target and an
existing text export.

```json
{
  "repository": "/absolute/path/to/project",
  "timeout_s": 1200,
  "checks": [
    {
      "name": "csv-header",
      "example": "The first line of export.csv must be date,total",
      "command": "test -s export.csv && head -n 1 export.csv | grep -qx 'date,total'",
      "preserve": false
    },
    {
      "name": "documented",
      "command": "grep -Fq export.csv README.md",
      "preserve": false
    },
    {
      "name": "existing-text-export",
      "command": "test -s export.txt",
      "preserve": true
    }
  ],
  "work_paths": ["export.csv", "README.md"],
  "repair_paths": ["export.csv", "README.md"]
}
```

Every example needs an executable check supplied by the project. Use a unique
name and include the optional `example` to tell the planner and repair worker
what the input and expected output mean. Only the policy can supply goal check
commands. The planner can describe examples and dependencies. Its task text
cannot add acceptance commands, choose a different runner or waive protected
tests. The default verdict covers only the checks the project supplied. Add a check
for every material requirement before relying on it.

A check exits **0** for a pass, **1** for a demonstrated mismatch and any
other code for an error. Wrap tools with different exit conventions so that
a missing tool, bad invocation or broken fixture cannot trigger a repair.
By default, each check gets its own fresh checkout at the recorded commit. It must leave
tracked files and HEAD intact. Keep important test oracles outside the files
the agent can change.

At least one check must have `preserve` set to false. Every preservation
check must already pass at the starting commit. If all checks already pass,
Swarmspace verifies the baseline through the queue and calls no model.

## Preview source paths

To prepare an assignment, run a local search before authorizing edits.

```sh
swarm goal "Fix CSV quoting in write_header" . --suggest-paths
swarm goal "Support CSV export" . --suggest-paths --policy /absolute/path/to/policy.json --json
swarm goal "Tasks:\n- Fix CSV quoting\n- Cap billing discount" . --draft-policy
```

Use `--draft-policy` (read-only, no model calls, accepts only optional `--json`)
to generate a starter external policy JSON populated with `repository`,
`work_paths`, `repair_paths`, and per-item starter `checks` (each marked with
a placeholder `command` for you to replace before saving outside the checkout).

With a policy, the preview ranks files for each check using its name and
example. Checks without examples use the goal text. If the policy already
has `work_paths`, the search stays within that list. Without a policy,
the preview uses the goal text alone. The command reads tracked working
files, including local edits. It makes no model calls, runs no checks and
leaves the policy untouched. The only other accepted options are `--json`
and `--policy`.

Each result contains up to three paths. Search uses word frequencies (BM25)
and gives extra weight to matching definitions and file paths. A match
can be a caller, test or type stub. New files and requirements spanning
several modules often need manual input. Review the results and put the
exact intended files in `work_paths` and each check's `paths` before
execution. The preview never grants access or changes worker assignments.

Search considers up to 4,096 tracked source files, 512 KiB each and 64 MiB
in total. It skips unreadable, binary, non-UTF-8 and oversized sources.
The output reports how many candidate sources were searched and skipped.

## Verify a project suite

If the project already runs several acceptance tests in one process, set
the optional top-level `suite` command. It runs once in a fresh detached
checkout for each verification, including the baseline and the combined
branch. The ordinary project gate still runs separately. Omit `suite` to
keep a fresh checkout per check.

```json
{
  "repository": "/absolute/path/to/project",
  "work_paths": ["src/export.rs", "docs/export.md"],
  "suite": "sh /absolute/path/to/trusted/report.sh",
  "checks": [
    {"name":"csv", "paths":["src/export.rs"], "preserve":false,
     "example":"Have write_header emit the CSV header.\nExpected first line is date,total"},
    {"name":"guide", "paths":["docs/export.md"], "preserve":false,
     "example":"Document date and total in the guide"},
    {"name":"compatibility", "preserve":true}
  ]
}
```

The trusted reporter writes **one JSON object per line** to stdout, in
any order, using exactly the declared names. For example, a baseline with
one missing behavior would print these lines and exit 1.

```jsonl
{"id":"guide","outcome":"pass"}
{"id":"csv","outcome":"fail"}
{"id":"compatibility","outcome":"pass"}
```

- Use `id` and `outcome` (`pass` or `fail`), plus an optional string `detail`
  (at most 4 KiB, without NUL bytes) on `fail` lines only. `detail` is shared
  with a repair worker only when that check explicitly sets `"feedback": true`.
  Exit 0 when every result passes, 1 for any demonstrated mismatch and 2 or
  higher for infrastructure errors. Missing, duplicate, unknown or malformed
  results, `detail` on a `pass` line, more than 1 MiB of stdout, timeouts and
  inconsistent exits invalidate the entire report. No work is assigned from an
  invalid baseline.
- Use a trusted adapter outside the checkout. Redirect test output to
  stderr so candidate code cannot accidentally emit result records.
  Keep diagnostics in `goal-suite.log`. Individual `command` fields are not
  allowed in this mode.
- The gate wrapper and timeout apply to the entire suite. Tests within
  it share a checkout. Use independent commands for tests that can
  contaminate each other. Keep the test definitions and adapter under
  trusted control. A pinned policy cannot freeze external scripts or
  prevent a dishonest reporter from returning a false pass.

## Schedule a backlog

Use this when several requirements can pass independently. Add `paths` to
each required check in a policy with `work_paths`. For example, map the
export check above to `["export.csv"]` and the documentation check to
`["README.md"]`. Put the shared objective in the goal text. Include each
issue and its public example in the corresponding check.

```json
{
  "name": "documented",
  "paths": ["README.md"],
  "example": "Explain the export.csv format in the README",
  "command": "grep -Fq export.csv README.md",
  "preserve": false
}
```

- Any mapping activates this mode. Every non-preservation check then needs a
  nonempty list of distinct exact paths from `work_paths`. An unmapped
  preservation check applies across the project. Group dependent changes by
  listing all files they need together. The coordinator trusts these
  declarations and cannot infer an omitted dependency.
- Mapped `example` strings can include line breaks encoded as `\n`. The
  worker gets the shared goal and the checks for its assignment. The
  initial coding prompt can include up to 12 KiB of source excerpts from
  assigned files. Swarmspace looks for definitions named in the task,
  then falls back to a list of signatures when it finds no match.
  Excerpts can be incomplete. Inspect the checkout for additional context.
  Map only files safe to include in the model prompt.
- The initial assignment includes only files named by failing checks.
  Checks sharing an active file stay together, including indirect overlap.
  A passing check can connect active files without adding work of its own.
  The coordinator balances groups using file count, failing check count
  and example length. A long example can overstate difficulty.
- By default, `--jobs` bounds the assignment count and allows more than two workers
  with this policy. `--max-tasks` can lower the limit. Set either to 1 for
  one assignment. The map replaces planning and automatic file inference.
  It cannot be combined with `--contract-first`.
- Inspect `handoff.task_paths` to see the assignment. A resume validates
  it against the saved baseline and pinned policy. When a worker owns multiple
  independent connected components and its combined patch fails the project
  gate, the queue isolates each modified component, lands passing components,
  and drops only broken ones with their focused gate log. Every required and
  preservation check still runs on the final candidate. When `repair_paths` is
  set, the authorized correction partitions only the still-failing components
  across up to `--jobs` parallel repair workers (receiving per-check `feedback`
  and any dropped-component gate diagnostics), keeping already-passing
  components untouched. Omit `repair_paths` for a single pass with no automatic
  correction.

## Repair feedback

To share diagnostic output from a specific policy check, add
`"feedback": true` to that check. This is off by default. Only enable it
for logs safe to send to the configured model. Failed check excerpts are
passed as untrusted data to the authorized repair. Check commands and passing
logs are excluded. Oversized logs (over 64 KiB), binary data and symlinks
are skipped. Each feedback block is bounded to 2,000 bytes.

Scoped task retries already receive gate diagnostics. The retry now keeps
a source line and compiler guidance together when available. If a failed
retry repeats the same diagnostic, the final correction is told to change
strategy. A compiler signature includes the first error and source basename,
line and column, ignoring temporary build directories. These hints cannot
grant more attempts or change the allowed files.

## Give workers separate files

For a goal with known file boundaries, put the exact repository-relative
files in `work_paths`. This optional list must be nonempty, with distinct
ordinary files or new file names. Globs, symlinks and directory entries
are rejected. Every authorized `repair_paths` entry must also appear
in `work_paths`. Omit `repair_paths` to disable correction.

- By default one worker gets the goal and examples directly, even with
  multiple files. This skips the planner. `--jobs` limits concurrency only.
- With multiple files, use `--max-tasks 2` to allow a planner call.
  The planner receives the permitted file list and goal. Both workers
  receive the original goal, examples and their assignment. A split requires two
  independent tasks with separate `Target files:` lists covering every
  authorized file exactly once. A dependency, overlap or ambiguous file
  list sends the original goal to one worker.
- Read `handoff.task_paths` in task order. Each scoped runner receives its
  file list as a JSON array in `SWARM_WORK_PATHS`. A custom sandbox can use
  it to narrow its writes. The queue enforces what can land. It cannot stop
  a runner from touching other files in its private checkout.
- The queue rejects the entire patch before testing if a tracked change
  falls outside the goal, deletes a file or changes its mode. If a worker
  also edits a sibling's file, the queue reports and excludes that edit
  before merging. A patch consisting entirely of sibling edits is rejected.
  The remaining changes still have to pass the full gate and protection.

Without `work_paths`, planning defaults to six tasks at most. Set
`--max-tasks 1` to skip the planner and keep the whole goal together.
The repair allowlist alone never grants or restricts the initial work.

## Start and inspect

```sh
swarm goal 'Add CSV export and document it' . --execute \
  --policy "$HOME/.config/swarm/export.json" --test 'make test' --max-tasks 2 --jobs 2 --json
```

The command prints the goal ID on stderr and a JSON handoff on stdout after
execution. Omit `--test` to use `[gate] full_cmd`. The goal uses full gates,
a default limit of two concurrent workers and the configured protection mode
(default `identity`). `--max-tasks` limits the size of the plan. An optional
`--out-dir` names a new directory for a copy of the task files. The session
keeps its own snapshots. Use an absolute path for a custom runner script.

This mode always keeps the review branch local. It rejects `--auto-merge`,
`--open-pr`, `--profile` and `--final-check`. Local merge preferences do not
apply. Without `--policy`, existing goal, queue and resume behavior still
applies.

Use the returned ID in place of the example below. Both inspection commands
are read-only. The report includes each named check on the candidate.

```sh
id=goal-1234567890-12345
swarm inspect . --run "$id" --json
swarm next . --run "$id"
swarm pr "$id"
```

## Continue from another process

In the same `SWARM_HOME`, give the ID as `run_dir` to MCP `swarm_status`
or read `runs[0].handoff` in the CLI inspection JSON. The handoff includes
the objective, original base, candidate, checks, policy digest, unfinished
tasks, time and attempt limits, evidence path and one next action.

| `next_action` | What to do |
| --- | --- |
| `wait` | Let the active coordinator finish. |
| `resume_pending` | Use `swarm resume "$id"` to retry only unfinished tasks once. |
| `verify` | Use the same resume command to check the saved candidate. |
| `repair` | Resume to make the one correction authorized by the original policy. |
| `review_branch` | Review the diff from `base` to `candidate` and the named evidence. A repeat resume returns the recorded success. Checking out, merging or deleting the branch, or committing to the target, leaves the verdict `verified`; `reason` then says what moved, and a resume refuses. |
| `stop` | Read the reason and check the records. Further dispatch requires a new decision. |

MCP `swarm_resume` accepts the same ID without overrides. It starts a local
process in the background. Poll `swarm_status` for the result. A process ID
only confirms that the process started. MCP `swarm_goal` still plans only.

The deadline covers planning, execution, checks, time between sessions and
correction. It defaults to 1,200 seconds and accepts 1 through 86,400.
A correction starts automatically after all tasks complete if a named check
fails and the policy lists exact `repair_paths`. Omit the paths or use an
empty list to disable it. Only regular file edits and new ordinary files at
those paths are allowed. The correction must pass the full gate and all the
same named checks, including the ones that passed before. A second failure
ends the attempt. The preceding commit stays in Git history for comparison.

## Recovery limits

Records live in `$SWARM_HOME/goals/<id>` (default `~/.swarm/goals/<id>`).
The root holds baseline evidence and the pinned session. The `run`, optional
`run-resume` and optional `repair` directories hold queue records and
`goal-checks.json` with a commit, policy digest and check logs. A lock
excludes simultaneous coordinators. Before continuing, the coordinator checks
the checkout, target ref, branch tip, gate configuration and trusted policy.
A branch update succeeds only if the previous tip still matches.

After a graceful stop, preserve the directory and resume the recorded work.
In a scoped session the coordinator saves a packaged submission in the
run's private Git store before it enters the gate. When a pending task
was interrupted, resume checks the saved commit's parent and ownership.
On the same base it can run the normal integration and test gates without
another model call. Missing submissions and changed bases need fresh work.
No partial file writes from a running model are recovered.

For a failed test or merge conflict, a scoped retry gets a short excerpt
from the previous task's log as untrusted data. Keep secrets out of gate
output. After a failed test, the retry worker can correct the saved edits
in a fresh checkout. The saved edits must have the same parent and file
tree as the failed candidate and change only owned files. The coordinator restores up to
8 MiB of file contents in total. Larger submissions, missing checkpoints,
changed bases and conflicts start from the verified tree. Every retry goes
through the normal scope checks and gates.

If a resumed task still fails its gate or conflicts, one correction
can address the missing work only when a named check fails on the verified
branch and the repair list covers every unfinished task's files. Protected
rejections, quarantine, a broken check or a failed correction still stop.

If termination interrupted the final checks, missing evidence can be rebuilt
from a complete queue record. If a hard kill left no reliable publication
or summary, automatic continuation stops. Inspect the branch and saved work
before deciding how to recover. Do not delete attempt markers to force a
retry. Time limits and worker counts do not guarantee a dollar or token cap.
