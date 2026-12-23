---
name: recover-conversations
depends_on: [worker-inboxes]
accept_first: true
accept: sh scripts/accept-rust-test.sh swarm-cli conversation_recovery resume_preserves_unanswered_questions retries_do_not_duplicate_replies legacy_runs_resume_without_mail
---

Reconnect mail on restart, rescue, repair and swarm resume. In
crates/swarm-queue/src/lifecycle/resume.rs and run/worker.rs carry the
validated journal prefix, stable task IDs, mode and attempt generation
into the new run. Update the resume path in crates/swarm-cli/src/main.rs.
Rebuild the roster including spawned, completed and requeued tasks.
Preserve acknowledged cursors, limits, question deadlines and dedup
keys. Retire old writers. Do not grant a fresh timeout on every restart.

Test interruption before and after durable reply, resume twice, a worker
whose numeric slot changes, stale writes, a corrupt record that stops
dispatch with a path diagnostic, and a pre-feature run. Preserve the
prior run for inspection. Keep private requests out of saved patches.

Add tests in crates/swarm-cli/tests/conversation_recovery.rs named
- `resume_preserves_unanswered_questions`
- `retries_do_not_duplicate_replies`
- `legacy_runs_resume_without_mail`

Follow AGENTS.md and design 0002 in docs/design, including its public
interface and documentation checklist.
Use temporary SWARM_HOME. Leave the full suite to the queue.
Run `cargo fmt --all` immediately before `sh .swarm/accept`.
