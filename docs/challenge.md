# Challenge a scoped fix

Use `swarm challenge` when two plausible fixes could pass the same example
and you can describe a family of inputs with an independent way to check
the answers. It writes a patch for review and leaves Git refs alone.

```sh
swarm challenge /work/parser /work/checks/policy.json /work/review-1 -- /work/bin/runner
```

The repository must have a committed HEAD. Keep the trusted policy, checks,
Swarm home and new output directory outside it. The runner reads instructions
on stdin and runs in a disposable checkout. It needs to handle both editing
and returning a JSON proposal on stdout. Each call gets 180 seconds.
Run workers with a restricted filesystem profile that excludes the coordinator,
other candidates, checks and memory. Use a gate wrapper that isolates test
code. The CLI creates separate checkouts and uses the configured gate wrapper.
It does not provide an OS security boundary or prevent a hostile implementation
from spoofing an in-process adapter.

## Policy

Here is a policy for a module that removes a common left margin while
preserving the position of a marker. Use absolute paths for external tools.

```json
{
  "repository": "/work/parser",
  "path": "parser.py",
  "task": "Return the zero-based marker column relative to the start of the source, ignoring any common left margin.",
  "mode": "challenge",
  "gate": "sh /work/checks/compatibility.sh",
  "wrapper": "sh /work/checks/sandbox.sh",
  "domain": "Common left margin and marker column, both in spaces. Observe the parsed column.",
  "max": [12, 31],
  "probe": "PYTHONPATH=$PWD uv run --offline --no-project python -B /work/checks/observe.py",
  "exhaustive": true
}
```

The adapter for a function `parser.column(source, marker)` could look like this.

```python
import json
import sys
from parser import column

for margin, offset in json.load(sys.stdin):
    source = " " * margin + "x" * 32
    marker = " " * (margin + offset) + "^"
    try:
        result = str(column(source, marker))
    except ValueError as error:
        result = f"ValueError {error}"
    print(json.dumps([[margin, offset], str(offset), result]))
```

- Give `path` as a string or a list of one to eight distinct repository-relative
  file names. For example, use `"path": ["parser.py", "compat/parser.py"]`
  when both implementations need the same fix. Each file must be tracked,
  regular, non-executable UTF-8 text of at most 1 MiB. The coordinator transfers
  the listed files together and discards edits to all other files. With multiple
  files, `path` and the candidate's `sha256` are arrays in policy order.
  A single file keeps the original string fields. The policy is limited to 64 KiB.
  Task, domain and command strings are single lines.
- `gate` checks existing behavior and public examples. Exit 0 for pass or 1
  for a failed assertion. Other statuses stop the run. `wrapper` defaults
  to the project's gate wrapper. Each command gets 60 seconds.
- `max` gives inclusive upper bounds for one to eight nonnegative integer
  coordinates up to 65535. The adapter assigns them meaning. A coordinate
  can select a string, encoding, operation sequence or syntax tree shape.
- The adapter receives the sorted, deduplicated JSON array of cases via stdin.
  Print one JSON array `[case, expected, observed]` per line, in order.
  Use strings for both values or `null` for an unknown expectation. Exit 0
  even on observed mismatches. Missing, extra or reordered rows, changing
  expectations, unstable replays, rows over 4 KiB and output over 4 MiB stop
  the run. Keep expectations independent of the candidate. Only emit
  diagnostics that can safely appear in model prompts and local records.
- `exhaustive` defaults to false. When true the entire declared domain must
  fit in 4,096 cases. `domain_verified` requires every case to have a known
  answer and pass, together with the gate. This is bounded enumeration.
  It cannot prove the adapter correct or cover inputs outside that domain.

## Where the evidence comes from

Two editors work independently on the same base. A third worker proposes
invariants and grids of inputs. For the example above, a valid reply is

```json
[["Left margin preserves the column", [[0, 1, 4, 12], [0, 9, 31]], 0]]
```

The final integer names the axis to vary. Each combination is paired with
the first value on that axis while other coordinates stay fixed. Swarm
accepts 1–8 grids, 1–64 distinct values per dimension and up to 4,096
distinct combinations across all grids. The chosen axis must vary. A malformed proposal
sets `author_valid` to false. Local checks continue.

Swarm also generates a grid with up to 2,048 combinations using endpoints,
neighbors and subdivisions. For each axis it tests whether changing that
coordinate preserves the observation. Only pairs with equal known
expectations support that particular invariant. Other pairs still contribute
individual observations. In this example changing the margin should preserve
the answer, while changing the column usually should change it.

Each candidate gets the gate and two independent executions of the same
batch. The fourth worker starts from the stronger candidate, with gate
success taking priority over fewer known failures. It receives both bounded
diffs, the property results and examples of both shared and distinct
failures. The prompt focuses on complementary behavior, common failures or
a compatibility audit according to the evidence. Swarm retests the result
and retains the incumbent on a tie or a newly failing verified case.

## Read the result

Open `summary.json` first. It includes the pinned base, selected role, gate,
case counts, unresolved assumptions, disagreements, regressions and per-law
results. `properties.json` records the validated proposal. `evidence.json`
lists the expectation and observations in candidate order A, B, synthesis.
Filter for `expected == null` to inspect unverified cases. Differences introduced by
the synthesis count even when A and B agree. A disagreement counts as resolved only when the selected answer matches a known expectation.
Agreement can still be wrong.

The command returns success for a green gate with at least one known case,
no known failures and no unresolved disagreement. Unknown agreements remain
visible and block acceptance when `exhaustive` is true. A completed failed run still writes `selected.patch` for diagnosis.
Check `accepted` before using it. No patch is applied automatically.

With the same repository and policy, Swarm replays up to 256 previously
failing inputs from `$SWARM_HOME/goals/challenge` (normally under `~/.swarm`).
It stores candidate hashes, roles and outcomes with those inputs. It always
recomputes expectations. The cache is bounded per policy and concurrent
writers can replace one another's records.

For an equal-call control use `"mode": "ordinary"` with just repository,
path, task, gate and optional wrapper. One editor and three sequential
self-reviews use only gate feedback. Each review starts at the latest
passing submission when available. Success in this mode means the public
gate passed. The [Boltons replay](../bench/results/2026-12-18/autonomous-correctness/README.md)
shows a shared failure that neither public example detected.
The [20-task Luna comparison](../bench/results/2026-12-18/luna-challenge20/README.md)
independently grades both approaches, including fresh runs of the
[three pilot tasks](../bench/results/2026-12-18/luna-challenge/README.md).
