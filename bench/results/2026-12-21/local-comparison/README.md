# Two small repair jobs on one Mac

Both approaches fixed all four seeded bugs. Each pair produced byte-identical
Git diffs. The script took 6.716 fewer seconds in total and used fewer tokens.
For independent edits this small, keep a simple script if you already have one.
This experiment gives no reason to expand the frozen scheduler features.

| Project | Approach | Setup (s) | Run (s) | Grading (s) | Total (s) | Fixes | Control regressions |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| humanize | Swarmspace | 0.059 | 15.550 | 0.621 | 16.231 | 2/2 | 0 |
| humanize | Script | 0.063 | 14.625 | 0.561 | 15.249 | 2/2 | 0 |
| more-itertools | Script | 0.059 | 12.284 | 0.597 | 12.939 | 2/2 | 0 |
| more-itertools | Swarmspace | 0.061 | 17.978 | 0.634 | 18.673 | 2/2 | 0 |

| Approach | Total (s) | Input (cached subset) | Output | Input + output per correct fix |
| --- | ---: | ---: | ---: | ---: |
| Swarmspace | 34.904 | 257,583 (235,804) | 1,296 | 64,720 |
| Script | 28.188 | 200,394 (181,409) | 985 | 50,345 |

[Raw results](results.jsonl) include usage from each pair of Codex sessions.
Cached tokens count once. Usage is not a bill. Automated setup totaled 0.002
minutes per approach. Automated grading totaled 0.021 minutes for Swarmspace
and 0.019 minutes for the script. Neither needed human intervention during
the timed trials. Human review time was not measured. Package download,
harness development, the final control rerun and subsequent diff inspection
are outside the totals. A preliminary run stopped before dispatch because
the sandbox blocked the default uv cache. All measured runs put it inside
the checkout.

## Scope

One trial per arm and project on macOS arm64, December 21, 2026. Each source
repository was initialized from the top-level Python files in a pinned wheel.
These are seeded fixes in small source snapshots. No upstream test suite,
issue history, overlapping changes or recovery scenario was included.

- Two workers per arm ran `gpt-6.1-terra` with `xhigh`, a 300-second timeout
  each and no retries. The order reversed for the second project. Both arms
  used the same task text, examples and checks. Swarmspace added its normal
  worker instructions.
- The script used detached Git checkouts with external Git directories through
  [the checkout helper](checkouts.rs). It copied only each assigned file,
  checked the combination sequentially and left a working diff. This differs
  from stock linked worktrees. Swarmspace also packaged, verified and
  published a local review branch with automatic merging off.
- The [driver](compare.py) checked ordinal suffixes and file size units, then
  iterator consumption and falsey first elements. It graded each fix against
  the public example and withheld cases on the combined result. Each project
  also had two control checks. Grading includes preparing a clean checkout of
  the Swarmspace branch. A single result cannot establish a speed ranking
  across workloads or account for cache and service variation.

## Reproduce

Run from the Swarmspace root with the pinned Rust toolchain, Git, uv and an
authenticated Codex CLI that supports the model. This launches eight live
workers and can spend credits. Set `BENCH_CODEX` to select a CLI path.
The recorded trials used the development build after the six removals.
Use a new temporary directory for each replay.

```sh
set -eu
lab=$(mktemp -d)
src=bench/results/2026-12-21/local-comparison
cp "$src/compare.py" "$src/checkouts.rs" "$lab/"
export CARGO_PROFILE_DEV_DEBUG=0 CARGO_INCREMENTAL=0
cargo build --locked --offline -p swarm-cli -p swarm-exec -p swarm-queue
rustc --edition=2021 "$lab/checkouts.rs" -L dependency=target/debug/deps \
  --extern swarm_queue=target/debug/libswarm_queue.rlib \
  --extern swarm_exec=target/debug/libswarm_exec.rlib -o "$lab/checkouts"
uv pip install --target "$lab/packages" --no-deps --only-binary :all: \
  humanize==4.11.0 more-itertools==10.5.0
uv run --offline --no-project python "$lab/compare.py" "$lab/trial" > "$lab/results.jsonl"
for name in humanize more_itertools; do
  cmp "$lab/trial/$name-script/result.diff" "$lab/trial/$name-swarm/result.diff"
done
```

## Sharding removal check

We replayed `bench_monorepo_scale_16` from
[the December 17 driver](../../../run_2026_12_17_validation.py) at revision
`0518a55`. We used uv for the test command, recorded the gate count from
`summary.json` and omitted `--shard-queue=module` in the two ordinary runs.
All runs used the debug CLI, 16 scripted workers across four modules, four
gate lanes, structural merging, affected tests and `--land`.

| Revision | Routing | Landed | Rejected | Conflicts | Gates | Seconds |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| 0518a55 | Module | 16 | 0 | 0 | 28 | 39.320 |
| 0518a55 | Ordinary | 16 | 0 | 0 | 27 | 24.781 |
| 2f5d8aa | Ordinary | 16 | 0 | 0 | 28 | 16.931 |

[Raw runs in table order](scale.jsonl) show 20 recorded test traces and
one test selected for the sampled single-file change each time. Host load
varied and each configuration ran once. The evidence supports preserving
completion on this fixture. It cannot isolate the effect on speed.

## Resume fixtures

The [partial manifest](legacy-run.tsv) and [resumed manifest](legacy-run-resume.tsv)
come from the pre-removal [local exercise](../../../../scripts/try-local.sh).
`$LAB` replaces the scratch directory. These are format examples, not runnable
repositories. In particular, the old manifest saved a 30-second stall interval
even when automatic hedging was off. The compatibility check must allow that
combination.
