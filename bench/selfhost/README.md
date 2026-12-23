# Self-hosted tasks: serial landing against gate trains

This benchmark runs the nine tasks that Swarmspace landed on itself on
2026-12-13 and 2026-12-14 ([status](../../docs/status.md#self-hosting-2026-12-14-after-v020))
again from their original base commit, once with the plain serial queue and
once with gate trains. The gate is the project's own: formatting, Clippy with
warnings denied and the whole test suite, about three minutes a run.

| Arm | Flags in addition to the common ones | `[profile] landing_mode` |
| --- | --- | --- |
| `serial` | none | `land` |
| `train` | `--train --max-train-size 4` | `train` |

Both arms use `--union=append-only --warm-workers --no-broker --jobs 4
--timeout 2400`. Live runs add `--repair --max-cost-usd 6`. The gate cache is
off. The broker is off because the base commit still has the broker unit test
that fails under a gate's own lease; fixing it is one of the nine tasks.

## What a trial is

[`profile.json`](profile.json) pins the base (`db63b9e`), the commit that each
task landed as, the task file it was given and the seconds its agent took in
the run that landed it. The harness:

1. Clones this repository and makes one base commit per arm on top of
   `db63b9e`: the `swarm.toml` of `daaaaf2` with that arm's `landing_mode`, and
   the three task files that were written after the first batch.
2. Turns each landed commit into a patch against that base. Where a commit
   was made on top of other tasks, only `CHANGELOG.md` conflicts, and the patch
   keeps the lines that commit added. Two tasks edit files another task
   creates, so they get `depends_on` and their patch is made on top of it:
   `self-host-disk-preflight` after `self-hosting-guide`, and
   `process-table-without-ps-on-macos` after `gate-sandbox-wrapper-script`.
3. Qualifies the inputs: all nine patches together must pass the gate and
   every task's `accept:` command.
4. Runs `swarm run` once per arm in a fresh clone with its own `SWARM_HOME`,
   so slots, caches and run memory start empty and your `~/.swarm` is not used.
5. Checks the published branch in a checkout of its own: the gate, then each
   task's `accept:` command. A task counts as verified only if its command
   passes there. This time is reported separately from the run.

`--workers replay` uses a scripted worker. It waits the recorded agent time,
then applies its task's patch: directly, or by three-way merge when its
checkout already holds other landed work, keeping both sides of a hunk that
still conflicts. It makes no model calls, so both arms integrate identical
changes that arrive at the same times, and only the queue differs.

`--workers live` uses the worker command of `scripts/self-host.sh` (Claude
Code, Haiku at medium effort by default, the same tool allowlist). The two arms
then integrate different changes, written at different speeds.

## Run it

Use an idle machine and a scratch directory with at least 20 GiB free. Do not
run another test suite at the same time. `--work` must be outside the
repository and outside `/tmp` and `$TMPDIR`: the gate sandbox always allows
writes there, and `gate_sandbox_script.rs` needs its build directory to be
somewhere the sandbox refuses.

```sh
cargo build --release -p swarm-cli --locked
uv run --no-project python -B bench/selfhost/compare.py \
  --swarm target/release/swarm --out /tmp/selfhost-replay-out \
  --work ~/.cache/selfhost-replay-work --workers replay
uv run --no-project python -B bench/selfhost/compare.py \
  --swarm target/release/swarm --out /tmp/selfhost-live-out \
  --work ~/.cache/selfhost-live-work --workers live --arms train serial --skip-qualify
```

`--out` and `--work` must not exist yet. `--arms` sets the order. A smoke run
that takes under a minute:

```sh
uv run --no-project python -B bench/selfhost/compare.py \
  --swarm target/release/swarm --out /tmp/selfhost-smoke-out \
  --work ~/.cache/selfhost-smoke-work \
  --only self-hosting-guide test-linux-platform-option self-host-disk-preflight \
  --gate 'cargo fmt --all --check' --replay-scale 0.02
```

Each trial directory under `--out` holds the `swarm run` command line, its
output, `summary.json`, `results.tsv`, the audit logs and `trial.json`.
`results.json` and `summary.md` collect the trials. A trial that misses a
landing or a check keeps its scratch files and the harness exits 1.

## Results

[2026-12-14](../results/2026-12-14/selfhost-serial-vs-train/README.md), replay
workers, one run per arm: serial landing 1,756.5 s and ten gate runs, gate
trains 1,481.6 s and eight. A flaky unit test cost an earlier train run one
landing. A live pair with Haiku workers, one run per arm, landed nine of nine
in both arms: serial 2,039.2 s and ten gate runs, trains 1,492.8 s and eight.
