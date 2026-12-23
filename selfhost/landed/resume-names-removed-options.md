---
name: resume-names-removed-options
accept: cargo test --locked -p swarm-queue --lib removed_run_flags 2>&1 | grep -q 'test result: ok. [1-9]' && grep -q 'removed_run_flags' crates/swarm-cli/src/main.rs
---
`swarm run` used to have `--tournament`, `--baton`, `--radar`, `--witnesses`, `--commutativity-check`, `--commutativity-probe <cmd>` and `--cross-audit`. They were removed. A run directory written by an older `swarm` can still have them in its saved run flags, and `swarm resume` then continues without them and says nothing. Make `swarm resume` say so.

Where the code is:

- crates/swarm-queue/src/lifecycle.rs: `save_run_flags` writes the flags as one line of tab-separated `key=value` fields under the manifest key `RUN_FLAGS_KEY`; `load_run_flags` reads them with `load_manifest_extra(run_dir, RUN_FLAGS_KEY)` and ignores keys it does not know. The removed options were saved under the keys `tournament`, `baton`, `radar`, `witnesses`, `commutativity_check`, `cross_audit` (each `true` or `false`) and `commutativity_probe` (a command, present only when it was given).
- crates/swarm-cli/src/main.rs: `resume_run` calls `load_run_flags(run_path)`.

What to do:

1. In lifecycle.rs add `pub fn removed_run_flags(run_dir: &Path) -> Vec<&'static str>`. It reads the same saved line and returns the command-line spelling of each removed option the run was started with, in this fixed order: `--tournament`, `--baton`, `--radar`, `--witnesses`, `--commutativity-check`, `--commutativity-probe`, `--cross-audit`. A boolean key counts only when its value is `true`; `commutativity_probe` counts when the key is present. A run directory with no saved flags, or with none of these keys, gives an empty list. Do not change `load_run_flags` or `SavedRunFlags`.
2. In `resume_run` in main.rs, call it next to the existing `load_run_flags` call. When the list is not empty, print one line to standard error and carry on: `swarm resume: this run was started with <options joined by ", ">, which swarm no longer has; continuing without`. Do not fail the resume.
3. Add unit tests to the `tests` module of lifecycle.rs whose names start with `removed_run_flags`: one writes a saved line with `tournament=true`, `baton=false`, `radar=true` and `commutativity_probe=true` among ordinary fields (use `save_manifest_extra` with `RUN_FLAGS_KEY`, as the neighbouring tests set up a run directory) and expects `["--tournament", "--radar", "--commutativity-probe"]`; one saves flags with `save_run_flags` and expects an empty list; one uses a run directory with no saved flags and expects an empty list.

Add one line under "Unreleased / Changed" in CHANGELOG.md. No other documentation changes.

Follow the conventions in the repository instructions file (zero external crates, errors name what was wrong). Do not run the whole test suite yourself: the merge queue runs it. Run `cargo test --locked -p swarm-queue --lib removed_run_flags`, then `cargo fmt --all` and `cargo clippy --all-targets --locked -- -D warnings`, then `sh .swarm/accept`. Keep the change small and focused on this task; other agents are changing CHANGELOG.md at the same time, so do not reformat or reorder text you are not changing.
