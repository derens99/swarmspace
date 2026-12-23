# Local autopilot

Automatic merging requires a trusted policy goal check distinct from the
project test. Autopilot runs both on the proposed commit before updating
local main. A blank check, a literal copy of the test or a simple no-op
such as `true` cannot authorize an automatic merge.

The reviewer ranks local observations and discovered issues for `run-clarity`.
You choose the eligible work, exact files, worker and tests. A session
uses one worker at a time. It never calls `swarm goal`, starts a scheduler,
retries, spawns follow-up tasks, pushes, or opens a pull request.

```sh
swarm autopilot .                                 # preview only
swarm autopilot . --execute --no-auto-merge       # stop at a local branch
swarm autopilot . --execute --auto-merge          # one verified change into main
```

Choose one execution mode. A branch-only attempt pauses future sessions
for review. The checkout's `swarm.autoMergeMain` setting still applies to
normal runs. Autopilot always needs its own `--auto-merge` flag.

## Configure once

Keep `policy.json` outside the checkout. Pass `--policy /absolute/path/policy.json`
or use the default location printed by `swarm autopilot .` when unconfigured,
`$SWARM_HOME/autopilot/<checkout-id>/policy.json`. The default home is
`~/.swarm`. Use an absolute checkout path and the absolute path to a
trusted worker. The worker receives the task on standard input.

For example, in a project with `make test` and a generated text report,
adapt these two files in the same local directory. The first file is
`policy.json`.

```json
{
  "repository": "/absolute/path/to/project",
  "goal": "run-clarity",
  "runner": ["/absolute/path/to/local-worker"],
  "test": "make test",
  "tasks": [
    {
      "id": "show-destination",
      "observation": "destination.json",
      "paths": ["src/report.rs"],
      "check": "make report-example >/dev/null || exit 2; grep -q 'Merged into local main' report.txt"
    }
  ]
}
```

The second file, `destination.json`, contains [review evidence](local-review.md).
The `check` in this file describes expected behavior in words. Only the
trusted policy supplies commands.

```json
{
  "goal": "run-clarity",
  "id": "show-destination",
  "impact": "blocker",
  "problem": "Lead the report with the verified local destination",
  "evidence": "A merged run still opens with a deleted branch.",
  "paths": ["src/report.rs"],
  "improvement": "Confirm what reached main without looking up refs.",
  "check": "The merged example names the target and preserves the original branch."
}
```

Add other authorized observations as additional `tasks` entries. The
existing reviewer ranks them, honors feedback and skips verified work.
Repeat `--run <directory>` or add a `runs` array to the policy to include
specific run records. Relative paths in the policy resolve beside it.
Incomplete or inconsistent runs require manual review. An empty list of
eligible work starts no worker.

Use a goal check that exits **1** for the observed problem, **0** for
success and another code for errors. It runs on a detached baseline
before dispatch, then on the candidate and final tree. If it already
passes, the session stops. The project test must also pass on the
starting tree. Keep commands on one line. Do not put secrets in commands
or observations. Run manifests and checkpoints record them locally.

## Choose a worker

Autopilot uses the policy's `runner` by default. Add a `workers` array to
offer other profiles. Each name must be unique and each runner must start
with an absolute executable outside the checkout. For example, add this
field to the policy alongside `runner`, substituting your own worker path.

```json
"workers": [
  {"name":"Documentation worker","runner":["/absolute/path/to/docs-worker"]}
]
```

Open `swarm viz <run-directory> --serve` or the Swarm Blocks MCP app.
Under **Next Autopilot run**, choose **Worker** and **Save**. The selection
applies to the checkout's default policy. It persists in `policy.worker.json`
beside that policy. Changing policy content resets selection to the default.
An active or paused attempt locks the setting. A saved HTML replay is read-only.
A host can request the approved names in `app_poll_run` under
`state.dashboard.autopilot`. The app sends only `run_dir`, `version` and
`worker` to `app_set_worker`. Saving never starts a job.

Ordinary `swarm run` and `swarm_start` retain their own runner settings and
per-task overrides. Autopilot dispatches one worker at a time.

## Discover work

Add optional fields like these to the policy. Keep `"tasks": []` if all
work will come from discovery. Supply actual paths and independent checks.

```json
{
  "recent_runs": 3,
  "discovery": [
    {"kind":"todo","path":"src/report.rs","check":"sh /absolute/path/to/check-report.sh"},
    {"kind":"mcp-docs","path":"plugins/claude-code/README.md","check":"sh /absolute/path/to/check-guide.sh"},
    {"kind":"test-regressions","path":"tests/report.rs","baseline":"<full commit ID>","check":"sh /absolute/path/to/check-report-tests.sh"},
    {"kind":"backlog_dir","path":"backlog","paths":["src/feature.rs"],"check":"cargo test --locked"}
  ]
}
```

