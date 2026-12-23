# Measuring parallel Luna teams

## Question and workload

How much correct work can a team deliver on one review branch when the
number of concurrent sessions changes? We used the 20 historical
[Boltons maintenance requests](../../2026-12-16/backlog/requests_public.py)
and the [pinned upstream case list](../../../real-repo/boltons.json) from
the earlier backlog study. Every run started from commit
`1d525271754ed7aea7f2347ed16ddbcedb1097a3` with all 20 requests. Neither
the earlier partial patches nor the traceback diagnostic were supplied.

The base and reference each passed 340 existing tests in affected modules.
Five existing cases superseded by upstream changes were deselected. Every
public example and every withheld group failed on the base and passed
on the reference. The 39 upstream node selections expand to 45 pytest
cases including parameterized cases. The earlier exclusion of an
unbounded wrong-direction range test remains in place.

## Dispatch

Each main run has as many runnable tasks as worker slots, with
one fresh Codex session per task. There are no dependency barriers,
extra planner calls, automatic repairs, nested agents or spawned tasks.
All workers use GPT-6 Luna at medium reasoning effort, the same instructions
and their assigned requirements and examples. A helper can run public
examples in the worker checkout. The queue tests existing behavior before
accepting a worker's patch. Public examples are scored independently on the
finished branch. A failure in one example therefore need not discard
unrelated working edits.

| Sessions | Issues per session |
| ---: | --- |
| 1 | 20 |
| 3 | 6, 7, 7 |
| 5 | 4 each |
| 10 | One single, eight pairs and one triple |
| 20 | 1 each |

The fixed [partition](../../../protocols/luna_width.py) keeps related
changes to a file together through ten workers. At 20, some independent
sessions edit the same modules. The queue integrates these edits on a
single branch. The partition changes both task size and the number of
patches that can pass or fail separately. This measures the whole team
configuration. It cannot separate a smaller prompt, greater total model
usage and finer-grained patch rejection from the effect of concurrency.

Round one ran 3, 10, 1, 20, 5. Round two reversed the order. Runs were
serial with parallel workers inside each run. We preserved the first solo
session, which stopped without using a tool because it interpreted a
filesystem restriction as blocking its checkout. We scheduled two extra
solo sessions after observing that early exit but before any submissions
were graded. They use the same prompt, permissions and limits. They are
shown separately and never replace an original run.

After the two extra solo attempts and while grading the original runs,
we added a scheduling control. Two more runs use exactly the three
assignments from the three-worker team with `--jobs 1`. Three distinct
sessions run in sequence. This holds the task split and number of
sessions fixed. Later sessions may see earlier landed work and model
outputs vary between runs. The control ran last, outside the reversed
order. In the archive `width` identifies the partition and also gives
the slot count unless a row explicitly provides `jobs`.

## Conditions

The measured release binary was built from local Swarmspace `044a0d8`.
The machine ran macOS with 16 GiB RAM and 10 logical CPUs. The driver
uses Codex CLI 0.179.0-alpha.5.1, Python 3.12 and pytest 8.4.2. Sessions
use private checkouts, an explicit filesystem profile and no web search.
Coordinator checks use the project's gate wrapper. The macOS runner
supplies its own sandbox to avoid nesting profiles. New runs use a fresh
Swarm home, no warm slots, build broker, memory, automatic merge or
governor throttling. All arms enable task mail and notes. No turn is
required to use them. Service load, cache reuse and local resource
pressure can vary. This is a stress test of fixed team sizes on this
machine, not a recommended operating limit.

## Measurements

- **Correctness** counts issues on the final verified tip with a passing
  public example, all selected upstream cases passing and no regression
  in the common gate. We recheck the review ref, changed file allowlist,
  object IDs, regular file modes and size limits before exporting source.
  We count remaining correct issues on a partial branch when another
  patch was rejected. A no-op consumes time and tokens and earns no fixes.
  Nothing is graded from a worker's claim of completion.
