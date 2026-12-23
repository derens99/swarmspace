# Local scripted benchmarks, December 18, 2026

Built from `a4631a1` on macOS arm64 with Rust 1.87.0, Git 2.53.0,
Python 3.14.10 via uv 0.13.9 and Node 25.6.1. Both experiments used the
debug CLI, local repositories and deterministic scripts. Model calls and
provider charges for these experiments were zero.

## Python and JavaScript

[Per-trial data](model-matrix.json) covers three fixed model labels with
three repetitions each. All nine trials edited both files, passed the
public and hidden checks and detected both injected defects. The producer
normalizes payments in Python. The JavaScript consumer computes balances.
The model labels select scripted cells with identical solutions. The usage
numbers are synthetic. No model served these requests, so these results
cannot rank models, estimate live costs or demonstrate a speed advantage.

## Three interdependent workers

[Paired trials](collaboration.json) record the verified tips, message event
metadata, three published modules and hidden checks. In each pair a producer
and reducer choose new field names. The reducer needs the producer's name
and the renderer needs the reducer's name. The queue gate only checks syntax.

| Mode | All three modules landed | Both handoffs acknowledged | All invoice checks passed |
| --- | ---: | ---: | ---: |
| Messages | 3/3 | 3/3 | 3/3 |
| Off | 3/3 | 0/3 | 0/3 |

The controls intentionally retained legacy field names. Their two broken
links show why the hidden checks matter. In the JSON a control's `passed`
field indicates that the expected failure was observed. The individual
`checks` fields show the actual behavior of the published code.

## Reproduce locally

Run these commands from the repository root with Git, uv, Node and the
platform sandbox installed. Use fresh output directories.

```sh
cargo build --locked -p swarm-cli
lab=$(mktemp -d)
export SWARM_HOME="$lab/home"
uv run --offline --no-project python -B bench/model_matrix/run.py autonomy \
  "$lab/matrix" --goal-pack polyglot --dry-run --arms one --reps 3 \
  --models codex:gpt-6-luna@high codex:gpt-6.2-sol@high codex:gpt-6.1-tera@high \
  --swarm "$PWD/target/debug/swarm"
uv run --offline --no-project python -B bench/protocols/interdependent_bench.py \
  --swarm-bin "$PWD/target/debug/swarm" --n 3 --output "$lab/collaboration.json"
```

The archive omits absolute scratch paths. Repetitions create new Git objects,
so commit IDs, timestamps and elapsed times will vary.
