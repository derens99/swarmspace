# Independent experiments on the Luna workload

## Grading

Use the [previous six historical issues and controls](../collective/protocol.md),
Boltons commit `1d525271754ed7aea7f2347ed16ddbcedb1097a3`,
Codex CLI `0.178.0-alpha.5`, `gpt-6-luna` at medium reasoning and Python
3.12 with pytest 8.4.2 on macOS. Before any model calls, all six public
checks and all six upstream regression groups failed on the base and
passed on the reference. The project gate passed on both. The driver
starts from that base every time, with no shared patches or memory.

The controller grades frozen commits. An issue requires the public
example, all its withheld regression tests, valid edit scope and the
project gate. A submission must be within 360 seconds and 4 million
weighted units. Each focused run has its own limits. Its gate still
covers the same project tests. The first and final submissions are graded
**after** the entire attempt, with no private grade sent to any worker.
If no repair runs, the grades cover the same commit twice. Individual
test counts show partial progress. They do not count as complete issues.

All configurations give editors the same public requirements and
examples. The editor's public test helper includes test identifiers in
pytest deselection arguments, as in the original benchmark. The private
test bodies and reference tree are inaccessible to the sandboxed agents.
The experiment authors have read-only access to the candidate in separate
checkouts and no access to the editor's gate script or private tests.
Project checks have their own sandbox wrapper. The temporary repository
turns off nested Swarmspace sandboxing to allow the Codex sandbox on macOS.

## Four roles

All live trials use `--max-tasks 1 --jobs 4` with an `experiment` policy.
The job setting is a ceiling. Peak model concurrency is two. The sequence is

1. One editor implements the assigned issues.
2. Two independent reviewers inspect the combined candidate. One tests
   overlooked clauses, the other tests callers and invariants. They submit
   Python assertions in policy order. Either reviewer can abstain.
3. The coordinator replays submitted probes via the trusted
   [macOS executor](../../../protocols/isolated_probe.py). The executor
   applies a deny-by-default sandbox before reading stdin, with read
   access to Python, system libraries and the package, a private temporary
   directory and CPU and file-size limits. The coordinator also enforces
   a wall-clock limit. Invalid syntax, missing assertions and selected
   harness failures are errors. Other exceptions including assertion
   failures can trigger a second replay. A failing test can have a false
   premise even when it fails twice.
4. A public failure or repeatable probe failure activates a single repair
   agent. That agent sees scoped diagnostics and the failing test as
   untrusted data. The coordinator reruns the same probes on the result.
   Trusted policy checks determine the goal verdict. The held-out grade
   is independent of both the probes and the policy verdict.

After grading, the archive script separately runs generated probes on the
reference. This measures how often a proposed test would also reject an
upstream solution. A reference failure is evidence of possible disagreement
about the intended behavior. It does not prove the probe wrong. The
reference is never used to filter tests for repair.

## Sequence and limitations

- The first six-issue batch finished. In the second batch a reviewer
  returned an empty array. Strict validation aborted after three metered
  calls. The coordinator now discards a malformed response in full and
  retains its peer's independent submission. A fresh batch replaced the
  interrupted attempt. We include the interrupted usage in total spend
  and omit that attempt from the completed-batch average.
- Between batches we tested each historically unsolved issue on its own
  (`focused-4`). The editor's example command names the assigned issue
  directly. The same six-issue gate runs. The first two focused trials
  yielded no usable probes, including one over the byte limit.
- A second exploratory round (`challenge-4`) explicitly requests a
  compact test even for apparently correct behavior, suggests a smaller
  size than the enforced limit and grants each reviewer its own scratch
  space for local Python commands. It does not add issue-specific hints.
  The rounds are reported separately. They were developed in response
  to earlier results and are not independent randomized comparisons.
- In the repeat batch, one reviewer rejected correct backoff behavior
  and the other accepted it. Forwarding only failures led to a regression.
  We added passing evidence on disputed checks during the challenge round,
  before the table and spooled I/O runs. The final repair prompt additionally
  asks for an independent reproduction of each failure, even after public
  success. It asks agents to reject incorrect premises.
- The diagnostic replay (`replay-4` for the repeat batch and `retry-4`
  for individual challenge cases that reached repair) substitutes a
  recorded diff and recorded reviewer arrays for the first three model
  calls. The driver verifies matching Git tree IDs before reporting the
  result. The audit requires identical initial grades, replay outcomes,
  probe hashes and reference results. Only the new repair incurs additional
  model usage. The old calls are counted once in total spend. A rerun can
  change due to sampling alone. This comparison does not isolate the
  effect of the revised prompt.
- After B18 passed on replay, a single confirmation run (`18-confirm-4`)
  started over at the original base with fresh agents, the compact-test
  request and the revised repair instructions. It is a selected case.
  We report it separately from both original rounds.
- The original ordinary four-slot workflow used multiple editors. This
  experiment changes the division of labor. Its times measure delivery
  of a submission including coordination, checks and replay, excluding
  preparation and independent grading. These are small, local measurements.
  A repair triggered by both public and experimental tests cannot be
  attributed to the probes alone.

## Reproduce

For the offline report run the following in the workspace root.

```sh
uv run --offline --no-project python -B bench/results/2026-12-17/experiments/audit.py
```

For a fresh live run use the same external `base_repo` and `controls`
described in the [prior protocol](../collective/protocol.md#reproduction).
Keep all control files outside the working repo in a private temporary
folder. Use an authenticated Codex executable. Live runs incur model usage.
Run this sequence without other test suites on the machine.

```sh
cargo build --release --locked --bin swarm
out=$(mktemp -d /private/tmp/probe.XXXXXXXX)
uv venv --python 3.12 "$out/env"
uv pip install --python "$out/env/bin/python" pytest==8.4.2
export UV_CACHE_DIR="$out/cache" SWARM_HOME="$out/home"
export CODEX_APP_RUNTIME_CLI_PATH=/Applications/ChatGPT.app/Contents/Resources/codex-cli/bin/codex
uv run --offline --no-project python -B bench/protocols/collective.py \
  "$out" "$base_repo" "$controls" target/release/swarm \
  1-experiment-4 3-focused-4 5-focused-4 6-focused-4 18-focused-4 \
  3-experiment-4 3-challenge-4 5-challenge-4 6-challenge-4 18-challenge-4
```

For focused trials the numeric prefix selects the issue. For batch
trials it labels the repetition. The current build skips malformed
responses so the historical interruption is omitted from this recipe.
The archive mode of `audit.py` takes `--archive "$out" "$controls/reference"`.
It replaces the adjacent results file, so use a copy when preserving the
historical measurements. Only bounded outcomes, test identifiers, hashes
and usage are archived. No untrusted programs are executed in offline mode.

To repeat a repair, keep the live output folder and pass `3-replay-4`
to the same driver command. For a focused challenge with a repair, pass
its numeric issue ID followed by `-retry-4`. The final code already uses
the revised instructions, so fresh repeats measure variation under the
current prompt.