- **Time** runs from launching Swarm through its return, including the
  baseline, workspace setup, model sessions, queue checks, integration
  and publication to the disposable local review branch. Setup of the
  harness, private repository and task files comes before this clock.
  Independent grading runs only once all submissions are frozen. Its
  duration is recorded separately. Limits are 360 seconds per worker,
  60 per queue check and 480 per run. Throughput is all verified fixes
  divided by total run minutes. Returning an empty branch quickly can
  depress mean elapsed time without improving throughput.
- **Overlap** uses monotonic start and end times around each metered
  Codex invocation. Peak counts simultaneously open sessions. Average
  concurrency is summed session seconds divided by run duration.
  Intervals include tool activity, process overhead and provider waits.
  They cannot show simultaneous model inference on provider hardware.
- **Cost** uses the [same fixed token estimates](../../2026-12-17/validation/protocol.md)
  as the earlier Luna experiments. Fresh input, cached input and output
  cost $0.10, $0.01 and $0.50 per million tokens respectively. Cached
  input is part of total input. All sessions count, including failed,
  rejected and empty submissions. Divide the sum of the estimates by
  the sum of complete issue fixes at that width. Zero solves leave this
  ratio undefined. These figures exclude local compute and do not measure billing.

The two rounds reuse the same issues. They describe variation on one
repository and cannot establish general win rates or equal-budget model
capability.

## Reproduction

Run the offline audit from the Swarmspace root. It checks the archived
records and recomputes the tables without executing any model output.

```sh
uv run --offline --no-project python -B bench/results/2026-12-18/luna-width/audit.py
```

Live reruns use a signed-in Codex CLI on macOS and spend model tokens.
Set `base_repo` to an absolute path to a repository containing just the
Boltons base and its ancestors. Set `history` to an independent, private
upstream repository containing all revisions in the case list. Keep both
outside the worker checkouts. Build the reference and withheld tests with
the [backlog qualifier](../../2026-12-16/backlog/project.py). Running the
qualifier again is optional if its private output is already available.

```sh
set -eu
out=$(mktemp -d /private/tmp/luna-width.XXXXXXXX)
export SWARM_HOME="$out/home" UV_CACHE_DIR="$out/cache"
mkdir "$SWARM_HOME"
uv venv --python 3.12 "$out/env"
uv pip install --python "$out/env/bin/python" pytest==8.4.2
export CODEX_APP_RUNTIME_CLI_PATH=/Applications/ChatGPT.app/Contents/Resources/codex-cli/bin/codex
cargo build --release --locked --bin swarm
cp target/release/swarm "$out/swarm"
controls="$out/qualified"
uv run --offline --no-project python -B - "$controls" "$base_repo" "$history" "$out/env/bin/python" <<'PY'
from pathlib import Path
import sys
sys.path.insert(0, "bench/results/2026-12-16/backlog")
import project
project.qualify(*map(Path, sys.argv[1:]))
PY
uv run --offline --no-project python -B bench/protocols/luna_width.py "$out" "$base_repo" "$controls"
uv run --offline --no-project python -B bench/protocols/luna_width.py "$out" "$base_repo" "$controls" solo-check
uv run --offline --no-project python -B bench/protocols/luna_width.py "$out" "$base_repo" "$controls" serial-check
uv run --offline --no-project python -B bench/results/2026-12-18/luna-width/audit.py --grade "$out"
```

The live grader writes `$out/results.json`. The archive contains plan and
control data, source object IDs, task file hashes, session intervals,
token counts, queue outcomes and per-issue scores. The offline audit
recreates task files and verifies their hashes across repetitions and
the serial control. Private checkouts, credentials, raw session
logs, reference patches and withheld source are excluded. Rechecking the
code itself requires the private run directory. If the primary and solo
trials were already graded, `--grade-serial` checks that those frozen
records still match, then grades and appends only the scheduling control.
