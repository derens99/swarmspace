# Design and reproduction

## Design

The experiment asks whether the acceptance suite can serve two roles. On the
original commit its failures determine which parts of the backlog need work.
On the combined branch it checks every declared outcome, including the ones
that passed initially. The queue runs ordinary project tests separately.
Workers see the shared objective, their mapped requirements and examples,
and bounded source context. They receive no feedback from the private grader.

- [Towards a Science of Scaling Agent Systems](https://arxiv.org/abs/2512.08296)
  studies how task structure changes the returns to coordination. That led
  us to test concurrent work on separate parts of one project and measure
  the combined result.
- [Test Impact Analysis](https://learn.microsoft.com/en-us/azure/devops/pipelines/test/test-impact-analysis)
  maps source changes to tests. We used that relationship in reverse for
  scheduling. The trusted mapping limits work while the final evaluation
  still covers all outcomes.
- [BLUiR](https://users.ece.utexas.edu/~perry/work/papers/1311-RS-ase.pdf)
  uses structured source fields in bug localization. We compared plain
  BM25 against a score that also counts definition and file-path matches.
  The prototype weights those matches by four times their inverse document
  frequency. This was an engineering choice. No calibration set was used.

## Verification time

[Replay](suite_replay.py) ran both verification policies on six prior
snapshots. Each start used a fresh local checkout and the same release binary.
The clock ran from the harness writing its input to the coordinator recording
baseline results. The queue gate was deliberately disabled with a failing
command after baseline measurement. There were no model calls. The old and
new methods used the same public probes and independent sandboxed processes.
The suite shared one checkout per snapshot across probes. Execution order
alternated. Every outcome matched its [archived counterpart](replay.json).

| Snapshot | Checks | Isolated seconds | Suite seconds |
|---|---:|---:|---:|
| A base | 5 | 1.730 | 0.581 |
| A submission | 5 | 1.356 | 0.566 |
| B submission | 7 | 2.176 | 1.016 |
| C submission | 8 | 2.135 | 0.967 |
| F base | 9 | 6.748 | 2.998 |
| F submission | 9 | 6.583 | 2.962 |
| Total | 43 | 20.728 | 9.090 |

The 56% reduction covers verification startup and execution time on these
snapshots. Shared fixtures and checks that leave artifacts can change the
result. The default remains one fresh checkout per check.

## Suggesting files

[Prototype](intake.py) · [Predictions](intake.json)

On the 29 distinct public briefs and examples, the prototype searched the
production Python packages at pinned base revisions. It ranked 30 Boltons
and 705 Faker files, including type stubs. A first-place match requires the
first file alone to equal the complete known assignment. Coverage at three
requires all assignment files among the three suggestions. The latter can
include irrelevant files and is a measure of review effort.

| Search | First file exact | All files in first three |
|---|---:|---:|
| Plain text BM25 | 20/29 | 26/29 |
| With paths and definitions | 25/29 | 28/29 |

Some public briefs and examples already name modules. The historical
assignments came from upstream edits and can differ from other valid solutions.
These are retrospective retrieval results. The live runs used supplied mappings.
The command for previewing paths was implemented after the benchmark binary
was built. It has no part in the live speed and quality measurements.

## Running the comparisons

Use macOS with the authenticated Codex CLI in `CODEX_APP_RUNTIME_CLI_PATH`,
Git, uv and the pinned Rust toolchain. Use trusted clean base repositories,
qualified fixtures and private disposable storage outside the checkout.
Follow the original [Boltons](../backlog/README.md) and
[Faker](../backlog/faker/README.md) setup and keep the qualified controls.
Use the two virtual environments from qualification. Each interpreter
argument points at the environment's bin/python without resolving its symlink.
The live drivers use paid or metered Codex sessions. Run one command at a time.

```sh
# From the repository root, S is a fresh private scratch directory.
Q=bench/results/2026-12-16/suite
export SWARM_HOME="$S/home"
cargo build --locked --release -p swarm-cli
BIN="$PWD/target/release/swarm"
uv run --offline --no-project python -B "$Q/compare.py" "$S/small" \
  "$B_BASE" "$F_BASE" "$B_CONTROLS" "$F_CONTROLS" "$B_PYTHON" "$F_PYTHON" "$BIN"
uv run --offline --no-project python -B "$Q/scale/scale.py" "$S/large" \
  "$B_BASE" "$B_CONTROLS" "$B_PYTHON" "$BIN" "$S/small/plan.json"
uv run --offline --no-project python -B "$Q/preview.py" "$S/preview" "$BIN" "$B_BASE" "$F_BASE"
uv run --offline --no-project python -B "$Q/intake.py" "$B_BASE" "$F_BASE" "$S/intake.json"
```

To run the scaling follow-up against a new build, point the driver at the
fresh small comparison plan. The recorded run pins the same binary as the
small comparison. The source archive does not include Codex transcripts,
private test logs, checkouts or compiled binaries. Run the offline audit
against archived numbers without starting any workers.

```sh
uv run --offline --no-project python -B bench/results/2026-12-16/suite/audit.py
```
