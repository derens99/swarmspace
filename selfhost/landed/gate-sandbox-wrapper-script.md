---
name: gate-sandbox-wrapper-script
accept: sh -n scripts/gate-sandbox.sh && cargo test --locked -p swarm-cli --test gate_sandbox_script 2>&1 | grep -q 'test result: ok. [1-9]'
---
`swarm run --gate-wrapper <cmd>` starts every gate command as `<cmd> sh -c '<command>'` so an OS sandbox can contain worker-written test code, but the project ships no wrapper: docs/status.md says "No sandbox profile is shipped or tested; without a wrapper the gate runs worker code unsandboxed." Add one.

Create `scripts/gate-sandbox.sh`, a POSIX `sh` script used as `--gate-wrapper 'sh /absolute/path/to/scripts/gate-sandbox.sh'`. It is called with the command to run as its arguments (`sh -c '<command>'`), with the checkout as the working directory, and its exit status must be the command's.

- With no arguments it prints a usage line to stderr and exits 2.
- If the environment variable `SWARM_GATE_SANDBOX` is already `1`, it runs the command directly (`exec "$@"`): a sandbox cannot be nested on macOS.
- On macOS (`uname -s` is `Darwin`) it runs the command with `/usr/bin/sandbox-exec -p "$profile"` and `SWARM_GATE_SANDBOX=1` exported. The profile allows everything except file writes, and allows file writes only under: the working directory (`pwd -P`); the resolved `$TMPDIR` (default `/tmp`); `/private/tmp`; `/private/var/folders`; `/dev`; `${CARGO_HOME:-$HOME/.cargo}`; `${RUSTUP_HOME:-$HOME/.rustup}`; `$CARGO_TARGET_DIR` when set; and each directory in the colon-separated `SWARM_GATE_SANDBOX_WRITE` when set. A profile of this shape works (later rules win):

  ```
  (version 1)
  (allow default)
  (deny file-write*)
  (allow file-write* (subpath "/private/tmp") (subpath "/private/var/folders") (subpath "/dev"))
  (allow file-write* (subpath (param "CWD")))
  ```

  Pass paths with `-D NAME=value` and read them with `(param "NAME")`, or build the profile text in the script; either way a path must be resolved (`cd "$dir" && pwd -P`) because the sandbox matches real paths, and a directory that does not exist is skipped. Refuse a path that contains a double quote or a newline with an error naming the variable it came from.
- On Linux it uses `bwrap` when that is on PATH: `--ro-bind / /`, `--dev /dev`, `--proc /proc`, a writable bind for the same list of directories that exist, `--chdir` to the working directory, `--die-with-parent`.
- If the platform's sandbox tool is missing it fails with exit 126 and a message naming the tool, unless `SWARM_GATE_SANDBOX_OPTIONAL=1` is set, in which case it warns on stderr and runs the command unsandboxed.
- Network access is left alone: the project's own tests use loopback sockets.

Add `crates/swarm-cli/tests/gate_sandbox_script.rs`. Each test returns early (passing) when `SWARM_GATE_SANDBOX` is `1` in the test's own environment, or when the platform's sandbox tool is absent (`/usr/bin/sandbox-exec` on macOS, `bwrap` on PATH on Linux). Find the script from `env!("CARGO_MANIFEST_DIR")` (`../../scripts/gate-sandbox.sh`). Use a fresh temporary directory as the working directory and a fresh directory under `env!("CARGO_TARGET_TMPDIR")` as the place outside the sandbox; remove `CARGO_TARGET_DIR` and `SWARM_GATE_SANDBOX_WRITE` from the child's environment. Cover: a write inside the working directory succeeds; a write to the outside directory fails, the command exits nonzero and the file does not exist; the outside write succeeds when that directory is listed in `SWARM_GATE_SANDBOX_WRITE`; `sh -c 'exit 7'` exits 7; no arguments exits 2; with `SWARM_GATE_SANDBOX=1` set for the child the command runs unsandboxed and the outside write succeeds.

Documentation: in the `--gate-wrapper` bullet of README.md add the shipped script as the first example and list its environment variables; update the "Security model" paragraph of README.md and the matching part of SECURITY.md to say a wrapper script is shipped but still off by default; in docs/status.md replace the sentence "No sandbox profile is shipped or tested; without a wrapper the gate runs worker code unsandboxed." with one that names the script, what its test covers, and that the gate is still unsandboxed unless the wrapper is configured; add `scripts/gate-sandbox.sh` to the skill at plugins/claude-code/skills/swarmspace/SKILL.md where `--gate-wrapper` is described and run `sh scripts/sync-plugin-skills.sh`.

Follow the conventions in the repository instructions file (zero external crates, errors name what was wrong). Do not run the whole test suite yourself: the merge queue runs it. Run `cargo test --locked -p swarm-cli --test gate_sandbox_script`, then `cargo fmt --all` and `cargo clippy --all-targets --locked -- -D warnings`, then `sh .swarm/accept`. Add one line under "Unreleased / Added" in CHANGELOG.md. Keep the change small and focused on this task; other agents are changing nearby files (README.md, CHANGELOG.md, docs/status.md, the skill) at the same time, so do not reformat or reorder text you are not changing.
