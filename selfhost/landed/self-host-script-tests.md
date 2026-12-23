---
name: self-host-script-tests
accept: cargo test --locked -p swarm-cli --test self_host_script 2>&1 | grep -Eq 'test result: ok. ([5-9]|[1-9][0-9]) passed'
---
`scripts/self-host.sh` decides whether a self-hosted run may start and moves task files after it, and no test in the workspace runs it. Its checks were each tried once by hand. Add tests that run the real script against a stand-in `swarm`.

Where the code is:

- scripts/self-host.sh: read it first. It finds the checkout from its own location (`$(dirname "$0")/..`), so a test must copy the script into `<scratch>/repo/scripts/self-host.sh` to run it against a scratch repository.
- crates/swarm-cli/tests/gate_sandbox_script.rs: an existing test file for a shipped script. Use its `Scratch` type and its way of finding the script through `CARGO_MANIFEST_DIR` as the model.

What to do:

Create crates/swarm-cli/tests/self_host_script.rs, starting with `#![cfg(unix)]` and a module comment that says what it covers. Give it helpers that:

- make a scratch directory under `std::env::temp_dir()` and remove it on drop;
- build a scratch repository: `git init -b main`, a copy of the script under `scripts/`, an empty `swarm.toml`, a task file `selfhost/backlog/example.md`, and one commit. Run Git with a fixed identity through the environment (`GIT_AUTHOR_NAME`, `GIT_AUTHOR_EMAIL`, `GIT_COMMITTER_NAME`, `GIT_COMMITTER_EMAIL`) and with `GIT_CONFIG_GLOBAL` and `GIT_CONFIG_SYSTEM` set to `/dev/null`, for the script's own Git calls too;
- write a stand-in `swarm`: an executable `sh` script that appends its arguments as one line to a log file in the scratch directory and exits with a status the test chooses. When its first argument is `--version` it must print nothing and exit 0 without touching the log, because the script may ask for the version;
- run the script with `SWARM_BIN` set to the stand-in, `CLAUDE_BIN=/bin/sh`, `SWARM_SELFHOST_RUNS` inside the scratch directory, `SWARM_SELFHOST_MIN_FREE_GB=0` unless the test is about the preflight, and `SWARM_HOME` inside the scratch directory. Remove every other `SWARM_SELFHOST_*` variable and `SWARM_GATE_SANDBOX` from the child's environment, so a value exported by the person running the tests cannot change the result.

Write at least these tests, each named after the behaviour:

1. `--plan` runs `swarm plan <repo> <task-file>` and starts no run: the log has one line that starts with `plan`, and the task file is still in the backlog.
2. A task file that does not exist stops the script with exit status 2 and a message that names the path.
3. The disk preflight: with `SWARM_SELFHOST_MIN_FREE_GB=100000000` the script exits 2, names `SWARM_SELFHOST_MIN_FREE_GB`, and the stand-in was not run; with `SWARM_SELFHOST_MIN_FREE_GB=abc` it exits 2 and the message contains `abc`.
4. `SWARM_SELFHOST_SANDBOX=2` exits 2 and the message contains `SWARM_SELFHOST_SANDBOX`.
5. A checkout on another branch is refused with a message that names the branch, and a checkout with an uncommitted change is refused; the stand-in is not run in either case.
6. A run that succeeds (stand-in exits 0): the logged `run` line contains `--train`, `--auto-merge`, the task file path and, after `--`, `--model haiku`; afterwards `selfhost/backlog/example.md` is gone, `selfhost/landed/example.md` exists, `git status --porcelain` is empty, and the newest commit message starts with `Archive 1 landed self-host task(s)`.
7. A run that fails (stand-in exits 3): the script exits 3, the task file is still in the backlog, no commit was added, and standard error mentions `resume`.

Other tasks are changing the script at the same time: one adds a `--resume` mode and one makes the script print a line about the installed build. Write assertions that survive that. Look for the facts above with `contains`, never compare the whole of standard output or standard error, and do not count how many times the stand-in ran beyond "not at all" or "at least once with this first argument".

Change nothing in scripts/self-host.sh. If a test shows the script does something other than what its comments and docs/self-hosting.md say, keep the test that shows it, mark it `#[ignore]` with a one-line reason, and report it in your final message.

No documentation changes. Add one line directly under the `### Added` heading of the Unreleased section in CHANGELOG.md.

Follow the conventions in the repository instructions file (zero external crates, tests never touch the developer's real `~/.swarm`). Do not run the whole test suite yourself: the merge queue runs it. Run `cargo test --locked -p swarm-cli --test self_host_script`, then `cargo fmt --all` and `cargo clippy --all-targets --locked -- -D warnings`, then `sh .swarm/accept`. Keep the change small and focused on this task; other agents are changing CHANGELOG.md at the same time, so do not reformat or reorder text you are not changing.
