# Luna on six historical Boltons issues

## Workload

All trials start at Boltons `1d525271754ed7aea7f2347ed16ddbcedb1097a3`.
The issue selection deliberately includes four hard cases from the
[earlier experiment](../../2026-12-16/real-codex-vs-swarm/README.md).
The two rounds repeat these inputs. A score out of 12 covers six distinct
issues. The tests and language are all from one Python library.

| ID | Requirement | Withheld tests |
| --- | --- | ---: |
| B01 | Constant-factor backoff | 1 |
| B02 | Pluralization of words ending in x | 1 |
| B03 | Round-trip traceback anchors | 2 |
| B05 | Daylight saving time folds and UTC conversion | 2 |
| B06 | Table rendering with empty and irregular input | 4 |
| B18 | Spooled I/O counts, seeks and rollover | 6 |

The [upstream profile](../../../real-repo/boltons.json) pins the source,
patch revisions and test IDs. Each change touches one file. The run reused
the previously qualified base, reference and test trees from the
[backlog preparation](../../2026-12-16/backlog/project.py). All six public
checks and six withheld groups were rerun before model work. Each failed
on the original and passed on the reference. The existing project gate
passed on both.

## Controls and interpretation

- The [driver](../../../protocols/collective.py) uses Codex CLI
  `0.178.0-alpha.5`, `gpt-6-luna`, medium reasoning and fresh ephemeral
  sessions. Every editor gets the same relevant public requirements,
  example inputs, existing tests and permission to edit its assigned files.
  The Codex filesystem profile denies the private test trees and Git
  metadata. The public gate script lists the withheld test identifiers in
  pytest deselection arguments. Test names could offer hints. Agents had no
  access to the withheld test bodies or grades. The controller grades a
  frozen export using the upstream tests.
- The solo arm gets all six issues and a second turn if any public
  example fails. The two ordinary teams use the existing mapped policy
  which packs six files into two or four assignments. Collective teams use
  two independent assessments before six one-file editor calls, with two
  or four concurrent slots. All teams have one scoped repair wave. The
  number of slots is a ceiling. Each subsequent assignment starts a new
  model session. The two collective widths test scheduling and throughput
  with the same initial number of calls.
- Only aggregate public history persists across collective runs. This
  includes the pilots. The coordinator never receives withheld outcomes.
  No run reuses patches or editing sessions. The pilot history affects
  the order of later assignments. The whole package of changes is under
  test. No individual mechanism has an isolated causal estimate.
- The original sequence was solo, plain 2, plain 4, collective 2, collective
  4, then the reverse order. During the first two collective runs a worker
  slot race was detected. Those runs are retained as pilots. The second
  round used ordered dispatch for collective runs, and both widths were
  repeated in ascending order after the second solo session. The original
  queue had no surplus tasks on either ordinary arm. Two unscored setup
  attempts stopped before inference due to nested macOS sandboxes. The
  temporary metering adapter uses Codex's permissions profile and explicit
  sandbox wrappers for coordinator tests.
- Elapsed time includes model calls, coordination, integration and freezing
  the submission. It excludes preparation and withheld grading. Solo does
  not pay the team's per-patch integration cost. Other activity on the
  machine, including a Swift build during the second round, affected
  timing. The governor reduced its target to one worker during both
  scored two-slot collective trials and the final four-slot trial due to
  macOS memory pressure. The archive includes target changes and initial
  checkout times. Concurrent activity and service latency were uncontrolled.
- In the 288.98 s collective trial, the harness moved a temporary directory
  while an idle broker was still alive. An earlier broker removed the socket
  used by its replacement. The repair waited for the lock until the
  benchmark brokers were stopped and Swarmspace restarted one. The result
  includes the delay. The final repeats gave each broker a unique address
  outside the moving directory. This was a harness correction. The
  underlying broker cleanup behavior has not been changed.
- Each issue counts once when its public example and **every** private
  regression pass on the combined candidate, with valid scope, a green
  project gate, at most 360 seconds and at most 4,000,000 weighted units.
  Partial credit for individual upstream tests is shown separately.
  A public verdict is not an independent grade. All calls count toward
  usage. A fresh input token counts 10 units, cached input 1 and output 50.
  The ceiling is a scoring rule. This is a cost proxy, with no actual
  invoice or subscription impact available.

## Reproduction

Run the archive audit offline from the workspace root.

```sh
uv run --offline --no-project python -B bench/results/2026-12-17/collective/audit.py
```

Live reruns use macOS and require a local bare repository containing the
base, a control directory with `base`, `reference`, `original` and `grader`
from `project.qualify`, and a signed-in Codex executable. Keep the controls
in a separate private directory under `/private/tmp`. The last two
arguments to the driver can be extended with more run labels. Choose
unused labels. On the fixed build, the first round can be scored directly.
The archive audit is specific to the historical sequence with two pilots.

```sh
cargo build --release --locked --bin swarm
out=$(mktemp -d /private/tmp/collective.XXXXXXXX)
uv venv --python 3.12 "$out/env"
uv pip install --python "$out/env/bin/python" pytest==8.4.2
export CODEX_APP_RUNTIME_CLI_PATH=/Applications/ChatGPT.app/Contents/Resources/codex-cli/bin/codex
uv run --offline --no-project python -B bench/protocols/collective.py \
  "$out" "$base_repo" "$controls" target/release/swarm \
  1-solo 1-plain-2 1-plain-4 1-collective-2 1-collective-4 \
  2-collective-4 2-collective-2 2-plain-4 2-plain-2 2-solo
```
