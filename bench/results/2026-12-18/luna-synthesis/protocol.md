# Combining partial traceback fixes

This diagnostic joins the [communication pilot](../boltons-collaboration/README.md)
and the [self-validation trials](../../2026-12-17/validation/README.md).
The arms share an issue, two input patches, one base, one public example,
a project gate, an independent grader and the same scoring limits.

## Selection and assignment

We chose Boltons B03 **after** seeing complementary failures on two
upstream tests. Each of the three earlier submissions passed the public
example and one upstream case. The indented case checks equality between
two parses. Even the unmodified base passes that comparison because it
drops anchors in both. Matching frames alone cannot establish correct
alignment. The ordinary case checks actual offsets and rendering.

The [inputs](inputs.json) are bounded single-file diffs from the base to
the verified commits for trials 103, 203 and 303 in the
[validation archive](../../2026-12-17/validation/results.json). The driver
includes them as untrusted text. The model sees neither previous grades
nor the reference or private tests. Every new attempt starts from the
same base in a fresh repository and Swarm home.

| Round | First diff | Second diff | Order |
| --- | --- | --- | --- |
| 1 | 103 | 203 | Adaptive, off, solo |
| 2 | 203 | 303 | Off, solo, adaptive |
| 3 | 203 | 103 | Solo, adaptive, off |

Solo gets both diffs in one session. For the two-worker arms the parser
gets the first diff and chooses the representation. The renderer starts
after the parser lands, sees that code and the second diff, and can
correct either half. Both arms use identical task files apart from paths.
The brief requests an alignment question and a reply when mail is
available. An unanswered question does not block submission. The parser
has already exited by the time the renderer answers. The reply measures
delivery to the mailbox, not another round of reasoning.

All arms use local Swarmspace at `940eb4e`, two available slots, train
integration, zero spawn slots and no repair, memory, broker or warm slots.
The split is serial by design. This tests a handoff, leaving throughput
scaling and dynamic task creation open. Every worker uses an ephemeral
GPT-6 Luna medium session with web and nested delegation disabled. The
runner uses Codex CLI 0.179.0-alpha.5.1 on macOS, a per-session filesystem
profile and the repository gate wrapper.

## Grading

The clock starts at the coordinator's activity start and ends with the
last required queue check. Single-task runs finish after normal acceptance.
Multi-task runs include the combined branch recheck. Setup, export and
independent grading are excluded. The first off run published and passed
its combined check before the driver encountered a null mail record.
Its process exit and outer duration are unknown. We kept the original
submission, checked the manifest and verified tip, and used the same
coordinator event clock for all nine runs.

All submissions were frozen before independent grading. Each scored
commit changes only a regular `boltons/tbutils.py` file. We export the base
package, substitute that blob, and run the 154 existing tests, the public
example and both upstream cases. We repeat this on intermediate commits.
Only the final published result counts. All tests must pass within 360
seconds and 4 million weighted units. Each fresh input token counts 10,
cached input 1 and output 50. Dividing units by 100 million gives the
[previous study's fixed USD estimate](../../2026-12-17/validation/protocol.md).
This excludes local compute and does not measure billing.

## Reproduction

Run the offline audit from the workspace root. It checks the frozen
order, source hashes, grade records, controls and token accounting. It
does not execute any submitted code or contact a provider.

```sh
uv run --offline --no-project python -B bench/results/2026-12-18/luna-synthesis/audit.py
```

For a new live run, supply the local Boltons repository at the pinned
base and the private control directory from the
[original study](../../2026-12-17/collective/protocol.md#reproduction).
The driver rebuilds the base and public tests and verifies the hashes of
the two B03 control files. The signed-in Codex CLI consumes model usage.
Use a fresh directory and run no other test suite during measurement.

```sh
out=$(mktemp -d /private/tmp/synthesis.XXXXXXXX)
export SWARM_HOME="$out/home" UV_CACHE_DIR="$out/cache"
mkdir "$SWARM_HOME"
uv venv --python 3.12 "$out/env"
uv pip install --python "$out/env/bin/python" pytest==8.4.2
export CODEX_APP_RUNTIME_CLI_PATH=/Applications/ChatGPT.app/Contents/Resources/codex-cli/bin/codex
cargo build --release --locked --bin swarm
cp target/release/swarm "$out/swarm"
uv run --offline --no-project python -B bench/protocols/synthesis.py "$out" "$base_repo" "$controls"
uv run --offline --no-project python -B bench/results/2026-12-18/luna-synthesis/audit.py --archive "$out"
```

Live grading writes `results.json` under the run directory and leaves the
historical report unchanged. Later builds include the reply guidance and
worker preflight permissions described in the report.

## Separate offset diagnostic

After grading the nine submissions, we exposed a second example. Its
marker begins nine columns into the expression. A second copy of the
traceback adds a three-space left margin to every line. Both parses must
store the same offset and render the marker at the same column. The check
uses different code, spacing and file names from the upstream regressions.
We selected this property after seeing those failures. The results measure
a targeted repair attempt and cannot serve as fresh evidence of generalization.

We repeated round one with the additional check in the prompts and in
acceptance. This build includes numeric reply guidance and read access to
the two public scripts. Each worker could run the acceptance helper.
Some ad hoc shell here-documents still failed to create scratch files.
The rerun instructions now suggest inline Python with `-c`. That prompt
change was made after dispatch. To run the diagnostic in another fresh
directory, append `offset` to the live driver command above and use the
same archive command. It also replays diff 203 before and after the
one-line normalization edit in a disposable export.
