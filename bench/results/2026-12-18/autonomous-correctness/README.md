# Checking autonomous repairs on Boltons

We gave two five-worker teams the same 20 historical issues from Boltons
at `1d525271754ed7aea7f2347ed16ddbcedb1097a3`. Both passed all 340 existing
tests and all 20 public examples. Withheld upstream regression cases still
found a shared bug in table headers. Astra also misplaced traceback markers.

| Live worker CLI | Correct issues | Existing tests | Public examples | Queue wall time |
| --- | ---: | ---: | ---: | ---: |
| [Antigravity, gemini-helium-medium](helium.json) | 19/20 | 340/340 | 20/20 | 45.19 s |
| [Codex, gpt-6.3-astra](astra.json) | 18/20 | 340/340 | 20/20 | 201.21 s |

Both used medium effort. The two trials used the same Swarmspace baseline
(`755f56c`, debug build), five fixed groups of four, a 360-second worker
limit, train integration and a syntax-only gate. Both landed five submissions
on private review branches. Neither had task messaging, the governor,
workspace reuse or delegated workers. Each provider supplied its own sandbox.
We froze the tips before running the independent grader with a gate wrapper.
Success requires the existing suite, public example and every selected
private regression. The controls passed the gate and verified that each
target failed on the base and passed on the reference.

This was one pair, Helium first. Astra logged eight response-stream retries.
Other self-host work used the machine during the trials. Queue times exclude
independent grading. Provider-specific tool permissions, load and the
fixed order confound the timing. No model pricing or general ranking is
inferred. Earlier runner setup attempts are excluded.

## What independent checks changed

We designed two eight-case checks **after** grading. These are diagnostic
replays of frozen files, with a no-op synthesis. Each candidate had to pass
the public example. Each probe ran twice. The probe normalizes results to
pass or fail, so different errors can yield the same observation.

| Case | Helium | Astra | Decision |
| --- | ---: | ---: | --- |
| [B03 traceback offsets 0 through 7](B03.json) | 8/8 | 0/8 | Select Helium for review |
| [B06 zero columns or 1 through 7 missing headers](B06.json) | 0/8 | 1/8 | Reject both |

For B06 the two candidates agreed on seven failures. A disagreement-only
test would have missed all seven. Enumerating this small domain establishes
nothing about inputs outside it.

In a separate disposable clone, Autopilot replayed the Helium edits in 14
groups joined by shared files. Each group had a public and upstream check
for every issue, and the 340-test gate ran during integration. With
`--until-empty --on-failure skip` the loop finished in 110.48 seconds,
merged 13 groups locally, quarantined B06 at iteration six and continued.
The final diff contained precisely the 14 expected modules, excluding
`tableutils.py`. This tests orchestration with fixed worker output.
It is one finite drain, with the grading cases available for acceptance.

## Recovering the shared failure

We then asked both providers to implement B06 again from the same tip
containing the other 19 fixes. We used `swarm challenge` with two fresh
edits, one Helium property proposal and one Helium synthesis. The new oracle
returned actual header cells instead of a binary label. It expected an
empty string for zero columns, and the text `None` for each missing cell.

| [Live challenge](mixed.json) | Public gate | Cases passed |
| --- | --- | ---: |
| A, Helium medium | Pass | 7/8 |
| B, Astra medium | IndexError | 0/8 |
| Helium synthesis | Pass | 8/8 |

The coordinator selected the synthesis after 57.60 s. The source branch
did not move. The benchmark applied the one-file patch to a new disposable
checkout and reran all 41 checks. The 340 existing tests, 20 public
examples and 20 upstream regression groups all passed. This **20/20**
result includes extra model calls, targeted feedback and re-use of the
original grading cases. It measures recovery on known failures. It is
neither a third independent trial nor a comparison with a solo model
given the same feedback. The archived exception omits local file paths.

## Self-host and local verification

Swarmspace dispatched six scoped Astra tasks with four slots. All six
landed in five trains, with no conflicting or rejected submissions. The
run took 473.319 seconds. Its gate was an offline all-targets Cargo check,
with 16 focused acceptance tests. A separate full verification of the
integrated source at `d998dbb` produced the [platform totals](../../../../docs/status.md).
The earlier 215.39-second macOS measurement included compilation. The
195.30-second run was warm. Both used the full verification script.

