---
name: worker-inboxes
depends_on: [task-mailboxes, worker-message-transport]
accept_first: true
accept: sh scripts/accept-rust-test.sh swarm-cli worker_inboxes question_reaches_only_named_task checkpoint_delivers_without_blocking disabled_run_keeps_old_behavior
---

Expose the first usable messaging mode. Wire the transport into
crates/swarm-queue/src/run/state.rs, run/worker.rs, run/scheduler.rs,
run/config.rs and crates/swarm-queue/src/assist.rs.
In crates/swarm-cli/src/main.rs accept --collaboration off
or messages for ordinary local run and goal --execute. Preserve old
defaults and runner overrides. Save the selected mode. Until recovery
is wired, refuse a resume that would silently discard communication.

Install sh .swarm/agents, ask, inbox, reply and ack with the argument
forms in design 0002. Reuse existing note/notes for shared discoveries
when enabled. Include a short task roster and unread mail in startup
prompts and deliver bounded updates at check and land checkpoints.
Keep existing control lines, exit statuses and gate verdicts intact.
Treat peer text as untrusted data. A tool returns promptly even when
the recipient has no worker slot. Support scripted, Claude and Codex
runner paths without blanket permission grants.

Use the real CLI with scripted workers. Check selective delivery, ack
and reply, queued recipients with jobs=1, and unchanged legacy behavior.
No polling model turns or loss of ordinary run deadlines.

Add tests in crates/swarm-cli/tests/worker_inboxes.rs named
- `question_reaches_only_named_task`
- `checkpoint_delivers_without_blocking`
- `disabled_run_keeps_old_behavior`

Follow AGENTS.md and design 0002 in docs/design, including its public
interface and documentation checklist.
Use temporary SWARM_HOME. Leave the full suite to the queue.
Run `cargo fmt --all` immediately before `sh .swarm/accept`.
