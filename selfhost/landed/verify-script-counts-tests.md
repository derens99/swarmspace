---
name: verify-script-counts-tests
accept: sh -n scripts/verify.sh && sh scripts/verify.sh -p swarm-coord 2>&1 | grep -Eq '^verify: [1-9][0-9]* passed, 0 failed' && grep -q 'scripts/verify.sh' AGENTS.md && grep -q 'scripts/verify.sh' CONTRIBUTING.md
---
The project's three checks (`cargo fmt --all --check`, Clippy with warnings denied, `cargo test --locked --all`) are typed by hand after every batch of changes, and the test count that docs/status.md reports is the sum of every `test result:` line, added up by hand. It has needed its own commit more than once. Add a script that runs the three checks and prints the count.

What to do:

1. Create scripts/verify.sh, POSIX `sh`, with a comment at the top that says what it does and how to call it. Model the style (`set -eu`, a `die` function, a usage comment) on scripts/self-host.sh.
2. It changes to the repository root (found from its own location) and runs, in order: `cargo fmt --all --check`; `cargo clippy --all-targets --locked -- -D warnings`; `cargo test --locked --all`. Before each one it prints a line `verify: <the command>` so the output shows where it is.
3. Arguments: any arguments given to the script replace `--all` in the test command, so `sh scripts/verify.sh -p swarm-coord` runs the formatter, Clippy and then `cargo test --locked -p swarm-coord`. `-h` or `--help` as the only argument prints the usage and exits 0.
4. The test output must still appear as it is produced. Send it through `tee` to a temporary file made with `mktemp`, and remove that file on exit with a `trap`. POSIX `sh` has no `pipefail`, so take care to keep the exit status of `cargo test` and not that of `tee` (for example, have the left side of the pipe write its status to a second temporary file).
5. After the tests, add up the `test result:` lines in the saved output and print one last line: `verify: <P> passed, <F> failed, <I> ignored in <N> test binaries`. Each `test result:` line has the form `test result: ok. 12 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.10s`; sum the three numbers with `awk`, and N is the number of such lines.
6. Exit status: if the formatter or Clippy fails, stop there with a message `verify: <the command> failed` on standard error and exit 1 without running the later steps. If the tests fail, still print the count line, then exit 1. Exit 0 only when all three pass.
7. Documentation. In AGENTS.md, in the "Verify" section, add one sentence after the code block: `sh scripts/verify.sh` runs the three commands in order and prints the total number of tests that passed. Add `scripts/verify.sh` to the layout list next to `scripts/self-host.sh`, in one line. In CONTRIBUTING.md, where the three checks are listed, add the same one sentence. Do not edit docs/self-hosting.md, scripts/self-host.sh or swarm.toml: other tasks are changing the first two, and the gate command in `swarm.toml` stays as it is.

Add one line directly under the `### Added` heading of the Unreleased section in CHANGELOG.md.

Do not run `sh scripts/verify.sh` with no arguments: that runs the whole test suite, which the merge queue does. Check your work with `sh -n scripts/verify.sh`, `sh scripts/verify.sh --help` and `sh scripts/verify.sh -p swarm-coord`, then `sh .swarm/accept`. Keep the script POSIX `sh` (no arrays, no `[[`, no `local`, no `pipefail`). Follow the conventions in the repository instructions file. Keep the change small and focused on this task; other agents are changing CHANGELOG.md and AGENTS.md at the same time, so do not reformat or reorder text you are not changing.
