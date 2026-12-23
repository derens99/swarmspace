# Do separate review sessions improve Swarmspace?

**Use solo Codex by default for small changes.** Keep the diagnostic improvements and leave independent source review off by default. In a controlled replay, the reviewer approved a known graph bug twice. The more promising result came from giving the repair step better evidence from the compiler.

On December 16, 2026 we ran GPT-6 Luna at medium effort on six bounded Rust changes and one historical request from Swarmspace. Each workflow had the same public examples, budget and hidden grader. Each row here represents one attempt per workflow. The [final run plan](final-plan.json) pins the coordinator, task order, model and harness. The first comparison and focused replays below explain what changed during the experiment.

## Final build against solo Codex

| All seven requests | Solo Codex | Swarmspace with independent review |
|---|---:|---:|
| Passed independent grading | 6/7 | 6/7 |
| Reported complete and passed grading | 6/7 | 6/7 |
| Elapsed seconds | 219.48 | 426.98 |
| Weighted usage | 1,947,311 | 4,673,192 |
| Model calls | 8 | 27 |

The final build took 94.5% more time and used 140.0% more weighted tokens than solo. Its design and review calls used 1,971,369 units and about 148 seconds, excluding checkout overhead. The [final workflow](final.csv) ran after the protocol changes. The [solo controls](trials.csv) are the seven fresh solo runs from the interleaved comparison below. We kept those results fixed for this second pass. The different run times and order can affect latency and caching.

| Request | Solo seconds | Swarm seconds | Solo grade | Swarm grade | Source review |
|---|---:|---:|---|---|---|
| W1 | 26.03 | 52.78 | Passed | Passed | pass |
| W2 | 23.01 | 59.62 | Passed | Passed | pass |
| W3 | 29.36 | 43.51 | Passed | Passed | pass |
| W4 | 26.95 | 52.07 | Passed | Passed | pass |
| W5 | 21.92 | 60.99 | Passed | Passed | pass |
| W6 | 31.06 | 58.96 | Passed | Passed | pass |
| R1 | 61.15 | 99.05 | Failed | Failed | pass |

On W2 the executable example caught a missing `RunDisposition::outcome_counts` method after the workers finished. The scoped repair recovered before review began. The public example and the independent grader then passed. This illustrates a useful division of labor. A project check can surface an exact failure and the repair can act on that evidence.

On W5 the reviewer's first reply contained extra data after the JSON array. One repeat produced a valid verdict on the unchanged code. That saved a correct patch from being blocked. Review required three calls in total on this request. Across W2, W4 and W5 alone, the final workflow consumed 2,061,638 weighted units, exceeding solo's total for all seven requests.

W3 passed the hidden out-of-order dependency example. The reviewer's own graph compared `[0, 2, 3]` with `[0, 1, 3]`. Both are in increasing numeric order. W6 again hit E0716 on the temporary result of `parse_json` and recovered with one worker retry.

Across W1–W6, both workflows passed all six. Solo took 158.33 seconds and 1,606,408 weighted units. Swarmspace took 327.93 seconds and 4,010,828 units. The design and review calls accounted for 124.32 seconds. Even subtracting that time leaves 203.61 seconds. A review-disabled comparison would need fresh runs to account for differences in patches, retries and caching.

On the historical R1 request, **both workflows reported success and parsed only three of the four hidden diagnostic lines**. The final Swarmspace worker and the case designer independently read the word “For” in the goal as part of a literal log prefix. The reviewer accepted that interpretation. It also discarded two expectations for inputs that omitted the required word “Test”. Withholding policy examples could not resolve an ambiguity in the goal itself. All seven final source reviews passed and none triggered a correction.

The next experiment should use trusted, executable project checks. For this parser, give both workflows literal log fixtures and reserve variants from real test output for grading. For the graph code, generate small graphs with shuffled node IDs and compare to an exhaustive reference implementation. Run the same starting failures repeatedly with and without diagnostic hints, with source review disabled. A useful comparison would record extra defects caught, correct branches blocked, time and usage per accepted patch.

## Initial interleaved comparison

Before adding evidence retries and withholding public examples during case design, we ran each request once per workflow in the earlier benchmark order. We preserved every result, including invalid reviews.

