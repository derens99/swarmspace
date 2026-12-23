# Testing a validator on previously missed fixes

## What changed

The [earlier experiment](../experiments/protocol.md) gave two reviewers
independent access to the same implementation. Many of their repeatable
failures also rejected the upstream reference. Here a fresh agent checks
the first tester's assumptions. One editor, one tester, one validator
and one final reviewer run **in sequence**. The last agent audits the
eligible requirements even when no experiment survives. Both editors
can use local Python scratch space. We therefore changed several things
at once. This study measures the resulting workflow and does not isolate
the causal effect of the validator.

The policy uses `experiment.validate` with `--max-tasks 1 --jobs 4`.
The tester sees a frozen candidate and supplies at most one Python test
per requirement. The coordinator runs each submission on disposable
checkouts with the [isolated executor](../../../protocols/isolated_probe.py).
It repeats exit 1. The validator sees only failures repeated twice and
bounded diagnostics. It must cite the public specification, propose a
passing control and give a separate test of the same defect. The
coordinator checks the quote and enforces distinct test text after
removing whitespace. Only a passing control and two failures of the
new test earn a place in the final review. The final reviewer receives
the witness, quote and bounded diagnostics plus any authorized public
feedback. The same programs run once more against the submission,
repeating failures. See [policy details](../../../../docs/goal-sessions.md#validating-experiments).

A passing control checks the test setup on a nearby input. A second
agent can still repeat the first agent's misunderstanding or use a
different expression of the same test. Neither test can grant acceptance.

## Workload and scoring

We used the [original six historical Boltons issues](../collective/protocol.md)
at `1d525271754ed7aea7f2347ed16ddbcedb1097a3`. Before dispatch the
base failed all six public checks and all six withheld regression groups.
The reference passed all twelve. Both passed the project gate. The driver
used macOS, Python 3.12, pytest 8.4.2, Codex CLI 0.178.0-alpha.5 and
`gpt-6-luna` at medium reasoning. The project gate and grading checks
use separate sandboxed commands. Public helpers contain some upstream
test names in deselection arguments. Test bodies, grade logs and the
reference tree were kept outside the agent sandboxes.

We recorded the sequence below before starting. A single six-issue
submission checks comparability to earlier batches. Each focused trial
starts over at the same base with new model sessions and a separate
budget. We used three rounds in different orders for the four issues
that all original configurations missed. The last two digits of the
trial prefix identify the issue, the hundreds digit identifies the round.
No replayed agent responses or earlier patches enter these trials.

A complete fix requires a passing public example, every withheld
regression for that issue, the project gate, allowed edit scope, at most
360 seconds and at most 4,000,000 weighted token units per trial. We
count an issue as consistent here only for three complete focused solves
out of three. With three observations this is a descriptive threshold.
The workload is small and selected for prior failure. This cannot
establish reliability across other repositories.

After each trial the harness graded the frozen first and final commits.
No grades were returned to the agents. Only **after all trials** did we
run every proposed test, control and witness against the reference in
the same isolated executor. A test that rejects the reference is suspect.
The reference is one implementation and cannot prove a test correct.
The archive retains test hashes, exit codes, per-call usage and the exact
withheld misses. It excludes executable submissions and raw logs.

Submission time includes the model calls, orchestration and checks up to
freezing the candidate. It excludes setup, independent grading and the
post-study reference audit. Prices use the [GPT-6 Luna API rates](https://developers.openai.com/api/docs/models/gpt-6-luna)
of $0.10 per million fresh input tokens, $0.01 cached and $0.50 output.
The script checks for zero reported cache writes. It counts 10 units
per fresh input, 1 per cached input and 50 per output token. Divide the
sum by 100,000,000 for estimated USD. These estimates cover the measured
agent calls only. They exclude compute and study development. They do
not measure subscription charges.

## Reproduction

To check every result and recompute costs from the archive, run this
command in the project root. Offline mode does not execute agent code.

```sh
uv run --offline --no-project python -B bench/results/2026-12-17/validation/audit.py
```

To repeat the paid trial, prepare the external bare repository and
private controls from the [original protocol](../collective/protocol.md#reproduction).
Use an authenticated Codex executable and avoid concurrent test suites.
The release binary measured here predates additional checks of saved
records on resume and a new flag recording malformed validator arrays.
For these runs the archive reads the corresponding coordinator warning.
The live prompt text and acceptance rules are unchanged.

```sh
cargo build --release --locked --bin swarm
out=$(mktemp -d /private/tmp/validation.XXXXXXXX)
uv venv --python 3.12 "$out/env"
uv pip install --python "$out/env/bin/python" pytest==8.4.2
export UV_CACHE_DIR="$out/cache" SWARM_HOME="$out/home"
export CODEX_APP_RUNTIME_CLI_PATH=/Applications/ChatGPT.app/Contents/Resources/codex-cli/bin/codex
uv run --offline --no-project python -B bench/protocols/collective.py \
  "$out" "$base_repo" "$controls" target/release/swarm \
  1-validated-4 \
  103-validation-4 105-validation-4 106-validation-4 118-validation-4 \
  218-validation-4 206-validation-4 205-validation-4 203-validation-4 \
  305-validation-4 318-validation-4 303-validation-4 306-validation-4
```

To score the new submissions, run the offline command above with
`--archive "$out" "$controls/reference"` appended. This mode replays
generated tests in the isolated executor and replaces the adjacent
`results.json`. Use a separate copy to preserve historical measurements.
