# AGENTS.md

Swarmspace is a std-only Rust workspace. Its CLI, `swarm`, runs coding agents
in private git clones and integrates their work through a verified merge queue.
See [README.md](README.md) for usage and [docs/status.md](docs/status.md) for
what is measured and what is not.

## Layout

- `crates/swarm-cli`: the `swarm` binary (`main.rs` argument parsing and usage
  text, `autopilot.rs`, `review.rs`) and CLI integration tests.
- `crates/swarm-core`: policy and task types, DAG, JSON, TOML and hashing.
- `crates/swarm-exec`: process management, sandbox and worker checkout helpers.
  The concrete run context and orchestration guards remain in the queue.
- `crates/swarm-checks`: delegated gate selection, test identity and assertion checks.
- `crates/swarm-syntax`: shared source tokenizer and structural queries.
- `crates/swarm-queue`: the integration queue, run loop, test gate, gate cache,
  publish policies, planner, PR report, MCP server (`mcp.rs`), visualizer,
  calibration, build broker client and run records. Most behaviour lives here.
- `crates/swarm-coord`: coordination primitives: TicToc cone
  ledger, broker queue, governor.
- `crates/swarm-workspace`: file snapshots (copy, APFS clone, Linux overlay),
  checkpoints, warm slots (`slot.rs`), no-follow file helpers (`nofollow.rs`),
  disk budget, Cargo path rebasing.
- `plugins/`: Antigravity, Claude Code and Codex plugins and skills.
- `bench/`: benchmarks and archived results (Python, run with `uv`).
- `selfhost/`: task files for developing Swarmspace with Swarmspace: `backlog/`
  holds tasks to run and `landed/` holds archived ones.
- `scripts/self-host.sh`: runs `selfhost/backlog/` as one `swarm run` on this
  repository; see [docs/self-hosting.md](docs/self-hosting.md).
- `scripts/verify.sh`: checks plugin copies and offline Python tests,
  runs the three Rust checks in order and prints the test totals.
- `docs/`: status, design notes, launch post, Autopilot and review guides.

## Invariants

- Zero external crates, including dev-dependencies. Do not add any.
- Unix only (macOS and Linux). Code may use `std::os::unix`.
- The toolchain is pinned to 1.87.0 in `rust-toolchain.toml` and
  `rust-version = "1.87"`. Known follow-up: the pin is old, and bumping it
  needs a toolchain download.
- Python under `bench/` is run with `uv` only.

## Verify

```sh
cargo fmt --all --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked --all
```

`sh scripts/verify.sh` runs the three commands in order and prints the total number of tests that passed.

Integration tests spawn the real `swarm` binary and real git, and some have
wall-clock bounds. Do not run two test suites at once on one machine; rerun a
failing timing test alone before investigating. Tests must never touch the
developer's real `~/.swarm`: set `SWARM_HOME` to a temporary directory.

## Conventions

- Run git through the hardened `git_command` helper
  (`crates/swarm-exec/src/process.rs`), never a bare `Command::new("git")`.
- Never read a worker-written file without validating it. Workers are
  semi-trusted.
- A shell command the coordinator runs for a test, check, calibration probe or
  goal check goes through `gate_shell` / `gate_command`
  (`crates/swarm-exec/src/process.rs`), so the gate wrapper applies. Only
  runners are started directly.
- A checkout that test code runs in is created with
  `worker_git::create_checkout` / `create_detached_checkout`
  (`crates/swarm-exec/src/worker_git.rs`), never `git worktree add` or `git
  clone`: its Git directory must stay outside the tree. Fetch from
  `worker_git::fetch_source(tree)`, never from the tree itself.
- Write run records through a temporary file and rename.
- Every user-facing error names what was wrong (the flag, path or value).
- A new flag or tool must appear in the `USAGE` string, `README.md`, and the
  plugin skill (`plugins/claude-code/skills/swarmspace/SKILL.md`). After editing
  the skill, run `sh scripts/sync-plugin-skills.sh` to update the other copies.
  MCP changes also go in `plugins/*/README.md`.
- Name new test files after the behaviour they cover, not a development phase.
- Read and write files in a worker or gate checkout only through
  `worker_git::open_tree` and `read_tree_file` / `write_tree_file` /
  `remove_tree_entry` (`crates/swarm-exec/src/worker_git.rs`), which use the
  no-follow helpers in `nofollow.rs`; never a plain path (workers can plant symlinks).
- Test process-group liveness with `swarm_workspace::group_running`, not a bare
  `killpg(pgid, 0)`: on Linux, zombies still answer signal 0 (`slot.rs`).
- Gate, check and acceptance shell commands are built by `gate_shell`
  (`crates/swarm-exec/src/process.rs`), which applies `--gate-wrapper`.

## Update when behaviour changes

`README.md`, `docs/status.md`, `CHANGELOG.md`, `plugins/*` (README and skill),
and `docs/autopilot.md` or `docs/local-review.md` when those commands change.
`docs/self-hosting.md` when `scripts/self-host.sh` or the task file format changes.
Do not publish releases, tags or repository settings changes without the owner.
