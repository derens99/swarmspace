# Agent communication and adaptive planning

Use local Swarmspace to let workers ask targeted questions, agree on
interfaces, and request changes to a task graph. Start with a single
reviewable goal in a disposable checkout. Keep its normal project gate
and add an independent check of the combined behavior.

## Run an ordinary goal

For example, add a login response field in a repository with a backend,
a web consumer, and a checked-in `scripts/check-login-contract.sh` that
exercises the two together. Run these commands from the disposable
checkout. Substitute the goal, gate and independent check for your project.

```sh
repo="$PWD"
pilot=$(mktemp -d /tmp/swarm-collaboration.XXXXXX)
export SWARM_HOME="$pilot/home"
mkdir "$SWARM_HOME"

swarm goal 'Return user_id from login and consume it in the web client' "$repo" \
  --execute --collaboration adaptive --jobs 2 \
  --test 'cargo test --locked' \
  --final-check 'sh scripts/check-login-contract.sh' \
  --no-auto-merge --out-dir "$pilot/adaptive-tasks"

run="$pilot/adaptive-tasks-run"
swarm inspect "$repo" --run "$run"
```

Swarm writes the plan to `--out-dir`, then starts the local run in the
sibling `-run` directory. Check the printed task names and paths. The
planner chooses the actual names, so use the worker roster before sending
mail. The goal command can invoke the installed runner for planning and
execution. Select a runner with `-- <runner> [args...]` if needed. See
`swarm help goal`, `swarm help run`, and `swarm help inspect` for options.

| Mode | Behavior |
| --- | --- |
| `off` (default) | Legacy assists are available separately. |
| `messages` | Shared notes, task mail and versioned agreements. Legacy spawn is available separately. |
| `adaptive` | Task mail and agreements plus validated prerequisite and follow-up proposals. |

The CLI flag takes precedence over `[worker] collaboration` in
`.swarm/local.toml`, then `swarm.toml`. Without an override, collaboration
is off, and legacy spawn capacity is zero. Messages and adaptive
both enable shared notes. Adaptive mode has two new task slots when the
limit is unspecified. Explicit `--max-spawn 0`
or `[worker] max_spawn = 0` disables new tasks and still allows an existing
task to become a prerequisite.

Use these modes with local `swarm run` and ordinary `swarm goal --execute`.
Adaptive rejects explicit `--land` before dispatch. Profiles can still set
gate and protection defaults. An explicit
`--plan-reviewer` requires adaptive. Collaboration flags on a planning-only
or policy-based goal are rejected. Autopilot uses its existing execution path.

## Pilot messages and two follow-up slots

Use the same task files, runner, starting commit, gate, independent check
and job count for the baseline and pilot. Freeze the reviewed goal tasks or
prepare a small task set yourself. In this example they live in
`"$pilot/tasks"`. Substitute your local runner. Use `--no-memory` in both
arms to keep discoveries from earlier runs out of the comparison.

```sh
swarm run "$repo" pilot/baseline "$pilot/baseline" \
  --collaboration off --jobs 2 --test 'cargo test --locked' \
  --final-check 'sh scripts/check-login-contract.sh' --no-auto-merge --no-memory \
  "$pilot"/tasks/*.md -- /absolute/path/to/runner
```

Repeat the command, replacing `--collaboration off` with
`--collaboration messages --max-spawn 2`, using
branch `pilot/messages-spawn` and directory `"$pilot/messages-spawn"`.
Workers can share discoveries, exchange mail, request a bounded follow-up,
or declare a dependency on an existing task.

```sh
sh .swarm/note "Regenerate the client after changing the login response"
sh .swarm/notes
sh .swarm/spawn follow-up.md
sh .swarm/blocked-on backend
```

`follow-up.md` is a checkout-relative task file with `name`, `paths` and
optional `depends_on` in its frontmatter. In off and messages modes,
both dynamic helpers require positive `max_spawn`. In adaptive mode,
`spawn` stages a follow-up proposal, and `blocked-on` can work with zero
new task slots.

For rollback, omit the pilot flags on a fresh run and restore your usual
`SWARM_HOME`. Resume retains the interrupted run's collaboration mode and
budgets; start a fresh run to change them.

## Ask a question and agree on the contract

From the web worker checkout, use the roster and ask the producer.

```sh
sh .swarm/agents
sh .swarm/ask backend "Which login response field identifies the user?"
```

The backend task can read the question from its own checkout, answer it,
and acknowledge receipt. Here `42` is the question's actual message ID
as shown by the inbox. The inbox prints a reply command for each question.
Use its numeric message ID even if the sender has finished. The sender's
task ID and attempt ID identify the worker and cannot address a reply.
If a runner supplied an agent name, read the inbox again and copy the
numeric reply command. After expiry the sender must ask a new question.

```sh
sh .swarm/inbox
sh .swarm/reply 42 "Use user_id, a UUID encoded as a string."
sh .swarm/ack 42
```

The web task can read and acknowledge the reply with the same helpers
using the reply's own ID. The backend can formalize the interface by
writing this JSON to `schema.json` inside its checkout.

