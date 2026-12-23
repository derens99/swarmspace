---
name: task-mailboxes
depends_on: [communication-journal]
accept_first: true
accept: sh scripts/accept-rust-test.sh swarm-queue task_mailboxes threads_follow_tasks_across_attempts routing_rejects_spoofing_and_limits
---

Implement the coordinator's in-memory routing and replay in
crates/swarm-queue/src/communication/mailbox.rs. The journal task
already registered this module.
Provide task roster, direct questions, threaded replies, explicit
acknowledgements, and bounded broadcast discoveries. Resolve names to
stable IDs and derive the sender from a current attempt binding. Keep
messages for queued tasks. Report stale, ambiguous, unknown and finished
destinations. A restart inherits unread mail, while a stale attempt
cannot acknowledge or impersonate another worker.

Use the journal as the authority. Deduplicate retries, order delivery by
sequence, paginate and cap output bytes. Reading twice before ack must
be safe. Only thread participants may reply. Enforce the design limits,
including bounded fan-out and per-run storage. Test exact boundaries,
wrong recipients, duplicate delivery, terminal tasks and an expired
question with an injected clock. A question alone never blocks scheduling.

Add tests in crates/swarm-queue/tests/task_mailboxes.rs named
- `threads_follow_tasks_across_attempts`
- `routing_rejects_spoofing_and_limits`

Read design 0002 in docs/design and follow AGENTS.md.
Use temporary SWARM_HOME. Leave the full suite to the queue.
Run `cargo fmt --all` immediately before `sh .swarm/accept`.
