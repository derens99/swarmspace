# Matched four-call repairs on all 20 Boltons issues

## Question and scoring

Does the improvement in the [three-issue pilot](../luna-challenge/README.md)
carry over to the full [Boltons backlog](../../../real-repo/boltons.json)?
The primary outcome is a complete fix. The selected patch must pass the
existing suite, the public example and every withheld case for the issue,
and stay within both limits. An incomplete run earns no fix. Evaluate
every task once per arm, including tasks that produced no accepted patch.
Also report the 17 additions separately from the three pilot tasks.
B03, B05 and B18 are fresh runs.

An issue is the unit of comparison. A tie means both arms solved the
issue or neither did. The two-sided exact paired sign test uses only
discordant pairs, with equal probability for either direction under the
null. This is descriptive evidence from one run on one backlog. Some
issues touch the same module. A count of generated inputs or pytest
parameterizations is not a sample of independent engineering tasks.

The secondary measures are withheld cases passed, public examples,
regressions, generated cases passed, acceptance decisions, wall time
and metered usage. We score the first ordinary submission separately
as a lower-budget reference. Its time covers only the first model
session. A command's acceptance decision uses the evidence available
to that command. Compare both selected patches with the same independent
grader, including patches the command rejected. An accepted patch that
misses a withheld case is a false positive for this benchmark.

## What stayed fixed

- The base is `1d525271754ed7aea7f2347ed16ddbcedb1097a3`. The
  [public requests](../../2026-12-16/backlog/requests_public.py), examples
  and file lists come from the earlier backlog. Start fresh from that
  base with an empty Swarm home per arm and task. Do not carry fixes or
  failure memory between tasks. B12 needs both the standalone dictionary
  and its copy in the URL module. Both arms get both files together.
- Use GPT-6 Luna medium with four ephemeral Codex sessions per arm and
  task. Each session has a 180-second limit, restricted file access,
  web search off and no delegation. The coordinator has a 360-second
  wall deadline. Charge 10 units per fresh input token, one per cached
  input token, and 50 per output token. The identical limit of 4,000,000
  units per arm and task is a scoring cutoff, checked after metering.
  No unused allowance transfers. Actual token counts can differ.
- For comparison with earlier reports, divide units by 100,000,000 to
  estimate dollars at the [fixed benchmark rates](../luna-width/protocol.md).
  This excludes local computation, adapter development and independent
  grading. It is not an invoice.
- Use the same debug binary in both arms. Run in ascending issue order.
  Alternate the first arm, starting with ordinary on odd IDs. Run trials
  serially. Measure from command launch through patch selection. Exclude
  environment setup, repository preparation and later grading.
- Each candidate runs the same existing-test gate across all affected
  modules and its public example. The gate uses the 340 existing pytest
  cases and five deselections from the width study. The held-out groups
  expand to 45 cases. No withheld test result goes back to the workers.
  The historical exclusion of the unbounded wrong-direction range case
  stays in place.

## Where the arms differ

Ordinary Luna implements the task and then reviews it three times
sequentially. The coordinator seeds each review with the latest
passing implementation if available and supplies gate feedback.
Challenge spends three calls concurrently on two editors with different
emphases and a read-only property author. Its fourth call is a synthesis
with both diffs and examples of observed failures. Two fresh executions
of each generated batch check replay stability. Gate success takes
priority over fewer generated failures. A tie or a newly failing
verified case keeps the stronger initial patch. See the
[command guide](../../../../docs/challenge.md).

The [adapters](../../../protocols/boltons_probe.py) use the public task
contracts, independent expected results and standard-library behavior
where applicable. The three pilot adapters are reused. The other 17 are
new. The challenge arm gets explicit coordinate descriptions and
counterexamples. This measures the complete intervention, including the
task-specific work of designing those adapters. It cannot isolate
the effects of concurrency, property authorship or synthesis.

A local grid runs even without a valid property proposal. The current
build counts distinct inputs across overlapping grids. During setup we
checked sample grids against the unmodified base and upstream references.
We allowed small floating-point rounding differences in B07 while still
checking length and direction. Exact normalized rendering on B03 and
short headers on B06 can fail on the upstream reference. Generated
results are diagnostic. They do not define a complete fix.

## Independent grading

Freeze submissions, hashes and meters for all 40 trials first. The live
grader reconstructs each candidate from the pinned source in a disposable
export, applies its coordinator-produced diff, verifies each approved
file's SHA-256 and rechecks it after scoring. Within one task, identical
file contents reuse a score. Recheck the base and reference for each
issue. Ordinary candidates get the identical generated inputs from their
paired challenge arm only at this stage. A missing challenge batch has
no generated score. Counts for the existing suite repeat the same gate
on different patches.

The archive omits private test sources, checkout paths, raw model output
and credentials. In the pass patterns, the three letters correspond to A,
B and synthesis in that order. Each letter records whether the observed
result matched the adapter's expectation. Two different failures can have
different observations. Resolved disagreements count selected answers
matching the independent expectation, including cases where one editor
already had the right answer.

## Reproduction

From the Swarmspace root, recompute the tables from the archive without
running any model or candidate code.

```sh
uv run --offline --no-project python -B bench/results/2026-12-18/luna-challenge20/audit.py
```

For live runs on macOS use a signed-in Codex CLI with
`CODEX_APP_RUNTIME_CLI_PATH` set. Set `base_repo` to the base-only repository
and `controls` to the prepared directory with `base`, `original`, `grader`
and `reference` from the [width study](../luna-width/protocol.md).
Use absolute paths. The live commands spend model tokens. Keep other
test suites idle. Reusing a run directory checks the plan and preserves
completed trials.

```sh
set -eu
out=$(mktemp -d /private/tmp/challenge20.XXXXXXXX)
export SWARM_HOME="$out/home" UV_CACHE_DIR="$out/cache"
mkdir "$SWARM_HOME"
uv venv --python 3.12 "$out/env"
uv pip install --python "$out/env/bin/python" pytest==8.4.2
cargo build --locked --bin swarm
cp target/debug/swarm "$out/swarm"
uv run --offline --no-project python -B bench/protocols/luna_challenge20.py "$out" "$base_repo" "$controls"
uv run --offline --no-project python -B bench/results/2026-12-18/luna-challenge20/audit.py --grade "$out" "$controls"
```

The live grader writes `$out/results.json`. Its frozen plan records
the binary, harness and control digests. The offline audit checks meter
arithmetic, per-candidate scores, role counts and pair completeness.
Regrading actual patches requires the private run directory.
