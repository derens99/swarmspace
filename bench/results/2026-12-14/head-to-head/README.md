# Swarmspace, Codex worktrees and Gas Town on the same tasks

**December 14, 2026.** Swarmspace and scripted worktrees finished all six
trials each. Their two-worker medians differed by 0.1 seconds. At five
workers Swarmspace took 4.9 seconds less at the median and cost about 5%
more in estimated model usage per run. Worktrees were faster in one of
the three five-worker rounds. This sample is too small to establish a
general speed advantage.

Gas Town's two shortest five-worker trials stopped with a feature missing.
Its only complete five-worker trial took 87.4 seconds. These results cover
a headless crew and queue with scripted Refinery actions. They cannot
establish how a full autonomous Gas Town deployment would perform.

## Outcomes

Each row covers three repetitions. Times and API-equivalent USD are medians
per trial through the last attempt, including unsuccessful trials and retries.
The first two score columns count independent feature checks. A complete run
also passes the visible suite, the baseline regression case and, for five
workers, the interaction between the two discounts.

| Workers | Workflow | Seconds | USD | First pass | After retry | Complete runs | Extra worker turns | Runs needing follow-up |
| ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 2 | Swarmspace | 37.6 | $0.00489 | 6/6 | 6/6 | 3/3 | 0 | 0 |
| 2 | Codex worktrees | 37.7 | $0.00330 | 6/6 | 6/6 | 3/3 | 0 | 0 |
| 2 | Gas Town | 54.2 | $0.00367 | 6/6 | 6/6 | 3/3 | 0 | 0 |
| 5 | Swarmspace | 67.4 | $0.01238 | 11/15 | 15/15 | 3/3 | 4 | 0 |
| 5 | Codex worktrees | 72.3 | $0.01174 | 11/15 | 15/15 | 3/3 | 4 | 0 |
| 5 | Gas Town | 65.8 | $0.01173 | 11/15 | 13/15 | 1/3 | 4 | 2 |

**The existing tests passed on all 27 scored attempts.** Every first attempt
with five workers missed at least one requested feature. Rejected changes
never reached the scored tree, so the existing suite could still pass.
The independent checks made this visible.

### Recovery and human effort

No person edited a patch, resolved a conflict or chose which task to retry
inside a trial. The controller launched one retry for each rejected or
empty submission. All three workflows needed four extra worker turns
across three five-worker trials.

| Workflow | Initial conflicts | Initial test failures | Initial empty patches | Empty retries | Outstanding work after retries |
| --- | ---: | ---: | ---: | ---: | --- |
| Swarmspace | 2 | 2 | 0 | 0 | None |
| Codex worktrees | 1 | 1 | 2 | 0 | None |
| Gas Town | 1 | 2 | 1 | 2 | Volume discount in rounds 1 and 3 |

In those two Gas Town retries the worker reported implementing the feature
but left no patch. Both the volume and combined discount checks failed.
Two worktree workers also claimed the volume change without producing
patches on the first attempt. Their retries succeeded. This points to the
value of checking the delivered behavior. It does not identify the cause
of the empty responses.

The follow-up count is a measure of unfinished work after automation. It
cannot tell us how many human minutes would have been needed. Swarmspace
supplied its own integration and resume logic. The benchmark supplied the
Git operations, test decisions and retries for the worktrees, plus the
Refinery steps for Gas Town. Installation, scripting and human review time
are outside the measurement. During setup an older Codex CLI could not
read the local configuration and the first Beads version failed to
initialize. The versions below worked across the measured trials.

## Timing and cost detail

| Workers | Workflow | Round 1 (s) | Round 2 (s) | Round 3 (s) | Median first attempt (s) | Median including workspace setup (s) |
| ---: | --- | ---: | ---: | ---: | ---: | ---: |
| 2 | Swarmspace | 62.703 | 37.565 | 33.713 | 37.565 | 37.565 |
| 2 | Codex worktrees | 49.218 | 37.672 | 29.268 | 37.672 | 37.726 |
| 2 | Gas Town | 54.174 | 58.251 | 41.332 | 54.174 | 60.304 |
| 5 | Swarmspace | 67.406 | 70.242 | 55.085 | 35.779 | 67.406 |
| 5 | Codex worktrees | 58.706 | 72.338 | 73.480 | 41.599 | 72.491 |
| 5 | Gas Town | 65.828 incomplete | 87.382 | 53.984 incomplete | 46.943 | 73.752 |

The clock includes the baseline, parallel inference, integration gates,
queue operations and any retries. Independent scoring is excluded.
Swarmspace creates its private clones on the clock. The last column adds
the reset of a prebuilt worktree pool or creation of a Gas Town rig and
crew. One-time provisioning is excluded for all three. Each workflow ran
first, middle and last once per workload. The workload changes when the
team grows, so the two rows for each workflow do not measure scaling.

How much of the timing gap is outside the workers? Subtract the longest
worker time from each attempt's wall time, sum across attempts and take
the median. At two workers that leaves 1.12 seconds for Swarmspace, 0.70
for worktrees and 6.01 for Gas Town. At five workers it leaves 2.23, 1.62
and 6.51 seconds respectively. This includes launch and integration delays
and hides work that overlapped with inference. Worker duration varied
enough to reverse the order of Swarmspace and worktrees.

Each workflow used 21 initial turns and four retries. The totals include
all six trials per workflow.

| Workflow | Input tokens | Cached subset | Output tokens | Estimated USD | Timed seconds | Complete trials |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Swarmspace | 1,511,048 | 1,258,165 | 26,836 | $0.05129 | 326.714 | 6/6 |
| Codex worktrees | 1,415,232 | 1,197,835 | 26,802 | $0.04712 | 320.682 | 6/6 |
| Gas Town | 1,357,076 | 1,137,001 | 25,941 | $0.04635 | 360.951 | 4/6 |

Codex reported token usage under a ChatGPT login. Applying
[OpenAI standard API rates](https://developers.openai.com/api/docs/pricing)
of $0.10 per million fresh input tokens, $0.01 cached and $0.50 output
gives **$0.14476 for all 75 turns**. Actual billing is unknown. The sample
includes variation in cache hits, model latency, generated code and retry
length. In this sample worktrees finished all six trials in 6.0 fewer
seconds in total than Swarmspace despite the difference in medians.

## Reproduce and inspect

- [Protocol and commands](../../../head_to_head/README.md) cover the two
  independent tasks, the three additional modules and two overlapping
  pricing tasks in the five-worker workload, the retry limit and the checks.
- [Trial records](runs.json) include the prompt hashes, model settings,
  usage, outcomes, times and tree IDs in execution order.
  [Integrated patches](patches.json) are keyed by tree ID. Repeated trees
  reuse a patch. Raw worker logs stay local.
- Mac arm64, macOS 27.2, Git 2.53.0, uv 0.13.9, Python 3.14.10, Codex
  CLI 0.177.4, `gpt-6-luna` at medium effort, [Gas Town v1.2.1](https://github.com/gastownhall/gastown/releases/tag/v1.2.1),
  Beads 1.0.0 and Dolt 2.8.3. Local file remotes only.
- Swarmspace used the existing release binary from the checkout at
  `643bf5b` before the new goal and retry changes. Its SHA-256 was
  `3be6b6cc9e23ce0e693ca850e54f26d559ed8369e002c2fced2395db3098071e`.
  All trials started from fixture tree
  `c12bc7c42efb5fd936c3641dfbd1dbdb6e82e7fa`.
- The comparison supplied the same tasks directly. It did not measure
  planning, the new goal command, automatic merging into a developer's
  branch, real production repositories or the quality of human review.
