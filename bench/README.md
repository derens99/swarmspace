# Benchmarks

Start with the [offline replay](replay/README.md) for comparisons that
need no provider credentials. Live runs can spend money. Review the runner,
model, effort and budget before starting one.

Archived model names identify the configurations used in each experiment.
Access varies by account. Costs are estimates for those runs, and comparisons
apply to the stated workload and checks. Some experiments require separate
repositories. In archived logs, `$HOME`, `$REPO` and `$TMPDIR` replace
machine-specific paths. Treat recorded patches and commands as untrusted
inputs and review them before replay.

The breaking release retires the daemon, collective and experiment goal
policies, `--batch`, `--shard-queue`, standalone `--notes`, and hedging and
rescue-runner options. Historical comparisons that use them require a
**swarm 0.3.0** binary; their arms are not equivalent to trains, gate lanes,
collaboration messages, or manual rescue. See the [protocol inventory and
reproduction guidance](protocols/README.md#historical-configurations).
The [2026-12-17 validation driver](run_2026_12_17_validation.py) also needs
0.3.0; invoke it with `--swarm /path/to/0.3.0/swarm --out /tmp/validation`
using `uv run --offline --no-project python -B`. It includes live Codex calls
and requires their credentials. Keep new output outside `bench/results`.

- [Five Luna effort levels](results/2026-12-23/luna-pilot/README.md)
  compares solo, a parallel script and Swarmspace on four seeded repairs.
  Recompute the results offline from the archived usage and timings.
- [Python and JavaScript rehearsals](campaign/README.md#maintenance-and-retry-rehearsals)
  exercise 60 seeded repairs and an isolated NetworkX retry. See the
  [offline results](results/2026-12-23/roadmap-replay/README.md). Use the
  [field trial](../docs/field-trial.md) for observations from developers.
- [Five-project maintenance campaign](campaign/README.md) covers 20 historical
  issues, shared files, dependencies and retries. The reference rehearsal
  needs no model account. The [three live rounds](results/2026-12-21/campaign-live/README.md)
  include per-project scores, timing, estimated cost and a sandbox caveat.
  The [rerun](results/2026-12-21/campaign-recheck/README.md) measures local
  acceptance, shorter prompts and a separate offline file grouping experiment.
  The [grouped comparison](results/2026-12-21/campaign-adaptive/README.md)
  measures verified throughput and cost with matched worker instructions,
  local acceptance for every workflow and independent boundary checks.
- [Larger seeded backlogs](campaign/README.md#larger-seeded-backlogs) compare
  solo with two builds of Swarmspace on eight Toolz and twelve Funcy fixes.
  See the [live results and audit](results/2026-12-22/context-batching/README.md).
  The [worker effort comparison](results/2026-12-22/effort-matrix/README.md)
  reports 48 paired-workflow trials and a separate Terra high recovery test.
- [Persistent sessions and dynamic concurrency](results/2026-12-22/worker-sessions/README.md)
  compare two queue builds and solo Terra medium over three rounds on
  synthetic backlogs of 16 and 32 features.
- [Multi-module Luna high comparison](results/2026-12-22/hybrid-complex/README.md)
  measures persistent sessions, source excerpts, parallel verification
  and a follow-up that pairs dependent files in each task.
- [Dependency-aware planner on upstream code](results/2026-12-22/upstream-batching/README.md)
  compares Luna high pairs with solo Luna high and solo Terra medium
  on 24 restorations in NetworkX, Werkzeug and Jinja across three rounds.
- [Local two-project comparison](results/2026-12-21/local-comparison/README.md)
  compares two concurrent Terra workers with a scripted checkout workflow.
- [Luna peer challenge](results/2026-12-18/luna-debate/README.md)
  compares peer critique with self-review for 1, 3, 5, 10 and 20 roles
  on six partial fixes for the three hardest issues from the scaling run.
- [Parallel GPT-6 Luna teams](results/2026-12-18/luna-width/README.md)
  compares 1, 3, 5, 10 and 20 concurrent sessions on the same 20 Boltons
  issues. Includes session overlap, verified fixes per minute and estimated
  cost per correct fix.
- [Counterexample-guided Luna repairs](results/2026-12-18/luna-challenge20/README.md)
  compares four-call self-review with competing implementations and generated
  checks on all 20 Boltons issues, including fresh runs of the
  [three pilot tasks](results/2026-12-18/luna-challenge/README.md).
- [Luna traceback synthesis](results/2026-12-18/luna-synthesis/README.md)
  compares one worker given two partial solutions with a parser and
  renderer handing off code, with and without task mail. Includes the
  input patches, per-call costs, an offline audit and a live rerun guide.
- [Model × effort × auto-selector matrix](model_matrix/README.md) benchmarks
  `gpt-6-luna`, `gpt-6.2-sol`, and `gpt-6.1-tera` across `medium`/`high`/`xhigh`
  against `auto:default` on autonomy and 12-task scale workloads with four-layer
  V&V (public gate, hidden checks, `swarm verify` mutation proofs, and
  cross-model differential probes).
- [Whole-goal autonomy](autonomy/README.md) pairs solo Codex with live
  Swarmspace goal sessions on Swarmspace and Swift/Xcode app. The
  [first ten pairs](results/2026-12-14/autonomy/README.md) include offline
  scoring data, model usage and regression checks. The
  [Luna 6 High follow-up](results/2026-12-15/scoped-goals/README.md)
  compares the original and scoped goal queues on four of those goals.
- Run `sh bench/probes/goal-sessions.sh` after `cargo build --locked -p swarm-cli`
  for a scripted planner, two interacting billing changes and a single
  authorized correction. Both incorrect combinations must reach a verified
  result with one repair each. The two controls must pass without repair.
  The probe uses temporary repositories, Git and `uv`, with no model calls.
- [Matched Codex trials](head_to_head/README.md) compare Swarmspace, Git
  worktrees and Gas Town's crew and queue with two or five workers. The
  [first results](results/2026-12-14/head-to-head/README.md) include patches
  for replay without model access.
- [Planted regressions](planted/README.md) land scripted tasks where one
  breaks another's behaviour without failing the test suite, with Swarmspace
  and with a worktree script, then rerun every acceptance check on `main`.
  [Result](results/2026-12-14/planted-regressions/README.md). No models.
- [Replay](replay/README.md) applies independent historical edits at a common
  base and compares cold and warm Git worktrees, warm worktrees with sccache,
  APFS clones, and Linux overlays. It also tries serial integration of those
  edits and counts conflicts.
- Run `bash bench/probes/warm_base.sh` after `cargo build -p swarm-cli` for
  a standalone Rust fixture. The probe exercises APFS on macOS, overlayfs
  on Linux with mount privileges, and ordinary worktrees on either platform.
  One patch deliberately breaks a test to check result comparison.
- `swarm run` measures real agent execution, queue wait, serial test time,
  conflicts and landed changes per hour. See the [run example](../README.md)
  and [measurements](../docs/status.md).
- The [protocol lab](protocols/README.md) runs a task set built to collide
  and compares plain cherry-pick, union merge, repair agents and a pave step
  that restructures the repository before the swarm starts, and a `land`
  command that workers call themselves.
- The [real-repository replay](real-repo/README.md) compares serial landing
  and gate trains on historical changes to Boltons and Faker, with separate
  regression tests checking the published branches at 5, 12, and 20 workers.

## Heavy-gate benchmark

[`protocols/heavy_gate_bench.py`](protocols/heavy_gate_bench.py) measures what
`swarm run` saves when the test gate is slow. It needs only Python 3, Git and
Cargo, and runs offline with no agents.

```sh
cargo build --release -p swarm-cli
uv run --no-project python bench/protocols/heavy_gate_bench.py \
  --work /tmp/heavy --out /tmp/heavy-results --swarm target/release/swarm --reps 2
```

It generates a std-only workspace in `<work>/heavy-repo` (`core_math`, six
feature crates, `app_cli`) and eight tasks, which a mock runner applies, tests
and lands.

| Arm | `swarm run` flags |
| --- | --- |
| `cold-serial` (baseline) | `--cold-gate` |
| `warm-land` | `--land --warm-workers` |
| `warm-lanes-affected` | `--land --warm-workers --gate-lanes 4 --affected-tests` |
| `warm-lanes-affected-cache` | the above plus `--gate-cache --gate-cache-dir <dir>`, run twice per rep against one cache |

The cache arm is reported as `skipped` if the binary's usage text does not list
`--gate-cache-dir`. Every published branch is cloned and checked with the full
`cargo test --workspace`, including that all eight edits are present.

`<out>/summary.md` and `summary.json` compare wall time, median gate time, gate
runs, gates narrowed by `--affected-tests`, cache hits (`-` if swarm does not
report them), full-suite results and speedup over `cold-serial`. Each arm also
gets its own directory with `results.tsv`, `summary.json` and logs. Use `--arms`
to pick arms, and `--modules` (compile cost) and `--test-ms` (a fixed sleep in
each crate's tests, default 500) to size the gate.

Verified two-rep (`n=2`) run on macOS on 2026-12-10, default size (`12` modules
per crate, `500 ms` fixed test cost per crate; archived under
[results/2026-12-10/heavy-gate](results/2026-12-10/heavy-gate)): `cold-serial`
71.66 s (1.00×), `warm-land` 57.56 s (1.25×), `warm-lanes-affected` 24.83 s
(2.89×), and `warm-lanes-affected-cache` 25.08 s cold / 13.64 s repeat (2.86× /
5.25× repeat), all passing the full workspace suite. See
[docs/status.md](../docs/status.md) for the full table.

## Exclusive-lock slow-gate benchmark

[`protocols/exclusive_train_bench.py`](protocols/exclusive_train_bench.py)
simulates a Swift/Xcode-style multi-module Swift/Xcode repository behind a
machine-wide exclusive build lock (`flock(2)`). It needs only Python 3 (stdlib)
and Git, and runs offline with no agents.

The generated repository provides `./scripts/verify fast` and
`./scripts/verify full`, which serialize on an exclusive lock file, emit Swarm
JSONL test manifests (`SWARM_TEST_MANIFEST`), and measure `SWARM_DERIVED_DATA`
warm-slot hits vs cold build penalties. Both arms run a staggered 8-task
workload (7 clean tasks adding tests + 1 intentionally broken task) while 1
concurrent outside commit lands on `main` mid-run and an unrelated dirty file
and untracked scratch file sit in the primary checkout.

| Arm | Strategy |
| --- | --- |
| `serial-v01` (Arm A) | Serial v0.1-style `--land --cold-gate` (no warm slot, no trains, full gate every commit) |
| `v02-tiered-train` (Arm B) | v0.2 `swarm calibrate` + tiered `--train` + persistent warm `gate/` slot + broker + `ProtectMode::Identity` + `ff-clean` moving-`main` publish |

### Modes

```sh
cargo build --release -p swarm-cli

# Quick automated verification (<45s total; fast=0.25s, full=1.0s, cold=0.5s)
uv run --no-project python bench/protocols/exclusive_train_bench.py --quick \
  --swarm-bin target/release/swarm

# Default CI timing (fast=2.0s, full=8.0s, cold=2.0s)
uv run --no-project python bench/protocols/exclusive_train_bench.py \
  --swarm-bin target/release/swarm --out /tmp/excl-results

# Realistic Swift/Xcode timing (fast=15.0s, full=60.0s, cold=30.0s)
uv run --no-project python bench/protocols/exclusive_train_bench.py --realistic \
  --swarm-bin target/release/swarm --work /tmp/excl --out /tmp/excl-realistic
```

Use `--fast-secs`, `--full-secs`, and `--cold-penalty-secs` to override any
preset, `--arms` to run a single arm, and `--json` to print the structured JSON
report to stdout. The harness writes `summary.json`, `summary.md`, and per-arm
`results.tsv`, `verify_events.jsonl`, and logs under `--out`, verifying wall-clock
speedup, fast vs full gate counts, broken-task isolation cost, zero overlapping
lock waits, zero corrupted working-tree files on `main`, warm-slot reuse, and
persistent slot disk footprint. The v0.2 arm is reported as `skipped` if the
supplied binary does not advertise `calibrate`, `--train`, and `--publish-policy`.
