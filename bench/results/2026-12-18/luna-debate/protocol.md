# Does peer challenge improve Luna repairs?

## Starting points

The [earlier parallel runs](../luna-width/README.md) missed B03 (traceback
anchors), B06 (table formatting) and B18 (spooled streams) at every width.
For each of those issues, take the changed module from each 20-worker
verified tip. Apply its [recorded diff](seeds.json) to Boltons
`1d525271754ed7aea7f2347ed16ddbcedb1097a3` and verify the Git blob ID
against the original archive. Use the base versions of all other files.
These are six partial implementations from three distinct problems.
Every one passed the public example and still missed upstream cases.
The two starting points for an issue can have different defects.

Every condition gets the same [original request and example](../../2026-12-16/backlog/requests_public.py)
for a given issue, without the reference implementation, previous
diagnostics, withheld tests or their results. Judge new repairs relative
to the same starting code. These are selected hard cases with scope for
improvement. The earlier backlog scores are not the control.

## What changes between teams

One editor owns the final code. With one agent the editor inspects and
challenges the existing implementation alone. With N agents there are
N−1 additional engineers. Each gets the same relevant source excerpts,
a distinct review focus and a request for a concrete counterexample and
replacement logic. Engineers first propose fixes independently. Then
each evaluates a proposed solution, defending, amending or rejecting it
and describing what the editor should implement.

- **Self-review** gives the engineer its own proposal to challenge.
- **Peer challenge** gives it a teammate's proposal to challenge alongside
  its original idea. The first two engineers challenge each other, the
  next two do the same and so on. At ten agents there are nine engineers.
  The ninth evaluates the first. The remaining ten engineers in the
  largest panel form five more pairs. All assignments stay inside the
  corresponding team.

Each editor gets the original proposals and the corresponding reviews
in engineer order, with explicit authorship and review targets. The
editor can reject advice, check the source, edit the target module and
run the public example and its own probes. It receives no scores.
The editor instructions are identical across teams. Reviewers reason
from excerpts without executing tests. Only the editor submits code.

Team size counts roles. The [driver](../../../protocols/luna_debate.py)
uses fresh, ephemeral GPT-6 Luna calls at medium effort, with role
continuity via explicit messages. Each engineer uses two calls and
the editor uses one. For example, the 20-agent workflow would use
39 calls on its own. The matched arms have equal call counts, with
potential differences in token counts and effort. These are staged
workflows. The experiment measures final correctness, not execution
speed at different concurrency limits.

For each seed we generate a single pool of 19 proposals, then 19
self-reviews and 19 peer challenges. Smaller teams use prefixes of
this pool. Shared proposals prevent a different initial idea from
deciding a paired comparison. No later review can affect a smaller
team. The two arms share a single solo baseline. The nine editor calls
per seed are fresh and separate. In all, this schedules 6 × (19 + 19
+ 19 + 9) = 396 calls for 54 final submissions. The first three seeds
use self-review before peer challenge. The second three reverse issue
order, review order and editor launch order. Review calls within each
stage run concurrently, as do the nine independent editors per seed.

## Evidence and grading

The archive includes proposal and review text as delivered (up to 1,100
characters each), editor input hashes, candidate diffs against the
seeds, output hashes, token records, failed case IDs and regression
counts. Treat model outputs as untrusted data. Review verdicts are labels
only. A failed request contributes an explicit missing response. We keep
the slot in its original position and also report a comparison dropping
any pair missing a contribution on either side.

All submissions freeze before grading. Each grader export starts from
the seed. Only the designated regular Python file is copied from the
editor's source export, through no-follow descriptors with file size and
link checks. No worker-supplied tests can enter the suite. Checks use the
project's gate wrapper. The grader checks the base and reference, verifies
the prior grader hashes and rechecks each unedited seed in isolation.

A complete fix passes the public example, all selected upstream tests for
the issue and 340 existing tests. We use the previous five deselections
for superseded behavior. Across the six submissions per condition there
are 24 withheld case executions, two for each traceback repair, four
for each table repair and six for each streams repair. We track gained
and lost cases separately. The primary measurement gives equal weight to
each repair, irrespective of test count. A change that breaks existing
behavior cannot count as a full fix.

One B18 submission prevented pytest from collecting the suite. We added
an explicit grading rule after observing this failure, then reran grading
on the same frozen submissions. When collection and the public example
fail, a confirmed source syntax error earns zero case credit. Its
`regressions` value is null, since no test count was available. Other
unexpected collection errors still stop the audit.

Within each width, count pairs where only peer challenge succeeds, only
self-review succeeds or both have the same binary outcome. Compare each
width to solo separately. Do not treat six correlated seeds reused
across widths as 54 independent samples. No repeated sampling per editor
condition or equal-token allocation was attempted.

## Reproduction

Run the offline audit from the repository root. It verifies membership,
input hashes, usage flags, case identities, pairing and scores without
executing the archived submissions.

```sh
uv run --offline --no-project python -B bench/results/2026-12-18/luna-debate/audit.py
```

The live study used macOS, Codex CLI 0.179.0-alpha.5.1 and Python
3.12.16. Live runs use a signed-in CLI and spend model tokens. Set
`base_repo` and `controls` as described in the [prior reproduction
guide](../luna-width/protocol.md#reproduction), including the private
upstream grader and reference. Keep those outside the writable editor
trees. The benchmark uses non-Git package exports and does not publish
or merge any patches into the target repository.

```sh
set -eu
out=$(mktemp -d /private/tmp/luna-debate.XXXXXXXX)
export SWARM_HOME="$out/home" UV_CACHE_DIR="$out/cache"
mkdir "$SWARM_HOME"
uv venv --python 3.12 "$out/env"
uv pip install --python "$out/env/bin/python" pytest==8.4.2
export CODEX_APP_RUNTIME_CLI_PATH=/Applications/ChatGPT.app/Contents/Resources/codex-cli/bin/codex
uv run --offline --no-project python -B bench/protocols/luna_debate.py "$out" "$base_repo" panels
uv run --offline --no-project python -B bench/protocols/luna_debate.py "$out" "$base_repo" editors
uv run --offline --no-project python -B bench/results/2026-12-18/luna-debate/audit.py --grade "$out" "$base_repo" "$controls"
```

The live grader writes `$out/results.json`. Raw logs and submitted
trees stay in the private run directory. Only the aggregate inputs,
model responses, verified diffs and scoring data are archived.
