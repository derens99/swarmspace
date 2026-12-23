# Contributing

Read [AGENTS.md](AGENTS.md) first. It holds the invariants (std-only, no
external crates even for tests; Unix only; pinned toolchain), the verification
commands and the code conventions. In short:

```sh
cargo fmt --all --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked --all
```

Use `sh scripts/verify.sh` for the full check. It creates a temporary
`SWARM_HOME`, checks the plugin copies, runs offline Python tests with
`uv`, then runs the three Rust commands. It prints separate totals.

Cargo test discovery is explicit for `swarm-cli` and `swarm-queue`.
Register new integration files with a `#[path]` module in a grouped target
or a separate `[[test]]` in the package manifest for process-sensitive tests.
The registration test checks both packages for missing or duplicate files.

Do not run two test suites at once; some tests have wall-clock bounds. Set
`SWARM_HOME` to a temporary directory in any test that runs `swarm`.

The tests need Git 2.40 or newer and a POSIX `sh` (they pass under `dash`). In
a container, run as a non-root user with an init process as PID 1
(`docker run --init`), or the signal tests cannot see killed agents go away.

On macOS, `sh scripts/test-linux.sh` runs the three checks above in a Debian 13
container with the pinned Rust toolchain, Git 2.47 and the init process set up
as described. It uses `docker` unless `CONTAINER_CLI` names another CLI, and
it copies in committed content only (`git archive HEAD`). `PLATFORM=linux/amd64`
or `PLATFORM=linux/arm64` runs the container under that architecture (emulated
and several times slower when it differs from the host).

## Changing behaviour

Update, in the same change: `README.md`, `docs/status.md`, `CHANGELOG.md`
(under "Unreleased"), the `USAGE` text in `crates/swarm-cli/src/main.rs` for a
new flag, and `plugins/*` (README and skill; run
`sh scripts/sync-plugin-skills.sh`). Add tests in a file named after the
behaviour; see [crates/swarm-queue/tests/README.md](crates/swarm-queue/tests/README.md).
To have Swarmspace make such a change itself, see [docs/self-hosting.md](docs/self-hosting.md).

## Adding a benchmark result

1. Run the benchmark from [bench/README.md](bench/README.md) or
   [bench/protocols/README.md](bench/protocols/README.md) with `uv run`.
2. Archive raw output under `bench/results/<YYYY-MM-DD>/<name>/` with a short
   README that records the commit, command, repetitions, model ID (pin it; the
   `haiku` alias floats) and machine.
3. State the sample size and what the baseline is. Say plainly when a result
   is a replay, synthetic, or a single run.
4. Link it from `docs/status.md` and, if it supports a claim, from the README.
