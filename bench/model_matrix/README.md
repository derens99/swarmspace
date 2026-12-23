# Model × Effort × Auto-Selector Benchmark (`model_matrix`)

Compares coding model families and reasoning effort tiers (`medium`, `high`, `xhigh`)
against Swarmspace's static + retry `auto:<policy>` selector across both whole-goal
autonomy (`solo`, `one`, `team`) and 12-task `swarm run` scale workloads, using
four layers of verification and validation (V&V).

Requires Python 3.12+ (stdlib only) via `uv run --offline --no-project python -B ...`.
Every run isolates `SWARM_HOME` inside its private temporary folder under `/private/tmp`
(or system temp dir) and never reads or writes `~/.swarm`.

## Presets and Model Specs

Specs follow `<provider>:<model>@<effort>` (where provider is `codex`, `claude`, or
`auto:<policy>`).

| Preset | Cells |
|---|---|
| `luna` | `codex:gpt-6-luna@medium`, `codex:gpt-6-luna@high`, `codex:gpt-6-luna@xhigh` |
| `sol` | `codex:gpt-6.2-sol@medium`, `codex:gpt-6.2-sol@high`, `codex:gpt-6.2-sol@xhigh` |
| `terra` (alias `tera`) | `codex:gpt-6.1-terra@medium`, `codex:gpt-6.1-terra@high`, `codex:gpt-6.1-terra@xhigh` |
| `codex-matrix` | `luna + sol + tera` (all 9 concrete cells) |
| `full` | `codex-matrix + auto:default` (10 cells, default) |
| `smoke` | `codex:gpt-6-luna@medium`, `codex:gpt-6-luna@high`, `codex:gpt-6.2-sol@high`, `auto:default` |

Default `auto:default` routing policy (`specs.DEFAULT_AUTO_POLICY`):

- `low` → `codex:gpt-6-luna@medium`
- `medium` → `codex:gpt-6-luna@medium`
- `high` → `codex:gpt-6-luna@high`
- `retry` → `codex:gpt-6.2-sol@high`
- `planner` → `codex:gpt-6-luna@medium`

Override any tier or role with `--auto-policy path/to/policy.json`.

## Four-Layer Verification & Validation (V&V)

1. **Public gate & public example**: runs the repository test gate and visible example check that workers are permitted to observe.
2. **Hidden checks & scale scorer**: grades exported candidate branches on edge/boundary checks (`autonomy`) or all 14 `fixture-scale` scoring cases (`scale`) to detect **false claims** (`claimed && !correct`).
3. **Proof-carrying mutation verification (`swarm verify`)**: mutates changed production lines in `base..tip` (`--mutation-budget`, `--mutation-min-kill`, default 8 / 80%) and records kill rates and surviving mutants.
4. **Cross-model differential probing**: runs probe scripts (`bench/autonomy/experiments/disagree.py`) across all candidates that passed the public example to measure whether cross-model disagreements flag hidden failures.

## Commands

### Python and JavaScript comparison (P1, n=3 per model)

The opt-in `autonomy --goal-pack polyglot` benchmark uses a two-file payment
pipeline. Python resolves corrected events and emits ordered JSON. Node.js
consumes that exact stream and tracks balances and lows. The baseline passes
the public regression gate. The public example requires aggregation. Separate
hidden checks use fixed answers for each stage and the composed pipeline.
Differential probes compare candidates and do not determine correctness.

Run from the repository root with an existing `swarm` binary (or add
`--swarm /absolute/path/to/swarm`), Git, uv with Python 3.12+, Node.js 18+
on PATH and the usual gate sandbox (sandbox-exec on macOS or bwrap on Linux).
No npm packages are needed. Use fresh private output directories.

Offline dry-run with identical scripted solutions and synthetic token usage
for all cells, with no Codex calls or model performance evidence

```sh
uv run --offline --no-project python -B bench/model_matrix/run.py autonomy \
  /private/tmp/mm-p1-dry --goal-pack polyglot --dry-run --arms one --reps 3 \
  --models codex:gpt-6-luna@high codex:gpt-6.2-sol@high codex:gpt-6.1-terra@high
```

For a live run, set MODEL_1, MODEL_2 and MODEL_3 to supported model specs on your account.
This requires an authenticated Codex CLI and incurs model calls.
The uv offline flag applies only to Python environment resolution.

```sh
uv run --offline --no-project python -B bench/model_matrix/run.py autonomy \
  /private/tmp/mm-p1-live --goal-pack polyglot --live --arms one --reps 3 \
  --models "${MODEL_1:?}" "${MODEL_2:?}" "${MODEL_3:?}"
```