```json
{"consumers":["web"],"fields":{"user_id":"string"}}
```

```sh
# Backend proposes the agreement.
sh .swarm/contract propose login-response schema.json

# Web inspects and accepts the proposed revision.
sh .swarm/contract show login-response
sh .swarm/contract accept login-response 1
```

Use the version shown by `show`. To disagree with a pending revision,
use `sh .swarm/contract reject login-response 2 "Existing clients need user_id"`
with that revision's actual number. The proposing task owns the agreement.
Its consumer list is fixed. Field types are `string`, `boolean`,
`integer`, `number`, `object` and `array`. Set `base_version` to the last
agreed revision (or 0 before any agreement) and `supersedes` to the pending revision when
replacing it. Each consumer decides the current revision. Landed consumers
stay closed. Run trusted behavioral checks even after everyone agrees.

| State | What to do |
| --- | --- |
| Unread notification | Read the inbox and acknowledge the message ID. Acknowledgement clears unread status. A question stays open until answered or expired. Keep working while it is open. |
| Blocked task | An accepted prerequisite releases the requester's slot. The task restarts from the verified tip after the prerequisite passes. If the prerequisite fails, dependents stay blocked while unrelated tasks can continue. |
| Unresolved required decision | Inspect the recorded reason, such as a blocking plan refusal or a pending required agreement. Publication is held as `review_required` even if parts of the run verified. Resolve the disputed scope or agreement and rerun a clarified task plan if needed. |

Questions can reach queued workers at startup. Active workers can read
the inbox and get bounded updates at enabled check and land checkpoints.
Use `sh .swarm/check` when a project check command is configured.
After the
30-minute question deadline, the asker can see expiry on a later inbox
read or checkpoint. Raise a genuine dependency with the coordinator or
operator. Reserve blocking proposals for work that truly cannot continue.

## Propose a dependency or escalate scope

In adaptive mode, use `sh .swarm/blocked-on <name-or-id>` if a task in the
roster already owns the prerequisite. To request a missing assignment,
write a checkout-relative proposal file. For example, if the login task
needs a UUID decoder and `.swarm/plan-revision` contains `0`, write
`prerequisite.json` with the following content.

```json
{
  "kind": "prerequisite",
  "name": "uuid-decoder",
  "reason": "The web client needs a UUID decoder to validate user_id.",
  "paths": ["web/uuid_decoder.rs"],
  "depends_on": [],
  "blocking": true,
  "revision": 0
}
```

Run `sh .swarm/propose prerequisite.json` and finish the attempt normally.
Stage one proposal per attempt. Use `existing_dependency` with the
existing task name or ID and empty `paths` and `depends_on` lists. Use
`follow_up` with `"blocking": false` for separable work. Keep paths within
the goal's scope, assign distinct ownership, and use the current revision.
A refused optional follow-up leaves the original submission eligible.
The coordinator checks freshness, scope, cycles, ownership, task state
and available capacity. For an accepted prerequisite, look for the saved
edits in `.swarm/rescue.patch` after restart.

For unresolved ownership or scope, review the recorded decision first.
There is no reviewer by default. An operator can opt in to
`--plan-reviewer /absolute/path/to/reviewer` or
`[worker] plan_reviewer`. The executable receives a framed prompt on
stdin in a private checkout and may return one JSON proposal on stdout.
The queue revalidates the suggestion. The operator handles decisions
that still require review, including required agreements. Attach a
reason and a reproducible check when bringing a decision to the operator.

| Budget | Limit |
| --- | --- |
| Mail | 2,000 characters per body, three open questions per task, four question/reply exchanges per thread, 30 minutes per question. |
| Storage | 16 KiB per worker transport request, 64 KiB per journal record, 8 MiB per run journal. |
| Plan | One prerequisite restart per task. New tasks consume the run's spawn slots (0–64 via `--max-spawn`), and jobs bound concurrent workers. |
| Reviewer | Three attempts across resumes, up to 30 seconds and 16 KiB of output per invocation. Reviewer cost is unknown. A run or task cost cap defers review. |

For a direct `swarm run`, set `--timeout <seconds>` to bound each
worker runner and `--max-cost-usd <usd>` to stop at a reported-cost cap.
Set provider limits separately and record missing usage as unknown.

## Resume and inspect

After interruption, keep the original checkout, run directory and
`SWARM_HOME`. Resume the ordinary goal by its run directory.

```sh
swarm resume "$run" --no-auto-merge
```

Set `run` to the retry directory printed by `swarm resume` and inspect
the new attempt.

```sh
swarm inspect "$repo" --run "$run" --json
swarm inspect "$repo" --run "$run" --private-messages
swarm viz "$run" --serve
```

Resume copies the validated journal, restores
committed plan changes and retains task IDs, unread state, deadlines and
limits. An optional runner after `--` overrides the saved runner.
Historical runs without collaboration records resume without task mail.
If a journal is malformed, preserve the original artifacts and inspect the
reported path. Swarm blocks dispatch when it cannot replay the journal.