| Seven requests | Solo Codex | Swarmspace with review |
|---|---:|---:|
| Passed independent grading | 6/7 | 6/7 |
| Reported complete and passed grading | 6/7 | 4/7 |
| Reported complete but failed grading | 1 | 0 |
| Total elapsed | 219.48 s | 362.51 s |
| Weighted usage | 1,947,311 | 4,098,718 |
| Model calls | 8 | 23 |

Swarmspace took 65% longer and used 110.5% more weighted tokens. The case designer and reviewer accounted for 1,617,332 units (39% of all Swarmspace usage) and about 97 seconds of call time. Removing their elapsed time arithmetically would leave about 266 seconds. That calculation excludes interaction effects and cannot predict the result of a separate run with review disabled.

| Request | Solo seconds | Swarm seconds | Independent grading | Review result |
|---|---:|---:|---|---|
| W1 · sizes and digests | 26.03 | 45.40 | Both passed | Passed |
| W2 · pretty JSON and totals | 23.01 | 46.81 | Both passed | Passed |
| W3 · escapes and longest chain | 29.36 | 49.51 | Both passed | Passed |
| W4 · transitive blockers | 26.95 | 35.24 | Both passed | Empty case list |
| W5 · TOML conversion | 21.92 | 46.23 | Both passed | Unsubstantiated mismatch |
| W6 · event lookup | 31.06 | 61.08 | Both passed | Passed after a worker retry |
| R1 · disk reporting and Swift diagnostics | 61.15 | 78.24 | Both failed | Empty case list |

[Individual timings and usage](trials.csv) include the separate manual split. All the named executable checks passed by the end of each matched trial. The external grader ran after submission.

### What the extra calls did

- **Two false stops.** The W4 designer returned `[]`. On W5 the reviewer considered a different JSON member order a failure, even though the request defined an object. Its asserted source snippet `map.iter()` was absent. Swarmspace rejected this evidence before it could authorize an edit. Both patches passed the grader.
- **One undiagnosed defect.** On R1 both implementations expected a literal `For Test Case` prefix. The original request used “For” to introduce examples in prose. The hidden input began with `Test Case`, as in the implementation from project history. Both dropped one of four lines. The Swarmspace stop came from another empty case list. It gets no credit for detecting that bug.
- **One recovery.** W6 hit the same E0716 borrow error that required two retries in the earlier comparison. This time both workflows corrected the expression on the first retry. Their first submissions varied, so this alone cannot establish a feedback effect.
- **No demonstrated gain from review in the paired run.** Both W3 solutions passed the out-of-order graph case this time. The new reviewer saw a simple chain resembling the public example. Passing the hidden case was a property of the generated solution. We separately tested the prior faulty patch.

### Manual split and grader sensitivity

The two-worker R1 diagnostic took 65.80 seconds and 521,474 weighted units. The case designer returned an empty array. The original hidden test failed because the worker placed a low-disk warning in the human-readable summary. The check required an entry in `RepoInitPlan.warnings`. The request asked for a warning below 8 GiB and did not specify its storage location.

In a separate check on the exact same frozen export, we let the warning assertion accept either the original field or a summary line containing both “warn” and “disk”, case insensitive. All remaining assertions passed, including the Swift examples. We kept the original failure in [trials.csv](trials.csv). The manual split was excluded from the seven pairs either way. Pinning the intended warning location and quoting literal log inputs explicitly would improve the next benchmark.

## Follow-up experiments

We kept the original comparison intact after discovering the invalid review responses. These separate tests exercise specific mechanisms on selected inputs. Their times and usage are additional costs outside the paired totals.

### Recovery with identical broken code

The starting patches are the exact rejected W5 and W6 file contents from the earlier experiment. The test runner verified the reconstructed file hashes and triggered the real compiler errors. The two builds saw identical initial submissions for each task and used automatic routing with review off. The scripted first call is excluded from model counts and included in elapsed time. All subsequent calls were live.

| Initial failure | Earlier loop | New loop |
|---|---|---|
| W5 · E0277 type inference | Passed in 1 call, 34.46 s | Passed in 2 calls, 50.38 s |
| W6 · E0716 temporary borrow | Failed after 2 calls, 45.00 s | Passed in 1 call, 19.28 s |
| Total | 1/2, 79.46 s, 614,693 units | 2/2, 69.66 s, 636,799 units |