The fixture requires native sandbox mode for coordinator checks. The independent
grader and availability check use the gate wrapper separately. This avoids
nesting macOS sandboxes. Worker usage records stay in the worker's private
directory and are collected after the run.

Both commands check the baseline inside the sandbox. Live mode also probes
every requested fixed Codex cell, including on resume. Inspect
`availability.json` and `runtime-gate.log` for failures. A failed probe stops
the comparison before trials. Probe calls are separate from trial usage.
The three model names are example requests and may be unavailable on your
account. Choose supported specs explicitly. P1 excludes auto routing and
other providers because the availability probe supports concrete Codex cells.

Expect nine trial rows, three repetitions of the same task per model with
balanced order. Inspect `plan.json` for the seed, order and base, `rows.json`
for requested model and effort, dry-run and synthetic usage flags, scope,
checks, claim, correctness, time and metering, and `disagree.json` for probe
coverage. A completed probe cannot attest to the served model or effort,
so those fields remain null. Treat n=3 as descriptive only. Compare correct
counts out of three and report failed or unmetered calls alongside them.

### 1. Preflight check

```sh
uv run --offline --no-project python -B bench/model_matrix/run.py preflight --preset full
```

Add `--probe-models` to send a minimal read-only 1-turn probe to every concrete Codex cell, or `--json` for machine-readable output.

### 2. Offline dry-run (exercises all 4 V&V layers, zero model calls)

```sh
# Autonomy dry-run (M1 separable + M2 coupled Python fixtures)
uv run --offline --no-project python -B bench/model_matrix/run.py autonomy \
  /private/tmp/mm-dry-autonomy --preset smoke --dry-run --reps 1

# Scale dry-run (12-task fixture-scale via mock_runner.sh + effort-scaled synthetic tokens)
uv run --offline --no-project python -B bench/model_matrix/run.py scale \
  /private/tmp/mm-dry-scale --preset smoke --dry-run --reps 1

# Combined autonomy + scale report
uv run --offline --no-project python -B bench/model_matrix/run.py all \
  /private/tmp/mm-dry-all --preset full --dry-run --reps 1
```

### 3. Live runs

H1 uses the pinned revision's `task_completed` semantics. In its missing-row
case, slot 0 (`no_changes`) is complete. Slot 3 is blocked through slot 2 by
quarantined slot 1. Runs made with the earlier expectation of `[1]` need
their saved submissions checked again before comparing solve rates.

```sh
# Hard task pack (H1 discovery + H2 adversarial parser + H3 code-and-test + H4 restraint/repair)
uv run --offline --no-project python -B bench/model_matrix/run.py autonomy \
  /private/tmp/mm-live-hard --goal-pack hard --preset full --arms one --reps 3

# Standard Autonomy matrix on Swarmspace goals
uv run --offline --no-project python -B bench/model_matrix/run.py autonomy \
  /private/tmp/mm-live-autonomy --preset full --arms one --goals W1,W2,W3,W4,W5,W6 --reps 3

# Scale matrix on 12-task fixture-scale
uv run --offline --no-project python -B bench/model_matrix/run.py scale \
  /private/tmp/mm-live-scale --preset full --reps 1
```

Pass `--pricing path/to/pricing.json` to override per-1M USD token rates (`input_per_m`, `cached_per_m`, `output_per_m`) used in Pareto, Oracle-Gap, and cost reporting.

### 4. Re-render a saved report and dashboard offline

```sh
uv run --offline --no-project python -B bench/model_matrix/run.py report \
  /private/tmp/mm-dry-all
```

## Outputs and Tests

Each run writes a frozen `plan.json` (refusing to resume if the binary, harness, or policy changed), `rows.json`, `summary.json`, `report.md`, `dashboard.html` (self-contained interactive Pareto/heatmap/inspector dashboard), and (for autonomy) `disagree.json`.

The report includes:
- 95% Wilson CI, p90 latency, first-pass vs repair recovery, and per-model estimated USD cost
- **Oracle-Gap & Routing Regret** comparing `auto:*` against the ex-post cheapest passing fixed cell and always-best fixed baseline
- **Failure Taxonomy & Diff Hygiene** (`false_claim`, `missed_hidden_edge`, `example_failed`, `gate_regression`, `scope_drift`, `timeout_or_budget`, `unmetered_or_crash`)
- **Per-Goal × Cell Matrix** and worker-test mutation proofs (`H1`, `H3`, `H4` run `swarm verify` directly against worker-authored tests)

Run the unit tests offline:

```sh
uv run --offline --no-project python -B -m unittest discover -s bench/model_matrix -p "test_*.py"
```
