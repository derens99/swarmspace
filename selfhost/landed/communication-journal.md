---
name: communication-journal
accept_first: true
accept: sh scripts/accept-rust-test.sh swarm-queue communication_journal journal_replays_committed_events journal_rejects_corrupt_or_unsafe_records
---

Add crates/swarm-queue/src/communication/mod.rs and
crates/swarm-queue/src/communication/journal.rs. Export the module
from crates/swarm-queue/src/lib.rs. Define the versioned
envelope, stable task and attempt identifiers, request key and typed
payloads from design 0002. Reuse the workspace JSON parser and escaper.
Expose a tested coordinator API with no new CLI behavior. Register
mailbox and transport as separate modules with a one-line module doc
in each file so the two follow-up workers can edit them independently.

Persist ordered, bounded, immutable event records under the run directory.
Assign IDs at the coordinator. Publish via private temporary files and
atomic rename. A retry with the same key and content returns the original
result. Reject a changed payload for the same key. Support reconstruction
of next ID and recorded decisions. Ignore abandoned temporary files.
Reject gaps, invalid versions, oversized input, duplicate IDs, malformed
UTF-8 and symlinks with useful path diagnostics. Exercise crash points
and escaping of control characters. Never take a filename from a message.

Add tests in crates/swarm-queue/tests/communication_journal.rs named
- `journal_replays_committed_events`
- `journal_rejects_corrupt_or_unsafe_records`

Read design 0002 in docs/design and follow AGENTS.md.
Use temporary SWARM_HOME. Leave the full suite to the queue.
Run `cargo fmt --all` immediately before `sh .swarm/accept`.
