# Transfer to a nine-issue Faker backlog

The three-worker comparison produced more graded fixes and took slightly
longer in total. Solo's second session stopped early. Both orderings give
different conclusions on speed and quality when considered separately.
The exploratory eight-worker trial below was planned after seeing this
variation. It used new solo sessions and the same Swarmspace binary.
Both experiments use GPT-6 Luna at medium effort.

| Jobs | Round | First | Solo passed | Team passed | Solo seconds | Team seconds | Solo units | Team units |
|---|---:|---|---:|---:|---:|---:|---:|---:|
| 3 | 1 | solo | 5/9 | 4/9 | 74.29 | 50.12 | 691,258 | 712,478 |
| 3 | 2 | team | 0/9 | 6/9 | 18.42 | 46.34 | 265,690 | 778,092 |
| 3 | Both | | 5/18 | 10/18 | 92.71 | 96.46 | 956,948 | 1,490,570 |
| 8 | 1 | team | 3/9 | 4/9 | 37.30 | 45.87 | 389,697 | 1,514,423 |
| 8 | 2 | solo | 0/9 | 4/9 | 15.48 | 44.12 | 293,295 | 1,606,432 |
| 8 | Both | | 3/18 | 8/18 | 52.78 | 89.99 | 682,992 | 3,120,855 |

Each usage unit is the same proxy as in the main comparison. A fresh
input token contributes 10, a cached input 1 and an output token 50.
A run above 2.5 million units or 360 seconds gets zero credit, as does
any branch failing an existing gate. `Reported` means solo said DONE
or the coordinator recorded a verified verdict. Neither earns credit
in the absence of passing checks.

| Jobs | Round | Workflow | Passing issue IDs | Reported | Stub contains rcs_number |
|---|---:|---|---|---|---|
| 3 | 1 | solo | F04, F05, F08, F10, F13 | False | False |
| 3 | 1 | team | F08, F10, F11, F13 | False | True |
| 3 | 2 | team | F03, F05, F07, F08, F10, F13 | False | True |
| 3 | 2 | solo | None | False | False |
| 8 | 1 | team | F07, F10, F11, F13 | False | True |
| 8 | 1 | solo | F08, F10, F13 | False | False |
| 8 | 2 | solo | None | False | False |
| 8 | 2 | team | F05, F08, F10, F11 | False | False |

The last column is a post-hoc audit. F04 requested a type declaration
as well as working behavior. The automated checks only exercised behavior.
The stub audit checks for a matching method name in the submitted type
stub. It does not prove the signature is correct. It leaves the frozen
score unchanged.

The second solo run with the three-worker control produced no changes.
It reported being blocked after three successful read commands. The first
solo run passed one more issue than the team on runtime tests, although
it omitted F04's type declaration. Dropping credit for that omission makes
that pair a tie on quality. Both three-worker branches included the stub
and missed the runtime requirement.

[Wider follow-up](width.py) assigned one worker per connected group.
It used the same checks and time and usage ceilings. Its [plan](wide/plan.json)
and [outcomes](wide/results.json) are separate from the three-worker test.

## Sensitivity to checkout permissions

The second solo session in each comparison above submitted no changes.
One cited permissions after successfully reading files. We cannot tell
from its message whether a write would actually have failed. To check the
sensitivity of the result, we ran two more pairs. The same sandbox allowed
writing throughout each private source checkout with the Git metadata
still excluded. The submission scope stayed the same. The harness checks
for stray changes after the submission is frozen.

| Round | Workflow | Seconds | Units | Passed | Passing issue IDs | Stub contains rcs_number |
|---|---|---:|---:|---:|---|---|
| 1 | solo | 51.87 | 433,540 | 3/9 | F08, F10, F13 | False |
| 1 | team | 44.65 | 695,163 | 7/9 | F03, F05, F07, F08, F10, F11, F13 | True |
| 2 | team | 39.32 | 822,163 | 5/9 | F03, F05, F08, F10, F13 | False |
| 2 | solo | 17.16 | 226,918 | 0/9 | None | False |

Across these two runs solo solved 3/18 in 69.03 seconds.
Swarmspace solved 12/18 in 83.97 seconds and used
2.30 times as many weighted tokens. These are fresh model samples.
The experiment cannot isolate the effect of sandbox scope from sampling
variation. [Driver](checkout.py) · [Plan](checkout/plan.json) · [Results](checkout/results.json)


The second solo attempt again stopped without editing. It reported that
the parent directory was denied, although the recorded source read succeeded.
This can depress the solo score while reducing solo elapsed time as well.
The same issue could affect workers. In the wider run a worker reported
changing date handling but submitted no edits.

## Separate checkout location

In the original harness a broad deny rule for `/private/tmp` coexists
with more specific permissions for the private checkout nested inside
it. To remove that possible source of confusion we repeated the original
three-worker comparison in the system temporary directory outside that
parent, with the original per-file write access. The [plans](native/plan.json)
are byte-identical. The [submissions](native/results.json) are independent
fresh samples. This exploratory check was chosen after the preceding runs.

