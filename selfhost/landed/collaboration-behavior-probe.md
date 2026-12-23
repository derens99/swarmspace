---
name: collaboration-behavior-probe
depends_on: [adaptive-collaboration]
accept_first: true
accept: sh scripts/accept-rust-test.sh swarm-cli collaboration_probe probe_checks_real_combined_result probe_rejects_false_success
---

Extend scripts/check-self-host.sh with a deterministic, offline
collaboration scenario using the freshly built candidate binary, the
trusted source script, a private SWARM_HOME and scripted workers in a
disposable project. Keep the existing checks. Exercise a targeted
question and reply plus one unplanned prerequisite. Verify the combined
branch's observable output and the job and spawn bounds independently
of the run's own success text. A missing component, incorrect field
name or duplicate task must fail with an actionable message.

Factor the probe for testing without nested Cargo builds. In the CLI
integration tests use the already built test binary and a negative
fixture that appears green. Follow the isolation conventions of
crates/swarm-cli/tests/self_host_script.rs. Document in docs/self-hosting.md
that a run uses the source checkout's probe and changes only affect
subsequent runs. Do not run a self-host merge or call a paid model.

Add tests in crates/swarm-cli/tests/collaboration_probe.rs named
- `probe_checks_real_combined_result`
- `probe_rejects_false_success`

Read design 0002 in docs/design and follow AGENTS.md.
Use temporary SWARM_HOME. Leave the full suite to the queue.
Run `cargo fmt --all` immediately before `sh .swarm/accept`.
