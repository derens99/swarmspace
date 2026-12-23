# Breakthrough offline proof benchmark

Does each Swarmspace v0.3 mechanism actually catch the failure mode it was built
for, without calling a language model?

Six deterministic, before-vs-after experiments run against a real compiled
`swarm` binary and real Git repositories in isolated temporary directories
(`SWARM_HOME` stays inside the scratch folder; `~/.swarm` is never touched).
No model calls are made and the full suite takes under a minute.

## Run

Build `swarm`, run the fixture unit tests, then execute the six experiments:

```sh
cargo build --locked -p swarm-cli
uv run --offline --no-project python -B -m unittest discover -s bench/breakthrough
uv run --offline --no-project python -B bench/breakthrough/proof_bench.py \
  --swarm target/debug/swarm --out /tmp/swarm-v03-proof
```

`--out <dir>` writes both a Markdown summary (`report.md`) and raw JSON
(`results.json`). `--only exp1,exp4` runs a subset. `--work <dir>` or `--keep`
retains the scratch repositories and run logs; otherwise they are removed on
exit.

## What it measures

| Exp | Failure class | Baseline (Before) | v0.3 mechanism (After) |
| --- | --- | --- | --- |
| `exp1` | False `verified` on weak public tests (K1 `Int.min` overflow & boundary, S2 `.strip()` whitespace) | `swarm run` with mutation gate off accepts weakly tested code with 0 warnings | `swarm run --mutation-gate enforce --mutation-min-kill 100` and `swarm verify` reject weak code with exact `file:line` surviving mutants and accept once boundary tests reach 100% kill |
| `exp2` | Cross-file semantic write-skew across disjoint files (CAID signature mutation) | `swarm run --affected-tests` cherry-picks cleanly with 0 conflicts; mocked unit tests pass and ship a broken branch (`TypeError` on full suite) | `--ssi=escalate` detects the `compute_discount` symbol hazard and escalates to the full suite (blocking the break); `--ssi=strict` rejects immediately with a symbol-hazard diagnostic |
| `exp3` | Non-empty base (`\|base\| > 0`) merge conflicts | `--union=append-only` fails on trailing-comma enum/JSON extensions, reordered/overlapping imports, and JSON/TOML manifest KV additions (0/3 resolved) | `--union=structural` resolves all 3 structural classes cleanly without repair (3/3 resolved, syntax-verified) and leaves a genuine in-place semantic rewrite conflict untouched (0 false resolutions) |
| `exp4` | LLM planner token and latency tax on scoped goals (`W1`–`W6`) | Archived 4-goal LLM planner runs spent 440,268 (`luna-medium`) to 747,186 (`ablation-pilot`) weighted units | `swarm goal --auto-route --max-tasks 2 -- false` routes all 6 real Rust goals (`W1`–`W3` -> 2 parallel tasks; `W4`–`W6` -> 1 direct task) with 0 model calls and 0 planner units in milliseconds |
| `exp5` | Boundary crash hidden behind agreeing normal cases (K1 `Int.min`) | `swarm verify --compare bug fix` on 5 normal inputs reports 5/5 agreements and 0 disagreements | Including `--input -9223372036854775808` flags the exact exit-code mismatch (`1` vs `0`) and `OverflowError` crash |
| `exp6` | Unmapped causal `file -> test` coverage | 0 learned causal sensitivity edges before the run | `swarm run --mutation-gate report --memory-dir <tmp>` populates `<memory>/sensitivity.tsv` from killed mutants (`billing.py` and `shipping.py` -> exact failing `unittest` IDs), surfaced by `swarm memory` |

## Limits

- **Mechanism proof, not field frequency.** Experiments 1, 2, 3, 5, and 6 use
  small scripted fixtures constructed to exercise each exact v0.3 defense. They
  show the compiled CLI and runtime catch these classes end-to-end; they say
  nothing about how often real coding models trigger them on unseen
  repositories.
- **Scripted timing is not live throughput.** Scripted workers in `exp2` and
  `exp3` intentionally stagger completion (`1.5 s`) to fix landing order, just
  like `bench/planted/compare.py`. Wall times measure mechanism overhead, not
  model latency.
- **Experiment 4 compares against archived 4-goal runs.** The 0-unit static
  routing score covers all 6 Rust goals (`W1`–`W6`) against this repository's
  current `HEAD`, whereas the archived 440,268–747,186 weighted-unit figures
  come from the December 15 4-goal pilots (`bench/results/2026-12-15/luna-medium`
  and `bench/results/2026-12-15/ablation-pilot`). Static routing only applies
  when a goal names at least two tracked files; open-ended goals still fall
  back to the configured planner runner.
- **Mutation gate bounds.** A change with weak or equivalent mutations outside
  the operator table, or a test command that exits 0 unconditionally, is not
  magically rescued by `--mutation-gate`; the gate proves sensitivity only
  against the operators it applies to changed source lines.
