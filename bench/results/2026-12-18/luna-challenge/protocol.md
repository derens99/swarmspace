# Matched Luna repair protocol

The question is whether two independent implementations, generated cases
and a repair informed by failures help on difficult single-file changes.
This is a pilot on three previously studied Boltons tasks. We chose them
for their clear input dimensions and independent ways to check behavior.
The adapters encode domain knowledge. They were written with awareness of
earlier results.

Each arm starts from `1d525271754ed7aea7f2347ed16ddbcedb1097a3` in a fresh
repository and Swarm home. All six trials use the same frozen debug binary
and the same public requirements and example per task. Each session uses
GPT-6 Luna at medium effort with the repository's ephemeral Codex CLI runner,
nested delegation and web search disabled. Only the assigned source file is
exported. The gate checks the three relevant existing test modules and the
public example. A passing gate outranks a failing gate.

| Run order | First arm | Second arm |
| --- | --- | --- |
| B03 traceback anchors | Ordinary | Challenge |
| B05 timezone folds | Challenge | Ordinary |
| B18 spooled streams | Ordinary | Challenge |

- Ordinary has one implementation and three sequential self-reviews. Each
  review can edit the latest passing implementation or the most recent
  attempt if none passed. The first submission is also scored as a
  one-call reference. Its time covers the model session alone.
- Challenge has two independent implementations and one property author
  running concurrently, followed by one synthesis. The author and synthesis
  see a description of the adapter's coordinates. Initial editors receive
  the same task as ordinary Luna with different implementation emphases.
  The coordinator generates a local boundary grid even without an author
  proposal. All three patches run twice against the same inputs in separate
  checkouts. A regression against the stronger initial patch disqualifies
  the synthesis. Ties keep the incumbent.
- The four-call arms use the same allowance of 360 wall seconds and
  4,000,000 weighted token units per task. A call is limited to 180 seconds.
  The cost limit is a scoring cutoff checked after the run. The meter
  charges 10 units per fresh input token, one per cached input token and
  50 per output token. Dividing units by 100,000,000 gives the
  [earlier benchmark's fixed dollar estimate](../luna-width/protocol.md).
  Actual usage can differ. These estimates exclude local CPU time, adapter
  development and grading. Wall times include the challenge command through
  selection and exclude initial repository setup and independent grading.
- The [adapters](../../../protocols/challenge_probe.py) compare normalized
  traceback round trips and stored offsets, time conversions against
  Python's zoneinfo, and stream behavior against lengths, slices and
  expected cursor positions. The normalized observation is `ok` on success
  or a bounded description on failure. Differences outside these observations
  are invisible. Generated cases can overlap in behavior.
- The [driver](../../../protocols/luna_challenge.py) freezes all candidates
  before grading. The [grader](audit.py) reconstitutes each candidate from
  the pinned source, checks its SHA-256, and scores it against existing,
  public, generated and withheld tests. The private checks never enter
  worker prompts or selection. It also scores the unchanged base and the
  upstream reference. Generated cases are shared with ordinary submissions
  only during grading. A complete independent fix passes the public
  example, existing suite and entire withheld group within budget. The
  challenge command has its own stricter generated-check condition.
  Report those outcomes separately.

## Development trials

Before freezing the comparison, a sandboxed gate could not create the
default uv cache. We moved the cache into the temporary run directory.
The first working B03 pair had 19 generated inputs and identical
observations from both implementations. Synthesis reduced 10 failures
to 7. B05 then stopped when its author returned an empty array. We added
the local boundary grid and invalid-proposal fallback, spread examples
across failure groups and restarted all pairs on one build. Those 12
development calls used 1,996,252 units (estimated $0.01996252), separate
from the comparison. No development patch seeded a measured run.

## Reproduction

The offline audit needs only this archive and the repository.

```sh
uv run --offline --no-project python -B bench/results/2026-12-18/luna-challenge/audit.py
```

For a live rerun, use a signed-in Codex CLI on macOS with
`CODEX_APP_RUNTIME_CLI_PATH` set. Use the base-only Boltons repository
and the qualified directory with `original`, `grader` and `reference` from
the [Luna width preparation](../luna-width/protocol.md). Set `base_repo`
and `controls` to those absolute paths. Each rerun spends model tokens.
Keep other test suites idle.

```sh
out=$(mktemp -d /private/tmp/luna-challenge.XXXXXXXX)
export SWARM_HOME="$out/home" UV_CACHE_DIR="$out/cache"
mkdir "$SWARM_HOME"
uv venv --python 3.12 "$out/env"
uv pip install --python "$out/env/bin/python" pytest==8.4.2
cargo build --locked --bin swarm
cp target/debug/swarm "$out/swarm"
uv run --offline --no-project python -B bench/protocols/luna_challenge.py "$out" "$base_repo" "$controls"
uv run --offline --no-project python -B bench/results/2026-12-18/luna-challenge/audit.py --grade "$out" "$controls"
```

The live grader writes `$out/results.json`. The offline audit uses
the archived copy. It checks counters and usage without running candidate
code. Replaying the actual patches needs the private run directory.
