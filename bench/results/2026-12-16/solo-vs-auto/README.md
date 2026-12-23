# Should I use Swarmspace instead of solo Codex?

**Keep solo Codex as the default for small changes.** In seven paired requests on this Rust repository, Swarmspace spent 35% more time and 58% more weighted usage. It passed five requests, all of which solo also passed. The strongest case for a Swarmspace trial is a larger job with independent parts, good acceptance tests and a reason to want isolated review branches.

| Workflow | All checks passed | Total elapsed | Weighted usage | Model calls |
|---|---:|---:|---:|---:|
| Solo Codex | 6/7 | 240.20 s | 2,349,449 | 10 |
| Swarmspace with automatic routing | 5/7 | 323.99 s | 3,717,077 | 14 |

The totals include failed attempts. Swarmspace finished earlier on four requests, including both of its failures. Among the five requests both workflows solved, Swarmspace took 222.27 seconds against solo's 131.16 seconds. A single run per request cannot establish a typical speedup or a reliable difference in solve rates. The six existing exercises and the historical replay are broken out below so the decision need not hinge on one parser edge case.

## Replaying two changes from project history

R1 combined two features that landed in consecutive commits. One adds disk space to repository setup diagnostics. The other parses Swift test failures and exports a JSON digest. We reconstructed the specification and tests from the changes. The original revision passed its existing tests and failed both new checks. The implementation from project history passed all three checks.

| R1 workflow | Elapsed | Weighted usage | Calls | Outcome after public checks passed |
|---|---:|---:|---:|---|
| Solo | 77.89 s | 466,151 | 2 | Passed all hidden checks |
| Automatic, one worker | 74.38 s | 404,740 | 1 | Dropped one of four diagnostic lines |
| Manual split, two workers | 66.83 s | 517,178 | 2 | Kept a trailing quote in the test name |

- Solo initially returned `Test example` for `✘ Test example failed`. The example required `example`, so the controller supplied the failure and solo fixed it.
- The automatic route kept both changes together. Its parser expected a literal `For Test Case` prefix. The request used “For” to introduce examples in prose. That ambiguity could have affected the result. The real line starts with `Test Case`.
- After seeing the automatic assignment, we tried a fixed split of one file per worker. Both changes landed in the trial branch without a conflict. The parser extracted `A.b'` from `Test Case 'A.b' failed (0.0 seconds)`. This follow-up is excluded from the seven pairs. Its timing excludes the human work of defining the split.
- The first automatic invocation stopped before any model call. Cargo used exit 101 for the missing API, while the policy expects 1 for a failed example. We mapped 101 to 1 and restarted with a cold build. Solo had already run and treated either code as failure. The example and assertions stayed identical. Counting this 10.75-second setup stop brings the automatic total to 334.74 seconds.

## Six small Rust changes

Every request was run once per workflow. Both workflows passed all public checks by the last attempt. Both missed the same hidden case on W3. Swarmspace's three time wins included that unsuccessful attempt. On the two independent changes that both workflows actually solved, it saved 1.06 seconds combined.

| Goal | Swarm workers at launch | Solo seconds | Swarm seconds | Solo units | Swarm units | Hidden checks |
|---|---:|---:|---:|---:|---:|---|
| W1 · byte sizes and digests | 2 | 28.59 | 27.87 | 241,180 | 431,969 | Both passed |
| W2 · pretty JSON and task totals | 2 | 25.53 | 25.19 | 301,292 | 490,342 | Both passed |
| W3 · JSON escapes and longest chain | 2 | 31.15 | 27.34 | 276,086 | 548,282 | Both failed |
| W4 · transitive task blockers | 1 | 22.54 | 28.19 | 306,617 | 332,739 | Both passed |
| W5 · TOML to JSON | 1 | 21.52 | 69.80 | 313,768 | 832,319 | Both passed |
| W6 · event field lookup | 1 | 32.98 | 71.22 | 444,355 | 676,686 | Both passed |
| **Total** | | **162.31** | **249.61** | **1,883,298** | **3,312,337** | **5/6 each** |

The six solo sessions made eight model calls. Swarmspace made thirteen. Median times were close at 27.06 and 28.03 seconds, respectively. Two requests with expensive recoveries accounted for 86.52 of the 87.30 seconds of additional elapsed time. Even if we drop those two requests, W1–W4 took 108.59 seconds with Swarmspace and 107.81 seconds solo, with 60% more weighted usage for Swarmspace.

- **Independent changes.** Swarmspace split all three requests. It took 80.40 seconds against solo's 85.27 seconds, saving 5.7% while using 79.7% more units.
- **Linked changes.** Static routing kept all three with one worker. Solo took 77.04 seconds against 169.21 seconds for Swarmspace. Both finished all three. On W5 the queued worker repeated the same Rust E0277 error on resume before repair succeeded. On W6 both workflows repeated the same E0716 borrow error and needed three calls. Solo took 32.98 seconds and Swarmspace took 71.22. Model response times varied as well as orchestration time. The data cannot attribute the entire gap to the queue.
- **Shared blind spot.** On W3 the implementations traversed the graph in opposite index orders, but both assumed that ordering task indices was enough. With dependencies `[ [3], [], [1], [], [0] ]`, each returned `[0, 4]` instead of `[3, 0, 4]`. The example used a simpler ordering. Both reported success. An independent graph check caught what the public tests missed.

