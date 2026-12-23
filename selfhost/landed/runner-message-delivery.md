---
name: runner-message-delivery
depends_on: [recover-conversations]
accept_first: true
accept: sh scripts/accept-rust-test.sh swarm-queue runner_message_delivery capable_runner_receives_once unsupported_runner_keeps_checkpoint_delivery
---

Extend crates/swarm-queue/src/runner.rs and a dedicated
crates/swarm-queue/src/communication/delivery.rs for runners that explicitly advertise an
existing live input channel or a documented opt-in adapter protocol.
Define a small capability handshake and a framed, bounded notification
with the durable message ID. Connect this to run/worker.rs. Never
assume that a CLI accepts a second prompt over stdin. Keep prompts,
checkpoint delivery and explicit inbox access working on every runner.

Use the same ack cursor across channels. A failed or unsupported
notification must leave mail readable. Bound writes and recover on
disconnect, timeout, retry and runner exit without blocking the scheduler.
Test one capable local fake, one silent stdin-only fake and a broken
pipe. Document the protocol and which runner paths were actually tested.
Do not speculate about provider support.

Add tests in crates/swarm-queue/tests/runner_message_delivery.rs named
- `capable_runner_receives_once`
- `unsupported_runner_keeps_checkpoint_delivery`

Follow AGENTS.md and design 0002 in docs/design, including its public
interface and documentation checklist.
Use temporary SWARM_HOME. Leave the full suite to the queue.
Run `cargo fmt --all` immediately before `sh .swarm/accept`.