On Linux the warm 100-workspace scale check with 500 files per workspace
measured 210.5 ms and zero exclusive file bytes in empty FUSE upper
directories. This excludes shared base storage, processes and metadata.
With no FUSE device, the fallback copied 204,800,000 bytes in 2,547.6 ms
and failed the 10 MiB budget. The assertion remains active. The test now
measures the actual upper directory for both backends. The full run used
an isolated, network-disabled Debian arm64 container in Colima with
working nested namespaces, a temporary AppArmor profile, `/dev/fuse` and
unmasked system paths for bubblewrap. It used the verification script
inside the container. Stock Docker settings may block the prerequisite
mounts. No GitHub Actions jobs contributed to these results.

## Scheduling and messages

[Offline measurements](offline.json) compare debug binaries on macOS.
The same three scripted workers took one, one and two seconds of simulated
work. Two slots and identical assessment labels made dispatch order matter.
All six attempts passed the three first-pass checks. Run one started with
no history for each binary. Runs two and three shared that binary's history.

| Build | Cold | Repeat 1 | Repeat 2 | First task on repeats |
| --- | ---: | ---: | ---: | --- |
| 755f56c | 6.119 s | 6.044 s | 6.246 s | One-second task |
| d998dbb | 5.749 s | 4.724 s | 4.710 s | Two-second task |

Mean repeat time fell from 6.145 to 4.717 seconds (23%). Both repeated runs
started the slow group first after the change. The builds also differ in
process polling. These short scripted runs have no reported model cost and
cannot measure the cost tie-breaker or predict live provider throughput.

Both builds completed all three invoice pairs. Messaging delivered both
acknowledged handoffs and 8/8 invoice checks in every trial. Without it, the
syntax gate passed but only 2/8 invoice checks passed. Median messaging
time was 2.245 s before and 2.300 s after. There is no demonstrated
messaging speedup. Run the following commands once per binary with a
fresh output path for each.

```sh
uv run --offline --no-project python -B bench/protocols/collective_timing.py "$bin" "$out/schedule"
uv run --offline --no-project python -B bench/protocols/interdependent_bench.py --swarm-bin "$bin" --n 3 --output "$out/invoices.json"
```

## Reproduction

Build the desired local CLI with `cargo build --locked -p swarm-cli`.
Use trusted local copies of Boltons and the qualified controls from the
[backlog protocol](../../2026-12-16/backlog/README.md). Stop after the
`project.py` qualification command. Set `dest` to that run directory, with
`base.git`, `control` and `env/bin/python` present. Use a private temporary
directory outside this project for all output. Live calls use authenticated
`agy` and `codex` CLIs, consume provider quota and may produce different
answers. Set `CODEX_APP_RUNTIME_CLI_PATH` to select a specific Codex binary.

```sh
set -eu
export UV_NO_CACHE=1 SWARM_HOME="$dest/home"
cd bench/protocols
bin="$PWD/../../target/debug/swarm"
uv run --offline --no-project python -B - "$dest" <<'PY'
from pathlib import Path
from luna_width import prepare
import sys
root = Path(sys.argv[1]).resolve()
prepare(root, root / "base.git", root / "control")
PY
for p in helium astra; do
  uv run --offline --no-project python -B provider_backlog.py "$dest/$p" \
    --source "$dest/base.git" --swarm "$bin" --provider "$p"
done
for p in helium astra; do
  uv run --offline --no-project python -B provider_backlog.py "$dest/$p" --grade "$dest"
done
uv run --offline --no-project python -B provider_replay.py \
  "$dest/helium" "$dest/astra" "$bin" "$dest/replay"
# Optional live recovery with four additional calls.
uv run --offline --no-project python -B provider_challenge.py \
  "$dest/replay" "$dest/helium" "$dest" "$bin" "$dest/recovery"
```

The replay asserts the observed outcomes for this pair. Different edits may
make those assertions fail. The archived JSON includes commit and file
hashes, results and timings. Source submissions, prompts containing code,
credentials and raw provider logs are excluded.