- `recent_runs` includes up to ten recent Autopilot runs with manifests
  for the checkout. Quarantined attempts are excluded. Other unresolved work stops dispatch for review.
- `todo` collects lines containing `TODO(swarm):` followed by a description.
  All marked issues in one approved file form a single task.
- `backlog_dir` discovers tracked Markdown (`*.md`) task files inside `path` at `HEAD`, keeping writable `paths` and trusted `check` strictly pinned inside the external policy. Multi-line Markdown descriptions are joined into a single observation. Eligible backlog files are ordered by path. The ID uses a hash of the tracked path so inserting a file leaves existing IDs unchanged. Renaming a file changes its ID. A passing `--no-auto-merge` run leaves the branch ready for review, including with `--on-failure skip`. The baseline and run use the repository sandbox and gate wrapper. Unlike bug detectors, `backlog_dir` items skip the green baseline short-circuit so new features execute against existing suites.
- `mcp-docs` compares a guide with the running server's public `swarm_`
  tools. It also flags direct claims such as “there is no `swarm_goal` tool”
  and tools listed under a “Not available yet” heading. Listing every name
  leaves those findings open. App-only tools are optional, but explicit
  denials of their availability also count. Keep an independent check for
  argument details and other claims the wording rules can miss.
- `test-regressions` looks for deleted test functions, new skips, early
  returns before assertions and reduced assertion counts in Rust, Python,
  JavaScript, TypeScript and Go. It uses the same source analysis as
  semantic test protection. Findings rank as blockers. Review renames and
  deliberate test changes before allowing a repair. Rust tests include
  their enclosing inline module names, so a same-named function in a
  sibling module cannot stand in for a deleted test.

For `test-regressions`, replace `<full commit ID>` with the output of
`git rev-parse <known-good-revision>^{commit}`. Use an ancestor of the
reviewed commit. The file must be tracked and regular at both commits.
Choose a dedicated test file and keep the check outside it. The check
should verify that the affected tests run and exercise the expected
behavior. An assertion count alone cannot establish that. A repair can
restore tests in that file only. Swarm checks the result against both
the pinned version and the current version to protect newer tests.

All detectors read tracked regular files at the reviewed Git commit.
The evidence supplies text only. The trusted rule supplies one writable file
and the goal check. Swarm reruns the detector on the submitted and final
commits. The finding must disappear and both sets of checks must pass.
The dashboard can cache suggestions for ten seconds. Execution always
recomputes the recommendation.

```sh
swarm next . --autopilot --json
swarm feedback . --autopilot --reject "$id" --reason "Out of scope"
```

Use `--policy <file>` in place of `--autopilot` for another policy.
Preview and feedback never launch a worker. With no eligible evidence, the
session stops. Discovery runs at review time without a background scheduler.

## Limits and recovery

- Execution requires Unix file locking and a clean checkout on local
  `main`. One session can own a checkout. A changed baseline or changed
  inputs stop dispatch. If `main` advances during work, Swarm checks
  the combined diff and runs the pinned tests on that combined tree.
- Allowed paths are exact repository-relative files. Empty changes,
  out-of-scope files, deletions, symlinks, submodules and mode changes
  block integration. Put acceptance tests and policy outside the allowed
  paths. File checks constrain the submitted diff. Run only trusted code
  and use a sandboxed worker. Shell commands run with your account's
  permissions and a configured model runner may contact its provider.
- The defaults are one iteration and 1,200 seconds for the whole session.
  `--max-iterations <1..=100>` or `--until-empty` (up to 100 iterations until
  no non-quarantined work remains) runs multi-task backlogs unattended.
  An explicit `--max-iterations` limits `--until-empty`, including a limit of one.
  A broken goal probe or red project baseline pauses for review even with
  `--on-failure skip`. Untested tasks stay out of quarantine.
  `--timeout <1..=86400>` sets the session time bound; `--max-cost-usd <usd>`
  enforces a cumulative USD cap across all iterations. With a cap, an
  unknown runner cost stops the session for review. `--on-failure skip`
  quarantines failing candidate revisions in `.git/swarm-autopilot/quarantine.json`
  and continues to remaining items (default `pause` stops for review); and
  `--repair` passes single-pass repair into each run.
- Each session prints its run path. The parent directory contains
  `attempt.json`, `task.md`, `plan.json` and `baseline.log`. Check
  `run/agent-1/agent.log`, `run/agent-1/test.log` and `run/final-check.log`
  when present. Use `swarm inspect . --run <directory>` to check Git.
- A failure or interruption preserves work. On restart Swarm compares
  the attempt in the checkout's Git directory with the run and Git
  history. A confirmed merge is recorded without a duplicate dispatch.
  If review is required, first check what landed and whether any worker
  is still running. Then `swarm autopilot . --acknowledge <attempt>`
  archives the pause without launching work. Starting another attempt
  requires a separate command. Swarm never resets the checkout for you.
