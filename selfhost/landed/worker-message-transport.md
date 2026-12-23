---
name: worker-message-transport
depends_on: [communication-journal, worker-coordination-access]
accept_first: true
accept: sh scripts/accept-rust-test.sh swarm-queue message_transport requests_are_bound_to_attempts malicious_requests_leave_peers_untouched
---

Build the per-attempt request and response transport under
crates/swarm-queue/src/communication/transport.rs. The journal task
already registered this module.
Follow the existing poll_spawn_requests pattern in run/worker.rs and the
no-follow helpers in worker_git.rs. Provide the API for the later event
loop wiring. Keep mailbox state and plan decisions out of this module.

Use a private .swarm directory per worker and an atomic request handoff
that works inside workspace-write. Bind identity and attempt generation
at the coordinator. Bound bytes before allocation and work per poll.
Return correlated success or a precise error. Clean up stale requests
on slot reuse. Exclude transport files from submitted code. Never
execute or interpolate a peer payload. Test path traversal, symlinked
ancestors and replies, invalid encoding, oversized input, stale attempts,
duplicate requests and a burst from one worker alongside a second worker.

Add tests in crates/swarm-queue/tests/message_transport.rs named
- `requests_are_bound_to_attempts`
- `malicious_requests_leave_peers_untouched`

Read design 0002 in docs/design and follow AGENTS.md.
Use temporary SWARM_HOME. Leave the full suite to the queue.
Run `cargo fmt --all` immediately before `sh .swarm/accept`.
