# Maintenance and retry rehearsals

All three workflows reproduced both reference Git trees after an injected
first-attempt failure. Each passed 60 of 60 seeded repairs on macOS arm64.
These runs apply predetermined patches. They exercise dispatch, rollback,
retry, integration and grading. They provide no estimate of model speed,
cost or developer time saved.

| Backlog | Verified per workflow | Solo calls | Script calls | Queue calls |
| --- | ---: | ---: | ---: | ---: |
| PyDash | 30/30 | 1 + 1 | 30 + 1 | 6 + 6 |
| Underscore | 30/30 | 1 + 1 | 29 + 3 | 12 + 2 |
| NetworkX diagnostic | 1/1 | 1 + 1 | 1 + 1 | 1 + 1 |

Calls show first attempts plus retries. The PyDash queue retried each of
the six members of one unfinished group. The final commit passed 3,594
tests in the selected upstream modules. Underscore used 30 selected QUnit
tests against source modules. Every counted repair also passed its public,
withheld and independent checks. Repeated treatments cover the same defects.

The [NetworkX diagnostic](euler.json) is separate. A seeded null-graph
bug passed the public cycle example. The upstream empty-graph test caught
the failure in the retry window. Each workflow received the failing public
selector, applied the known fix and passed 34 final upstream tests. This
shows the check can surface the failure in time. A live worker must still
interpret it and find a correct repair.

## One unnecessary retry

The first script run rejected the reference patch for `object` even though
its direct example passed. The upstream test also checks a round trip
through `pairs`, which was still broken at that point. The same patch
passed on retry. Inspection also found `range` calls in the upstream
`min` and `max` tests. The corrected schedule orders all three tests
after their dependencies.

The [Underscore rerun](js-rerun.json) uses `8dde13413611` and a fresh
qualification. The script accepted `object` on the first attempt, leaving
two retries for the injected failure and its dependent task. The queue
used 14 initial calls and two retries. Solo used one call and one retry.
Each workflow reproduced the reference tree and passed all 30 repairs.
Count these issues only once across the two runs. Current instructions reproduce the corrected order. To inspect the
original order use the fixtures at `2e41510`.

## Reproduction

The [first replay](maintenance.json) used a CLI and checkout helper built
at `bfb83b3`, the fixtures at `2e41510`, Python 3.12.16 and Node 25.6.1.
The archives include plan and trial records, qualification fingerprints,
the expected trees, per-issue grades and binary hashes. They exclude raw
logs, prompts, patches and local paths. Review minutes were unmeasured.
Use the [rehearsal commands](../../../campaign/README.md#maintenance-and-retry-rehearsals)
with a fresh directory for each workload. To inspect an archived run from
the repository root, use

```sh
archive=bench/results/2026-12-23/roadmap-replay
uv run --offline --no-project python -B bench/campaign/report.py "$archive/maintenance.json"
uv run --offline --no-project python -B bench/campaign/report.py "$archive/euler.json"
```

## Planted integration regressions

The [candidate results](planted.json) cover all ten variants in the
[scripted integration benchmark](../../../planted/README.md). On
`8dde13413611`, Swarmspace stopped all seven regressions. In the four
breaker-last cases the queue accepted each individual change. The
final-commit replay caught the damaged requirement and the report named
the affected task. In the three reverse-order cases an individual task
failed earlier. All three compatible controls merged with passing checks,
giving zero false stops on this fixture.

These are isolated scratch repositories. The test scores `main` after
the run. When publication stops, that branch still has the base tree, so
a missing feature in the `main.accept` fields is expected. The earlier
[worktree comparison](../../2026-12-14/planted-regressions/README.md)
documents the baseline. Only the candidate arm was rerun here.

To repeat the candidate arm from the root after building the desired CLI,
use a fresh temporary directory.

```sh
PYTHONPATH=$PWD/bench/planted uv run --offline --no-project python -B - <<'PY'
from pathlib import Path
from tempfile import TemporaryDirectory
from compare import run_case, variants

with TemporaryDirectory() as work:
    for case in variants():
        row = run_case("candidate", Path("target/release/swarm").resolve(), case, Path(work))
        print(row["case"], row["outcome"])
        assert row["outcome"] == ("stopped" if case["planted"] else "merged")
        if row["order"] == "breaker last":
            assert row["report_names_task"]
PY
```
