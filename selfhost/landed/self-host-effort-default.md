---
name: self-host-effort-default
accept_first: true
accept: out=$(cargo test --locked -p swarm-cli --test self_host_script codex_effort_defaults_to_planner -- --exact 2>&1) && printf '%s\n' "$out" | grep -Fx 'test codex_effort_defaults_to_planner ... ok' || { printf '%s\n' "$out"; exit 1; }; out=$(cargo test --locked -p swarm-cli --test self_host_script codex_effort_forwards_explicit_level -- --exact 2>&1) && printf '%s\n' "$out" | grep -Fx 'test codex_effort_forwards_explicit_level ... ok' || { printf '%s\n' "$out"; exit 1; }
---

In scripts/self-host.sh and crates/swarm-cli/tests/self_host_script.rs only,
allow the queue to select a Codex effort per task. When SWARM_SELFHOST_EFFORT
is empty or absent, omit the model_reasoning_effort config entirely for
Codex. When set, pass exactly one -c and its quoted TOML value for that
setting. Keep Claude's medium default, other flags and final stdin dash.
Update the script's environment comment. Test the actual logged runner argv
with unset and explicit high effort. Isolate the fixture from ambient effort.

Add these exact new test names, in their indicated modules:
- codex_effort_defaults_to_planner
- codex_effort_forwards_explicit_level

Only edit the files assigned above. Other workers own the other tasks and the
coordinator will update documentation. Use std only. No commits or subagents.
Run cargo fmt --all after editing. The coordinator will run the tests serially
so do not run Cargo tests or .swarm/accept yourself. Check your diff against
all requirements, including the new tests, before finishing.