[Recovery trial data](retries.csv) show three live calls per version. The new loop took 12% less time in total with 3.6% more usage. The new W5 retry repeated the original error. The final prompt identified the repeat despite different compiler temp directories, requested a different approach and the repair succeeded. The earlier W6 loop produced the same E0716 error twice after the initial failure. One observation per build on two selected defects is weak evidence. The most useful next experiment is to repeat this comparison on more rejected patches with review disabled.

### Invalid review evidence

The initial coordinator stopped when the designer returned no cases or the reviewer cited nonexistent code. The updated build allows **one additional response per invalid stage** within the same deadline. A runner error, a modified checkout or a path outside the authorized files still stops the session. The original patch and failed review responses were replayed up to the point of failure. Only the subsequent calls were live. The comparison above includes the original stops and excludes the follow-up calls.

The [three replays](reviews.csv) used five live calls and 662,068 weighted units. The W4 retry recovered a valid review on a correct patch. W5 returned invalid JSON on retry and stopped. R1 returned valid cases and an approving review but failed the same Swift assertion in grading. Three of its four cases concerned disk reporting. The fourth covered a different Swift format.

### Replay of an earlier missed defect

We injected the exact W3 implementation from [the first benchmark](../solo-vs-auto/README.md) without supplying its failing test to the workers. It passes the public checks and assumes graph indices are already in dependency order. The [initial independent review](challenge.csv) approved it. Its only graph case repeated the public example. The grader showed that a chain starting at index 3 was missing a node.

We then withheld policy examples from the case designer, leaving the task text, base and reviewer prompt intact. In the [second challenge](blind.csv), the designer produced a new graph with equal-length chains. All edges still ran from a lower number to a higher one. Both reviewers approved the same faulty code. For a graph algorithm, a deterministic test that renumbers nodes and checks the result against exhaustive traversal on small graphs would exercise the relevant assumption directly. That targeted test belongs to the project. The comparison did not give such a test to either coding workflow.

## Why these designs