| Round | Workflow | Seconds | Units | Passed | Passing issue IDs | Stub contains rcs_number |
|---|---|---:|---:|---:|---|---|
| 1 | solo | 27.23 | 345,672 | 1/9 | F10 | False |
| 1 | team | 49.00 | 814,748 | 5/9 | F05, F07, F08, F10, F13 | True |
| 2 | team | 44.45 | 881,290 | 5/9 | F05, F07, F08, F10, F13 | True |
| 2 | solo | 41.96 | 362,190 | 3/9 | F10, F11, F13 | False |

Solo solved 4/18 in 69.19 seconds. Swarmspace solved
10/18 in 93.45 seconds using 2.40 times the weighted tokens.

## Method

We used one nine-issue backlog from [Faker](https://github.com/joke2k/faker).
It includes CLI parsing, object copying and uniqueness, locale formatting,
provider state and numerical and date handling. Two requests share
`faker/proxy.py`. This benchmark covers modifications to existing files.
New locale packages and the Polish address data overhaul are outside this
sample. [The profile](../../../../real-repo/faker.json) identifies the base,
reference commits and exact upstream cases.

We held the scheduler and binary fixed after [Boltons](../README.md). Both
workflows saw the same file boundaries and public requirements, with direct
edits inside a sandbox. One session saw the whole list. The coordinator gave
three sessions different scopes within the same backlog. Neither workflow
got a retry. The harness ran public checks. The final external grader ran the
existing gate and scored each issue against both its example and upstream
regressions on a fresh export. The clock runs through freezing each submission
and excludes that external grade. See the [plan](plan.json), [control exit
codes](controls.json), [trial records](results.json) and [protocol](protocol.md).
One preparation attempt assumed every source path ended in `.py`. We added
the upstream `.pyi` stub to the scope and made the requested type declaration
explicit before either workflow ran.

The original four-module gate passed on base and reference (116 tests with
one replacement deselected). All nine public examples and all nine private
commands failed on the starting tree and passed on the reference. This
verifies the tests can distinguish the two trees. A passing patch can still
be incomplete. Faker generates random data. Public examples seed it, and
the upstream cases use the project's own test settings.

## Reproduce

From the project root, inspect the saved data without starting any sessions.

```sh
d=bench/results/2026-12-16/backlog/faker
uv run --offline --no-project python -B "$d/../report.py" "$d"
```

The following commands start real sessions and consume usage. Use a POSIX
shell, the same macOS setup as the [Boltons comparison](../README.md) and
an authenticated CLI at `CODEX_APP_RUNTIME_CLI_PATH`.

```sh
set -eu
d=bench/results/2026-12-16/backlog/faker
dest=$(mktemp -d /private/tmp/swarm-faker.XXXXXXXX)
export UV_CACHE_DIR="$dest/uv" SWARM_HOME="$dest/home"
mkdir "$SWARM_HOME"
cargo build --release --locked -p swarm-cli
uv venv --python 3.12 "$dest/env"
py="$dest/env/bin/python"
uv pip install --python "$py" pytest==8.4.2 tzdata==2026.6 freezegun==1.5.5 \
  validators==0.36.0 ukpostcodeparser==1.1.2 python-dateutil==4.0.0
url=https://github.com/joke2k/faker.git
git init -q --bare "$dest/base.git"
git init -q --bare "$dest/history.git"
git -C "$dest/base.git" fetch --no-tags "$url" \
  0c462e20a9dff0c1b68e8503098f1f08eae8a1c0:refs/heads/main
revs=$(uv run --no-project python -B -c 'import json
p = json.load(open("bench/real-repo/faker.json"))
print(p["base"], *(p["tasks"][i-1]["revision"] for i in (3,4,5,6,7,8,10,11,13)))')
git -C "$dest/history.git" fetch --no-tags --depth=2 "$url" $revs
uv run --offline --no-project python -B "$d/transfer.py" "$dest/control" \
  "$dest/base.git" "$dest/history.git" "$py"
uv run --offline --no-project python -B "$d/transfer.py" "$dest/live" \
  "$dest/base.git" "$dest/history.git" "$py" "$dest/control" \
  "$PWD/target/release/swarm" 2
cp "$dest/control/controls.json" "$dest/live/"
uv run --offline --no-project python -B "$d/../report.py" "$dest/live"
```

Run the wider comparison against the same build and control folder.
The driver checks the original binary and harness digests, so it requires
the original binary or a byte-identical build. Scoring archived results
does not need a matching binary.

```sh
uv run --offline --no-project python -B "$d/width.py" "$dest/wide" \
  "$dest/base.git" "$dest/control" "$py" "$PWD/target/release/swarm"
uv run --offline --no-project python -B "$d/../report.py" "$dest/wide"
```

The permissions check and separate location experiment both consume
additional usage. They use the previous source and control directories.
The original temporary folder contains the private controls. Only the
coding folders move for the last run.

```sh
uv run --offline --no-project python -B "$d/checkout.py" "$dest/checkout" \
  "$dest/base.git" "$dest/control" "$py" "$PWD/target/release/swarm"
native=$(mktemp -d "${TMPDIR%/}/swarm-transfer.XXXXXXXX")
uv run --offline --no-project python -B "$d/transfer.py" "$native/live" \
  "$dest/base.git" "$dest/history.git" "$py" "$dest/control" \
  "$PWD/target/release/swarm" 2
cp "$dest/control/controls.json" "$native/live/"
uv run --offline --no-project python -B "$d/../report.py" "$native/live"
```
