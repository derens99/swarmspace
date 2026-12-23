# Single-request comparison with anchored edits

Use solo Codex by default for a single scoped change. The extra time on
failed proposals outweighed savings from the fast proposals. This experiment
used one worker for Swarmspace. See the [backlog comparison](../backlog/README.md)
for the separate question of project throughput.

## Main results

One fresh pair per request, GPT-6 Luna at medium effort. Both workflows
had a 360 second limit and 2.5 million usage units per request, up to three
coding sessions and the same public and private checks. Units weight each
uncached input token by 10, cached input by 1 and output by 50. Startup,
failed trials, public checks when attempted and retries count in the totals.
External grading and setup are separate. The binary was frozen before
execution and is identified in both plans. The working tree has since
advanced. The frozen [evaluation plan](protocol.md) required both a
completion claim and independent grading. Code passing without a claim
is shown separately in the graded column.

| Requests | Workflow | Graded | Claimed and graded | False claims | Seconds | Seconds per accepted | Faster pairs | Calls | Units |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| All | Solo | 11/15 | 9/15 | 3 | 420.42 | 46.71 | 9 | 17 | 3,558,820 |
| All | Swarmspace | 11/15 | 11/15 | 3 | 663.74 | 60.34 | 6 | 28 | 6,329,109 |
| Original | Solo | 6/7 | 5/7 | 1 | 199.35 | 39.87 | 5 | 8 | 1,925,283 |
| Original | Swarmspace | 5/7 | 5/7 | 2 | 388.73 | 77.75 | 2 | 14 | 3,715,057 |
| Additional | Solo | 2/3 | 1/3 | 0 | 133.11 | 133.11 | 1 | 4 | 895,463 |
| Additional | Swarmspace | 2/3 | 2/3 | 1 | 181.87 | 90.94 | 2 | 6 | 1,194,231 |
| Boltons | Solo | 3/5 | 3/5 | 2 | 87.96 | 29.32 | 3 | 5 | 738,074 |
| Boltons | Swarmspace | 4/5 | 4/5 | 0 | 93.14 | 23.29 | 2 | 8 | 1,419,821 |
| Without R1 | Solo | 10/14 | 9/14 | 3 | 382.28 | 42.48 | 8 | 16 | 3,228,881 |
| Without R1 | Swarmspace | 11/14 | 11/14 | 2 | 568.23 | 51.66 | 6 | 26 | 5,678,214 |

### Per-request grading

Time in seconds. A withheld claim means the code passed the grader but the
model or controller stopped short of claiming completion. A false claim means
a public completion signal with a grading failure.

| ID | Solo | Swarmspace | Solo calls | Swarmspace calls |
|---|---|---|---:|---:|
| B01 | 13.38 pass | 22.78 pass | 1 | 2 |
| B02 | 16.22 pass | 22.66 pass | 1 | 2 |
| B03 | 22.39 false claim | 9.2 pass | 1 | 1 |
| B04 | 14.47 pass | 7.58 pass | 1 | 1 |
| B05 | 21.5 false claim | 30.92 failed | 1 | 2 |
| H2 | 54.68 failed | 41.36 false claim | 2 | 2 |
| H3 | 46.14 withheld claim | 112.23 pass | 1 | 3 |
| H4 | 32.29 pass | 28.28 pass | 1 | 1 |
| R1 | 38.14 withheld claim | 95.51 false claim | 1 | 2 |
| W1 | 27.14 pass | 96.85 pass | 1 | 3 |
| W2 | 22.7 pass | 40.95 pass | 1 | 2 |
| W3 | 30.47 false claim | 53.28 false claim | 1 | 2 |
| W4 | 23.18 pass | 13.47 pass | 1 | 1 |
| W5 | 24.19 pass | 74.4 pass | 1 | 3 |
| W6 | 33.53 pass | 14.27 pass | 2 | 1 |

### What the score misses

- Both missed W3. R1 asks for Swift diagnostics in ambiguous prose. Solo
  reported a permissions problem after making a passing submission.
  Swarmspace verified a candidate that failed hidden grading. The R1
  sensitivity analysis removes the pair entirely.
- Solo H3 withheld a claim despite passing the checks. Its patch added
  four tests. The Swarmspace candidate passed all checks while omitting
  the requested test additions. A requirement to write tests was missing
  from the executable grader. Treat the credited Swarmspace H3 result as
  incomplete when making an adoption decision.
- B03 was the clearest Swarmspace success. Its traceback formatting passed
  both upstream checks. Solo passed the example but missed a regression.
  Neither workflow passed the timezone task.
- The [post-hoc comparison](differential.json) compares outputs on additional
  inputs against each corresponding upstream implementation. Differences can
  reflect unspecified behavior. These probes do not change the frozen scores.

| Issue | Extra inputs | Solo differences | Swarmspace differences |
|---|---:|---:|---:|
| B01 | 48 | 0 | 0 |
| B02 | 16 | 0 | 0 |
| B03 | 36 | 16 | 0 |
| B04 | 256 | 0 | 0 |
| B05 | 200 | 40 | 28 |

## What changed during development