| Approach | Evidence and engineering decision |
|---|---|
| Independent test construction | [UTBoost](https://arxiv.org/abs/2506.09289) found incorrect patches that passed the original test suites. [ExecCritic](https://arxiv.org/abs/2609.09133) found that changing the quality of generated tests could either help or hurt a fixed repair agent. Swarmspace separates case generation from editing and freezes the cases for a correction. |
| Source review with evidence | [An empirical audit of patch judges](https://drops.dagstuhl.de/entities/document/10.4230/LIPIcs.ESEM.2026.21) reports problems with reviewer explanations and the way evidence is presented. We require one trace per case and verify a literal source citation for each reported mismatch. The reviewer can still infer the wrong behavior. We measure the candidate with separate executable tests. |
| Failure-directed correction | [Self-Debugging](https://arxiv.org/abs/2304.05128) evaluated reusing failed programs with feedback. [A study of code-change instructions](https://www.mdpi.com/2673-2688/7/10/392) separates the value of changing the previous answer from acting on error details. The retry now receives the source expression, location and compiler suggestions when available. A repeated diagnostic prompts a different approach. |
| Bounded attempts | [A study of repair budgets](https://arxiv.org/abs/2607.05197) reports diminishing returns across the workflows it evaluated. We retained the existing single resume and one scoped correction. Reviewers cannot grant another edit attempt or expand the list of files. |

The research supports testing these hypotheses. It does not establish an effect size for this model or repository. The implementation uses the same model in separate sessions, so the sessions can still share blind spots. Generated cases are **source-level thought experiments**. They are never executed as arbitrary reviewer-supplied code. Trusted project commands remain the executable checks. See the [policy guide](../../../../docs/goal-sessions.md#independent-review) for configuration and limitations.

## Method

- One macOS arm64 machine, GPT-6 Luna at medium effort, ephemeral Codex sessions. The runner limited each coding call to its assigned files. Case designers and reviewers had read-only access. The controller ran the tests. Both workflows got the same goal, public example, files, model settings and per-request ceilings of 360 seconds and 2.5 million weighted units.
- [The earlier trial](../solo-vs-auto/README.md) supplied the exact order, original W1–W6 and historical R1 sources, public examples, tests and scorer. The runner checked the goal, replay script and sandbox wrapper hashes before starting. Solo ran again on every task. The automatic route allowed up to two workers and enabled independent review plus feedback for the public check. The manual R1 split was a separate diagnostic.
- Timings include calls, checks, coordination and recovery, excluding setup and independent grading. Usage weights each fresh input token at 10, cached input token at 1 and output token at 50. These units are a proxy for model use. They do not estimate a bill. The review-only time column sums the intervals between each review call's start and meter files. It excludes checkout overhead.
- For each trial the harness froze the last submission, checked scope and ran the gate, example and hidden suite on an export. Hidden failures were withheld from every model call. The CSV distinguishes `passed` (independent grading within budget), `claimed` (workflow finished successfully) and `accepted` (both). A blocked branch can contain a correct patch.
- Each pair ran once on one repository with specified filenames. The tasks have been used before. Results do not measure large migrations, unfamiliar projects, developer supervision, code review time or long-term maintainability. Response latency, usage and success vary even with unchanged prompts. Differences across runs are descriptive.

## Reproduction

Run from this source checkout with the desktop Codex executable in `CODEX_APP_RUNTIME_CLI_PATH`. The comparison and diagnostic scripts launch live sessions and consume usage. Run each command to completion before starting the next. Keep the working directory private and outside the repository.

```sh
set -eu
dest=$(mktemp -d /private/tmp/swarm-review.XXXXXXXX)
export SWARM_HOME="$dest/home"
results=bench/results/2026-12-16/verified-vs-solo
cargo build --release --locked -p swarm-cli
bin="$PWD/target/release/swarm"
uv run --offline --no-project python -B "$results/compare.py" "$dest/live" "$bin"
uv run --offline --no-project python -B "$results/summarize.py" "$dest/live" "$dest/trials.csv"
```

[compare.py](compare.py) runs the seven paired requests plus the manual split. [plan.json](plan.json) identifies the binary and inputs used for the measured comparison. The working version now includes the bounded retry for invalid evidence and withholds policy examples during case design. New runs will include these changes. No test, hidden example, grader or scoring rule was changed in response to a submission.

For the follow-up repair experiment, rebuild the earlier coordinator with the same worker-context fix. [failures.json](failures.json) stores only line edits to three baseline submissions and their resulting file hashes. [retry.py](retry.py) reconstructs the exact rejected files and injects them once in the first worker. All recovery calls use live Codex. Each workflow runs the same tests on the same baseline. Independent review is disabled for these four trials to isolate recovery. The order is reversed on the second task.

```sh
mkdir "$dest/before"
git archive 0421f74 Cargo.toml Cargo.lock rust-toolchain.toml crates plugins README.md |
  tar -x -C "$dest/before"
for file in context_pack.rs cochange.rs run/worker.rs
do
  cp "crates/swarm-queue/src/$file" "$dest/before/crates/swarm-queue/src/$file"
done
(cd "$dest/before" && cargo build --release --locked --offline -p swarm-cli)
uv run --offline --no-project python -B "$results/retry.py" "$dest/retries" \
  "$dest/before/target/release/swarm" "$bin"
uv run --offline --no-project python -B "$results/summarize.py" "$dest/retries" "$dest/retries.csv"
uv run --offline --no-project python -B "$results/challenge.py" "$dest/challenge" "$bin"
uv run --offline --no-project python -B "$results/summarize.py" "$dest/challenge" "$dest/challenge.csv"
```

[challenge.py](challenge.py) starts with the earlier W3 submission, using one worker to reproduce the combined patch. All subsequent calls are live. This deliberately selected example measures behavior on a known bug and is excluded from the paired totals.

[recheck.py](recheck.py) is specific to the three stopped automatic reviews in the original private run. It takes that run directory, a new output directory and the updated binary. It replays the candidate and the originally invalid evidence, then delegates subsequent calls to Codex. It requires the original unredacted trial files. The Rust integration tests cover the same failure modes offline without those files.

To run the final automatic workflow alone in the original task order, use [final.py](final.py). The original solo rows from [trials.csv](trials.csv) are the controls for that comparison.

```sh
uv run --offline --no-project python -B "$results/final.py" "$dest/final" "$bin"
uv run --offline --no-project python -B "$results/summarize.py" "$dest/final" "$dest/final.csv"
```
