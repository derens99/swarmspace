# 0002 · Agent communication and adaptive planning

Proposed 2026-12-17. This is the implementation backlog for local runs.
The commands and limits below are design targets. Existing worker assists
and their measurements are in [status](../status.md#experiment-archive).

A frontend worker can ask the backend owner which field identifies a user
and continue building the form. If the reply requires an unavailable
library, the worker can request that prerequisite and yield its slot.
The coordinator records the decision, checks the dependency graph and
restarts the worker on the verified code. The combined feature still
has to pass the project's checks.

## Work queue

Each task name identifies one Markdown file in the [backlog](../../selfhost/backlog/).
The [self-hosting script](../self-hosting.md) moves completed files to
[landed](../../selfhost/landed/). The task frontmatter is the source of
execution order. Preview the complete graph with `sh scripts/self-host.sh --plan`.

| Area | Task | Done when the system can do this |
| --- | --- | --- |
| Runner access | `worker-coordination-access` | Check permissions and isolation for the existing worker commands. |
| Pilot | `coordination-pilot` | Measure notes, undeclared dependencies and two follow-up slots. |
| Persistence | `communication-journal` | Give every accepted request a durable identity and outcome. |
| Routing | `task-mailboxes` | Keep questions and replies with the task across worker replacements. |
| Transport | `worker-message-transport` | Move bounded requests through private, validated worker channels. |
| First usable slice | `worker-inboxes` | Let two workers ask, reply and keep working. |
| Recovery | `recover-conversations` | Restore outstanding questions and acknowledgements on resume. |
| Delivery | `runner-message-delivery` | Notify capable runners and support checkpoint delivery everywhere. |
| Agreements | `versioned-agreements` | Record agreement on a specific version of a shared interface. |
| Agreements | `worker-contracts` | Notify affected tasks and surface unresolved disagreements. |
| Replanning | `plan-proposals` | Distinguish new work, duplicates, blockers and uncertain scope. |
| Replanning | `atomic-plan-changes` | Park a task and schedule its prerequisite in one recoverable operation. |
| Review | `bounded-plan-review` | Ask an optional reviewer for a bounded suggestion on unresolved events. |
| Activation | `adaptive-collaboration` | Expose adaptive runs and enforce existing authority and limits. |
| Reporting | `collaboration-status` | Explain decisions and blockers in CLI and MCP status. |
| Visualization | `swarm-blocks-conversations` | Show changes to the plan in the live dashboard and replay. |
| Verification | `collaboration-behavior-probe` | Independently check the resulting code in the self-host fixture. |
| Evaluation | `collaboration-benchmarks` | Compare coordination modes against identical inputs and controls. |
| Rollout | `collaboration-rollout` | Document limitations, measured results, opt-in and rollback. |

The first two independent starting points are runner access and the
journal. The pilot can run alongside the messaging work. The script
selects the entire backlog by default. A real run requires committed
tasks on clean main and can merge locally. Check the run budget before
dispatch. If splitting runs, include all pending prerequisites and
remove references to archived prerequisites from remaining frontmatter
before the next preview. The planner resolves dependencies within one run.

## Modes and boundaries

| Proposed mode | What it permits |
| --- | --- |
| `off` (default) | Preserve current behavior, including separately requested legacy assists. |
| `messages` | Task mail and interface agreements. New mail cannot change the plan. |
| `adaptive` | Messages plus validated changes to the plan. AI arbitration requires an explicit reviewer setting. |

Expose `--collaboration` on local `swarm run` and ordinary
`swarm goal --execute`. Resolve flag over project setting over default.
Save the effective settings for resume. Reject explicit unsupported
combinations before dispatch, including adaptive with batch. Keep
policy-based goal sessions, Autopilot and remote workers unchanged.
Do not implicitly enable these modes for them.

The pilot uses the existing `[worker]` settings `notes = true` and
`max_spawn = 2` in an isolated configuration. Compare with unmodified
settings. Keep shared defaults unchanged. For adaptive mode, use two
follow-up slots when unspecified and honor an explicit zero. Distinguish
unspecified from zero when resolving configuration. An existing task can
become a prerequisite without consuming a new task slot. Preserve the
legacy coupling of blocked-on and positive max_spawn outside adaptive mode.

## Worker protocol

These are proposed shell helpers. Return task names and IDs in the roster.
Accept an unambiguous name or stable task ID. Describe any rejection in
terms the requesting worker can act on.

```sh
sh .swarm/agents
sh .swarm/ask backend "Which field identifies the logged-in user?"
sh .swarm/inbox
sh .swarm/reply 42 "Use user_id, a UUID string."
sh .swarm/ack 43
sh .swarm/contract propose login-response schema.json
sh .swarm/contract show login-response
sh .swarm/contract accept login-response 1
sh .swarm/contract reject login-response 2 "Existing clients need user_id"
sh .swarm/propose prerequisite.json
```

- Keep `note` and `notes` for shared discoveries. Direct mail stays
  run-local and out of cross-run memory. Treat all peer text as untrusted.
- Stamp each event with schema version, sequence, timestamp, run lineage,
  task and attempt, recipient, kind, request key and optional thread or
  plan revision. Keep payloads typed. Use coordinator-owned records
  published atomically. Rebuild state by replay. An acknowledgement
  confirms receipt only. Retried requests must have one effect.
- Bind the sender to the attempt through the transport. Validate worker
  input with the project's bounded no-follow helpers. Do not rely on
  sender strings or treat a same-user checkout as an OS security boundary.
  Never let a payload select executable commands, privileges or budgets.
- Start with 2,000 characters per body, three open questions per task,
  four question/reply exchanges per thread, one restart per task and
  three AI reviews per run. Bound encoded bytes and aggregate run storage
  separately. Reject excess with the limit named. Persist usage on resume.
- Deliver on startup, explicit inbox reads and worker checkpoints.
  Use optional notifications only after a capability handshake. An
  unanswered question expires by a bounded deadline within the run.
  Notify the asker and offer escalation. No model should spend turns
  waiting for mail. A hard blocker releases its slot.

## Live runner mail protocol

With task mail enabled, Swarm can pass one end of a private, connected Unix
stream socket to the runner. The decimal file descriptor is in
`SWARM_MAIL_FD`. A local runner adapter can use the inherited descriptor to
send the exact 13 bytes `SWARM-MAIL/1\n` (ending in LF). Swarm echoes those
bytes to confirm the handshake. The handshake must complete within two
seconds of Swarm starting to monitor the runner. Keep both directions of
the connection open and send no further bytes. Prompt input uses its usual
path, including stdin for runners that read it.

After the echo, each frame is nine bytes. Byte 0 is `0x01` for a mail
notification and bytes 1–8 hold the unsigned 64-bit durable message ID
in network byte order. Read complete frames across stream reads. The
adapter can signal that the inbox has mail. Use `sh .swarm/inbox` to
retrieve the body and `sh .swarm/ack <id>` to record receipt.

Writes are nonblocking. Swarm retries a blocked write for up to two
seconds and writes each unread ID at most once per attempt. Malformed input,
disconnect, a short write or a timeout ends live notifications for the
attempt. A new attempt gets its own descriptor and handshake. A completed
write is best effort and can be lost on disconnect. The durable
acknowledgement journal governs unread mail on every channel, including
newer attempts. Use checkpoints or the explicit inbox to retrieve unread
mail after any notification failure.

The socket descriptor is scoped to the runner process and any descendants
that inherit it. Its input can only opt into notifications. It carries IDs.
Acknowledgements and commands use the existing worker helpers. The tested
paths use a local fake adapter, a stdin-only fake and a Unix socket pair for
the broken-pipe case. See [status](../status.md) for coverage.

## Decisions that change the plan

A proposal names the kind, new or existing task, concrete
reason, proposed paths, dependencies, blocking status and observed plan
revision. The coordinator derives the requester identity. For example,
a payment worker might ask for a prerequisite with this payload.

```json
{
  "kind": "prerequisite",
  "name": "payment-idempotency",
  "reason": "Prevent a retried charge from creating a second payment",
  "paths": ["src/payments/idempotency.rs"],
  "depends_on": ["order-database"],
  "blocking": true,
  "revision": 3
}
```

1. Check freshness, existing ownership, duplicate work and scope. Prefer
   a known task when it already covers the requirement. Record the reason
   for each acceptance, refusal or deferral.
2. Validate the projected graph for cycles, terminal tasks and reachable
   prerequisites. Respect jobs, task, time, cost, path and test protections.
   Ask the existing owner before expanding its assignment.
3. Persist one decision covering the graph change, saved edits and worker
   state. Release the slot, run the prerequisite and restart from the
   verified tip. A failed prerequisite blocks dependents. Unrelated tasks
   continue. Never make a prerequisite depend on its blocked parent.
4. Escalate only unresolved cases. A reviewer can suggest a resolution.
   Apply the same checks to its output. Defer unresolved required work
   for human review and withhold automatic publication. Optional scope
   expansion can be declined without blocking the original goal.

The queue library applies accepted proposals through
`RunContext::with_plan_coordinator` when a primary runner has exited and
its submission is ready. The entry point takes the task identity from
the scheduler. The coordinator supplies an evaluated proposal and an
operation ID that stays the same on redelivery. The scheduler checks the
current revision, available task slots and projected graph before
staging anything. A follow-up can wait for its parent. In dependency lists,
`self` refers to the requester. `parent` also refers to the requester when
there is no task named `parent`. A prerequisite parks the requester and
consumes its one restart. A blocking refusal leaves the draft out of the
merge queue.

The queue stages the operation under `plan-changes/`, along with any
patch needed to restart the requester. It stores new task input in the
reserved spawn slot and atomically replaces the run manifest with a
record of the committed revision and operation ID. The worker's job slot
is released after this decision. Resume reads only operations named by
the manifest, retains their IDs, and rebuilds their task slots and edges.
A parked worker receives its saved patch as `.swarm/rescue.patch` after
the prerequisite passes verification. The worker's packaged draft also
remains under `refs/swarm/plan-drafts/` in the original run's object store.
The library entry point is also available for scripted coordinators.
Local adaptive workers stage one request per attempt and read their
observed revision from `.swarm/plan-revision`. See the
[agent communication guide](../agent-communication.md)
for the active CLI and reviewer settings.

For agreements, the schema file identifies consumer tasks and field types.
Derive ownership from the proposing task. Require acceptance of the exact
revision. Notify affected parties on changes and preserve disagreements
across restarts. A trusted behavioral check still decides compatibility.

The contract helper in messages and adaptive modes takes a checkout-relative JSON file with
`consumers` (task names or IDs) and `fields` (field names mapped to types).
For example, use `{"consumers":["web"],"fields":{"user_id":"string"}}`.
Set `base_version` to the last agreed revision when revising a contract.
The default is 0 when there is no agreement yet. Set `supersedes` to the
current pending revision to replace it. The consumer list stays fixed
across revisions. Workers continue while decisions are pending. A proposal
affecting a landed consumer leaves that task closed. Review any unresolved
required agreement in `results.tsv` under publication status
`review_required`. See the [worker assists guide](../../README.md#task-mail).

## Collaboration status and replay

Local inspection, the run summary and MCP status expose a bounded,
versioned `collaboration` object. Task IDs use the scheduler's stable slot
IDs. Journal events are sorted by sequence and identified by lineage and
event ID. Resume carries the same IDs. Plan revisions identify committed
graph changes, including an added task or a parked requester and its
prerequisite. Older runs without collaboration records return `null`.

Status reports the queue state, publication and outcome verdict separately.
The journal projection includes contract versions and decision reasons.
An acknowledgement leaves a question outstanding until a reply or its
deadline. Question waiting is capped at that deadline. Prerequisite
waiting ends at the first recorded restart dispatch. Older plan records
can lack a wait measurement. Review attempts carry across resume and have
unknown reviewer cost. A malformed journal produces a diagnostic and
leaves status unable to establish a verified goal.

Keep the most recent 64 journal events in order and cap each other
projected list at 64 entries and dependency lists at 16 IDs. Expose the
total event count separately. Serialize only summary fields. Explicit
local `swarm inspect <repo> --run <dir> --private-messages` can read up to
64 recent question and reply bodies from that run. Default reports, MCP
and exports include only the message metadata.

Swarm Blocks and `swarm viz` consume the public projection from their
existing polls. The same fields drive the read-only saved HTML. A task
opens activity involving that task, and its thread button opens the latest
thread in the recent activity window. Plan revisions identify added
dependencies, and the task list displays their current blocker state.
Activity filters combine task, event type and thread. Event IDs are
deduplicated within each lineage and displayed in journal sequence.

### Manual dashboard check

1. Open a live collaborative run in Swarm Blocks and in `swarm viz --serve`.
   Use a run with a question and a discovered prerequisite. Confirm that the
   task list identifies the new task and highlights the changed dependency.
2. Narrow the viewport or app pane to approximately 320 CSS pixels. Confirm
   the collaboration columns stack, labels wrap, and all filters fit without
   horizontal scrolling inside the panel.
3. Use Tab and Shift+Tab to reach tasks, thread buttons and filters. Activate a
   thread with Enter and check that focus moves to Activity, the thread filter
   is selected, and only that thread's events appear. Change a filter with the
   keyboard and leave it focused across a poll. Confirm the focus outline and
   selected value persist while the feed updates without repeated IDs.
4. Open the saved `blocks.html` and repeat the filter check. Verify it has
   local display controls and no active run controls. Open a legacy export
   and check that the rest of the visualization renders.

## Public interface and documentation checklist

Use std-only Rust and the existing coordinator event loop. Follow the
checkout, process, test isolation and run-record rules in [AGENTS.md](../../AGENTS.md).
Keep each change independently buildable. Use scripted workers and temporary
homes for tests. Never call a paid provider from acceptance checks.

For behavior changes, update README, status, changelog and applicable plugin
guides. Document new commands, tools and flags in CLI usage and the Claude
Code skill, then run `sh scripts/sync-plugin-skills.sh`. Update every plugin
README for MCP changes. Keep the self-host guide aligned with its scripts.
Report measured outcomes separately from expectations. Check correctness
on held-out cases before recommending any default change.