The earlier [source review comparison](../verified-vs-solo/README.md) spent almost as much on design and review alone as solo spent on the entire task set. We tested whether moving work into the coordinator could eliminate some model turns. [Agentless](https://arxiv.org/abs/2407.01489) separates localization and repair, and [MarsCode Agent](https://chao-peng.github.io/publication/arxiv24marscodeagent/arXiv24MarsCodeAgent.pdf#page=8) discusses the risks of line-based editing. [TomasuLLM](https://arxiv.org/abs/2609.38201) explores overlapping agent work and slow tools. [Research on agent-generated tests](https://arxiv.org/abs/2602.07900) motivates measuring actual resolution and usage independently of the amount of testing activity.

The combination tested here is new to Swarmspace. A trusted file assignment becomes a read-only editing interface for one model response. The coordinator owns all locations and writes. It knows which source was shown and compares it again before applying the proposed changes. A compiler failure can go back through the existing scoped retry in an ordinary worker checkout. The queue can start a proposal during the base gate.

### Early experiments

- [Source excerpts](pilot.csv) supplied ranked windows from the assigned checkout and let a worker use ordinary tools. W3, W4 and W5 passed in 31.30, 29.44 and 27.62 seconds respectively. All three still used tools. R1 took 70.57 seconds and missed one Swift diagnostic. These four runs had no fresh paired baseline. Part of a coordinator build overlapped the model call for R1.
- [First numbered format](numbered.csv) asked a read-only worker to return file number and line number pairs. The coordinator applied disjoint changes. On the original seven it passed 5/7 in 297.60 seconds, against 6/7 in 214.12 seconds for fresh solo runs. W4 and W2 finished faster with correct patches. W3 ran faster but missed an out-of-order dependency. W5 inserted methods outside the impl block. W1 and W6 returned invalid coordinates. R1 had a misplaced struct initializer and still misinterpreted the input after a retry. Both workflows incorrectly accepted that parser.
- The revised build uses one space of line IDs across all assigned files and a named ADD slot per file. It composes sibling insertions in reply order and rejects overlapping replacements. A task-dependent prompt suggests challenges such as reversing labels, varying boundary conditions and checking lifetimes. Earlier failures shaped those suggestions. The examples and hidden checks are identical across workflows. The task prompts do not contain hidden test output. This is a development set, so gains here alone cannot show generalization.


The early [numbered trials](numbered.csv) also attempted H2–H4. The
[original H3 and H4 grading](cache-error.csv) encountered uv cache access
errors. Those submissions were regraded from the frozen commits with a
private uv cache. Exclude the early H4 timing because solo spent two extra
turns responding to cache failures. The main comparison uses a fresh private
cache from the start.

[Primary trials](primary.csv) · [Primary plan](primary-plan.json) ·
[External trials](external.csv) · [External plan](external-plan.json)

## Reproduction

These commands start real Codex sessions and consume usage. Run from the
Swarmspace source tree on macOS with an authenticated Codex desktop CLI,
Rust 1.87, Git and uv. The runner uses `CODEX_APP_RUNTIME_CLI_PATH`. Use a
new private scratch directory and keep the suites serial. Allow enough room
for separate cold Cargo builds for R1.

```sh
set -eu
dest=$(mktemp -d /private/tmp/swarm-anchored.XXXXXXXX)
export SWARM_HOME="$dest/home" UV_CACHE_DIR="$dest/uv"
mkdir "$SWARM_HOME"
d=bench/results/2026-12-16/edit-context
cargo build --release --locked -p swarm-cli
bin="$PWD/target/release/swarm"
uv venv --python 3.12 "$dest/boltons-env"
py="$dest/boltons-env/bin/python"
uv pip install --python "$py" pytest==8.4.2
git init -q --bare "$dest/base.git"
git init -q --bare "$dest/boltons.git"
url=https://github.com/mahmoud/boltons.git
git -C "$dest/base.git" fetch --no-tags "$url" \
  1d525271754ed7aea7f2347ed16ddbcedb1097a3:refs/heads/main
revs=$(uv run --no-project python -B -c 'import json
p = json.load(open("bench/real-repo/boltons.json"))
print(p["base"], *(t["revision"] for t in p["tasks"][:5]))')
# Pass the six separate pinned object IDs in a POSIX shell.
git -C "$dest/boltons.git" fetch --no-tags --depth=2 "$url" $revs
uv run --offline --no-project python -B "$d/upstream.py" "$dest/external" \
  "$dest/base.git" "$dest/boltons.git" "$py" "$bin"
uv run --offline --no-project python -B "$d/race.py" "$dest/primary" "$bin" paired
uv run --offline --no-project python -B "$d/score.py" \
  "$dest/primary/trials.csv" "$dest/external/trials.csv"
uv run --offline --no-project python -B "$d/audit.py" \
  "$dest/external" "$py" "$dest/differential.json"
```

[The frozen plan](protocol.md) describes the scoring rules. The drivers pin
inputs at the start and protect existing run folders. They vary per-request
deadlines and usage only through the existing harness constants. The runners
start from a fresh checkout per trial. The Boltons source comes from the
pinned base and the upstream changes are kept out of the coding checkout.
[Control records](controls.json) store task text, patch digests and exit codes
in gate, example and hidden order. The reference implementations must pass all
three. Qualification found that B03's previous anchor test contradicted the
new requirement and that a B04 example named a method unavailable on the
public class. We used the existing replay protocol's regression deselection
and switched to the public property before launching any Boltons coding call.

The [first format plan](numbered-plan.json) and [excerpt plan](pilot-plan.json)
identify earlier experimental binaries. A rebuild can produce a different binary. No models are involved in [scoring](score.py), the
[post-hoc audit](audit.py) or
[cache error regrading](regrade.py). The last of these requires the original
private trial artifacts. None of the raw model logs are included here.