## Where to spend engineering time

1. **Test independent verification first.** Give one agent the request and have it write edge cases without seeing the implementation. Compare solo plus that verifier against solo alone and the current queue. Include reordered graph nodes and literal examples for each log format. Check that proposed tests pass against a known-good implementation before counting a failure.
2. **Stop repeating failed repairs.** Track the compiler diagnostic, source location and attempted edit. When the same failure recurs, send the next attempt the previous diff and error together. Measure time to a passing patch and the rate of repeated failures.
3. **Test the case for parallelism on a fresh backlog.** Pick larger independent tasks and linked tasks before running. Alternate which workflow goes first and repeat the pairs. Record hands-on time for setup, conflict resolution and review alongside elapsed time, usage and hidden checks. Expand adoption only if time through review improves without losing correctness at an acceptable usage cost.

## Method

On December 16, 2026 on one macOS arm64 machine, both workflows used the ChatGPT Codex CLI 0.178.0-alpha.5, GPT-6 Luna, medium effort, in fresh ephemeral sessions. Each pair started from the same commit, with the same two editable files, public example, model settings and ceilings of 360 seconds and 2.5 million weighted units. Both had up to three rounds. Solo could correct its own work twice. Swarmspace could resume unfinished tasks and perform one combined repair. A parallel round can use two calls.

The coordinator was a release build from 0421f74 with the worker-context fix in this checkout. The benchmark uses an explicit Codex adapter, so a small wrapper passed `--auto-route` to the primary `swarm goal` runs. The queue could assign one or two workers. The separate manual trial used a scripted plan. All coding calls used the same live adapter. The sandbox restricted writes to assigned files. Only the controller compiled and tested submissions. This measures bounded coding work and excludes open-ended project discovery, interactive feedback and human review. No human supplied corrections.

The timer covers worker calls, coordination, public tests and any automatic recovery. It excludes the initial fixture setup and independent grading. The scorer froze the submission, verified file scope, and reran existing tests, the public example and hidden checks on an export. No hidden failures went back to the model. Usage counts fresh input at 10 units, cached input at 1 and output at 50. Cache hits vary. These units are a usage proxy. We did not measure billed cost.

- [W1–W6](../../../autonomy/goals.py) cover six small two-file changes at b79e3345e43b. The gate builds six queue modules and runs their 33 tests. The requests predate this comparison and have also been used to develop routing. Seed 17224 was chosen before inference so the two workflows ran back to back on each request and each started three pairs. There was one repetition per workflow per goal.
- [R1](replay.py) reconstructs two real changes from ff4b15e and 5867801, starting before either landed at 1b4377d. The request combines disk reporting in `init.rs` with Swift diagnostics and JSON serialization in `repair_digest.rs`. Each workflow starts with a separate cold Cargo target directory. The gate runs the existing unit tests for both modules. The example and hidden checks build integration tests against the full queue crate. Independent grading uses a fresh target directory. Solo ran first.
- The [H1 scoring correction](../../../model_matrix/hard_goals.py) is separate from these seven pairs. Rechecking four saved submissions against the corrected hidden test gave three passes and one compile failure. The earlier scores from that model matrix remain unchanged and do not contribute to this comparison.

## Reproduction

Run from the Swarmspace repository root. The validation command uses no model calls. The last three commands launch live Codex sessions and consume usage. Set `CODEX_APP_RUNTIME_CLI_PATH` to the Codex executable used for both workflows.

```sh
work=$(mktemp -d /private/tmp/swarm-live.XXXXXXXX)
export SWARM_HOME="$work/home"
export CARGO_TARGET_DIR="$work/target"
cargo build --release --locked -p swarm-cli
unset CARGO_TARGET_DIR
cat > "$work/swarm-auto" <<'SH'
#!/bin/sh
set -eu
binary="$(dirname "$0")/target/release/swarm"
if [ "$1" = goal ]; then
    spec=$2 repo=$3
    shift 3
    exec "$binary" goal "$spec" "$repo" --auto-route "$@"
fi
exec "$binary" "$@"
SH
chmod +x "$work/swarm-auto"
replay=bench/results/2026-12-16/solo-vs-auto/replay.py
uv run --offline --no-project python -B "$replay" "$work/check"
uv run --offline --no-project python -B bench/model_matrix/run.py autonomy "$work/live" \
  --models codex:gpt-6-luna@medium --arms solo,team --goals W1,W2,W3,W4,W5,W6 \
  --reps 1 --seed 17224 --swarm "$work/swarm-auto" --codex "$CODEX_APP_RUNTIME_CLI_PATH" \
  --skip-mutation --skip-probes
uv run --offline --no-project python -B "$replay" "$work/shipped" "$work/swarm-auto"
uv run --offline --no-project python -B "$replay" "$work/split" "$work/target/release/swarm" split
```

Group the three `rows.json` files by goal and arm. Label the separate split run as `manual`. The model matrix's default scorecard pools both workflows under their shared model setting. [Individual trials](trials.csv) preserve the split, call counts, grading results and token totals. The [run plan](plan.json) records the model, order, source revisions and binary hashes.