Start with `results.tsv` for queue outcomes, decision reasons and
publication, and `summary.json` for finalization and reported usage.
Inspect the original run's `plan-changes/` for committed graph changes
named by `run-manifest.tsv`, `plan-review-attempts` for reviewer usage when
present, `journal/` for coordinator mail records, and per-attempt
`agent.log` and `worker-error.log` for runner failures. Shared notes
are in `notes.tsv` when enabled. Check queue, publication and goal
verdict independently. An unverified goal can still have landed tasks.

The bounded JSON `collaboration` projection appears in inspection, the
run summary, MCP `swarm_status` and the Swarm Blocks poll
(`app_poll_run`). Swarm Blocks and live or saved `swarm viz` show the
task graph, blockers, plan changes, agreements and recent activity.
Filter by task, event type or thread. Historical runs can return
`collaboration: null`. MCP exposes status metadata. `swarm_goal` only
prepares tasks, and `swarm_start` delegates to the local run using the
repository configuration. Neither tool has per-call collaboration mode
or reviewer parameters. Use the local CLI flags for a one-run opt-in.

For a slow run, open the URL printed by `swarm viz "$run" --serve` and
read **Run activity** first. Expand a task to see where it spent time.
If a prerequisite is blocking it, look up that agent in the same list.
Use **Collaboration** for the plan change or pending agreement. If the
banner says **Verification only**, the check needs to finish before the
queue can advance. A quiet runner may still be working. Check its last
event before intervening.

New ordinary and adaptive runs save the clocks in `progress.json` and
`blocks.html`. The `wall` values are non-overlapping milliseconds. The
`agent_ms` total adds concurrent runner sessions. Per-task `times` also
include waits, so summing them need not match either total. See the
[activity guide](../README.md#visualization-mcp--swarm-blocks) for how
runner observations are sampled.

Direct mail is run-local and stays out of cross-run memory. Enabled run
memory can retain shared notes. Keep credentials out of both and treat
peer content as untrusted. Public projections and HTML include mail
metadata. Explicit local `--private-messages` reads up to 64 recent
question and reply bodies from the selected run. Keep journals, worker
logs and private inspection output local. Same-user checkouts provide
no OS security boundary.

Built-in Claude Code allows enabled worker helpers, including adaptive
`propose`. Codex dynamic-DAG operations need `--add-dir` support and
get access scoped to the worker's private slot. Custom runners keep
their own permission policies. Startup prompts, inbox reads and
checkpoints work without live notifications. A local adapter must
complete the `SWARM_MAIL_FD` handshake to receive best-effort unread
IDs. Use the inbox for bodies and acknowledgement after a disconnect.
See the [runner protocol](design/0002-agent-communication.md#live-runner-mail-protocol).

## Evidence and rollout

One offline repetition with two jobs ran seven cases in each of six
arms. All 42 queue trials succeeded, and eight failed independent checks.
Adaptive passed 7/7, messages and the checklist passed 6/7 each, and off,
notes, and notes with two spawn slots passed 5/7 each. The legacy spawn
arm solved the missing prerequisite and failed the competing ownership
case after spawning two tasks. Adaptive solved the prerequisite with one
added task and accepted one of the competing follow-ups. Messages and
adaptive each finished the unanswered fixture with one open question.
All arms passed the interrupted-resume fixture.

These are scripted observations. The run made zero provider calls and
configured no reviewer. Real runner permissions, collaboration quality
and resource effects need live measurement. See the [status breakdown](status.md#experiment-archive).

For the historical benchmark, use a compatible pre-removal revision, such as
`0518a55`. To reproduce it, build with `cargo build --locked -p swarm-cli`.
From the Swarmspace source checkout, point `swarm_bin` at the executable
in Cargo's build directory and use a temporary output directory.

```sh
swarm_bin=/absolute/path/to/swarm
benchmark=$(mktemp -d /tmp/swarm-collaboration-bench.XXXXXX)
uv run --offline --no-project python -B bench/protocols/collaboration.py \
  --swarm-bin "$swarm_bin" --reps 1 --jobs 2 \
  --output "$benchmark/collaboration.json"
```

The benchmark creates a temporary `SWARM_HOME` for each trial. It retains
separate queue and correctness results in its JSON report. See the
[benchmark protocol](../bench/protocols/README.md#reproduce-the-collaboration-benchmark).

Before proposing any change to shared defaults, require all of the following.

- Smoke-test real built-in Claude Code and Codex runners with their normal
  sandbox and permissions. Verify inbox, agreements, proposal and resume
  behavior. Test any supported live adapter handshake and fallback.
- Compare off, messages, messages with two spawn slots and adaptive
  on identical, held-out tasks with independent combined-behavior checks.
  Include an operator checklist baseline and count correctness failures or
  publication holds even when the queue gate is green.
- Repeat the comparisons with identical resource limits. Compare wall
  time, worker time, conflicts, extra tasks, restarts, tokens and cost.
  Record missing usage and reviewer cost as unknown.
- Validate rollback and interruption recovery, and check status and
  exports for private mail leakage. Treat failed checks, correctness
  regressions, and missing evidence for required resource measures as
  no-go conditions.
