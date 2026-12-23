---
name: self-host-codex-runner
accept: cargo test --locked -p swarm-cli --test self_host_script 2>&1 | grep -q 'test result: ok.'
---

Add Codex runner support (`SWARM_SELFHOST_RUNNER=codex`) to
`scripts/self-host.sh` and an opt-in in-session test mode
(`SWARM_ALLOW_TESTS=1`) to `scripts/codex-goal.sh`, with integration tests in
`crates/swarm-cli/tests/self_host_script.rs`.

Edit ONLY `scripts/self-host.sh`, `scripts/codex-goal.sh`, and
`crates/swarm-cli/tests/self_host_script.rs`. Zero external crates.

Requirements:
1. In `scripts/self-host.sh`:
   - Document and support `SWARM_SELFHOST_RUNNER` (`claude` by default, or
     `codex`) and `CODEX_BIN` (default `${CODEX_APP_RUNTIME_CLI_PATH:-codex}`).
   - Reject any value of `SWARM_SELFHOST_RUNNER` other than `claude` or `codex`
     with exit status 2 naming `SWARM_SELFHOST_RUNNER` and the invalid value.
   - When `SWARM_SELFHOST_RUNNER=claude` (default): preserve 100% of existing
     behavior (checks `-x "$CLAUDE"`, runs Claude Code with existing flags).
   - When `SWARM_SELFHOST_RUNNER=codex`:
     - Do not require `$CLAUDE`; instead check `command -v "$CODEX_BIN" >/dev/null 2>&1 || [ -x "$CODEX_BIN" ]`
       and exit 2 naming `CODEX_BIN` if missing.
     - Default `MODEL` to `gpt-6-luna` when `SWARM_SELFHOST_MODEL` is unset
       (still honoring an explicit `SWARM_SELFHOST_MODEL`).
     - Invoke `swarm run ... -- "$CODEX_BIN" -a never exec --skip-git-repo-check --ignore-user-config --ignore-rules --ephemeral --disable multi_agent --disable multi_agent_v2 -m "$MODEL" -c "model_reasoning_effort=\"$EFFORT\"" -c 'web_search="disabled"' -c 'allow_login_shell=false' --sandbox workspace-write --add-dir "${SWARM_HOME:-$HOME/.swarm}/slots" -`
       so Codex workers run cleanly inside Swarmspace's git-free worker trees
       with writable Cargo slot targets and tests enabled.
   - Validate `sh -n scripts/self-host.sh` passes cleanly.
2. In `scripts/codex-goal.sh`:
   - Keep existing default behavior (`SWARM_ALLOW_TESTS` unset or `0`): forbids
     builds/tests inside the session.
   - When `SWARM_ALLOW_TESTS=1` and `SWARM_WORK_PATHS` is non-empty: allow
     running local tests/checks in the checkout while still forbidding network,
     delegation, git operations, and edits outside `SWARM_WORK_PATHS`.
   - Validate `sh -n scripts/codex-goal.sh` passes cleanly.
3. In `crates/swarm-cli/tests/self_host_script.rs`:
   - Keep all existing tests intact and passing.
   - Add tests verifying:
     - `SWARM_SELFHOST_RUNNER=bogus` exits 2 naming `SWARM_SELFHOST_RUNNER` and
       `bogus`, without running `swarm`.
     - `SWARM_SELFHOST_RUNNER=codex` with a missing `CODEX_BIN` exits 2 naming
       `CODEX_BIN` (even if `CLAUDE_BIN` is valid).
     - `SWARM_SELFHOST_RUNNER=codex` with an executable stand-in `CODEX_BIN`
       (and bogus `CLAUDE_BIN`) invokes `swarm run` with the codex runner args
       and `gpt-6-luna` default model, and archives the landed task on exit 0.

Do not modify or rename any existing tests. Do not run the full test suite;
run `cargo fmt --all`, `sh .swarm/check`, and `sh .swarm/accept` before `sh .swarm/land`.
