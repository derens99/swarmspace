# Three live rounds with working local acceptance

Swarmspace finished first on all 15 project rounds. Solo Codex passed every
issue and had the lowest estimated cost. The clearest result for Swarmspace
is its own change since the [first run](../campaign-live/README.md). It
passed one more issue attempt, finished 153.47 seconds sooner and reduced
estimated spend by 23%. Both baselines slowed down substantially. The
prompt and sandbox differences below limit any general speed claim.

| Workflow | Correct by round | Total | Seconds | Seconds/fix | Est. USD | Fixes/USD |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| Solo Codex | 20, 20, 20 | 60/60 | 800.23 | 13.34 | 0.296 | 203.0 |
| Parallel script | 19, 20, 19 | 58/60 | 841.97 | 14.52 | 0.719 | 80.6 |
| Swarmspace | 20, 20, 19 | 59/60 | 519.29 | 8.80 | 0.474 | 124.5 |

Each project cell gives correct attempts out of 12 and total elapsed seconds.

| Project | Solo Codex | Parallel script | Swarmspace |
| --- | ---: | ---: | ---: |
| Click | 12 · 139.62 s | 12 · 124.60 s | 11 · 96.65 s |
| Marshmallow | 12 · 170.67 s | 10 · 210.86 s | 12 · 115.76 s |
| Packaging | 12 · 132.91 s | 12 · 115.48 s | 12 · 67.37 s |
| Platformdirs | 12 · 217.04 s | 12 · 264.92 s | 12 · 147.84 s |
| sqlparse | 12 · 139.98 s | 12 · 126.11 s | 12 · 91.67 s |

## What changed for workers

| Swarmspace | First run | Rerun |
| --- | ---: | ---: |
| Correct attempts | 58/60 | 59/60 |
| Time including grading | 672.75 s | 519.29 s |
| Estimated USD | 0.617 | 0.474 |
| First-pass prompt bytes | 360,018 | 149,146 |
| Total input plus output tokens | 5,419,302 | 4,457,341 |
| Worker sessions with denied local acceptance | 62/62 | 0/60 |
| Extra model calls on resume | 2 | 0 |

All 60 queued sessions successfully ran `sh .swarm/accept`. The helper now
runs entirely in the checkout, with a resolved Python runtime. Checked
tasks naming one source file receive a small excerpt instead of the full
repository context map. First-pass prompts shrank by 58.6%. Token totals
fell 17.8%. Time and estimated cost fell in every paired Swarmspace trial.

**Four local corrections.** In all three Platformdirs rounds, the drive
path check showed `expected False, got True`. In round three a second
worker saw a backslash left in an unquoted path. Each worker fixed the
problem within its original session. The queue independently accepted all
60 submissions. No workflow needed a second call for a failed public
check. The new resume diagnostics were exercised by a separate integration
test, so these live data say nothing about their impact on recovery.

**Three withheld misses.** The script failed the Marshmallow null case in
rounds one and three. The round-three Swarmspace Click fix handled empty
option help but kept an extra space before the command deprecation label.
All public examples, scope checks and selected regression suites passed.
Workers never saw the withheld checks.

## Comparison limits

The same 20 issues ran three times. They are small published Python fixes,
and the examples cover only part of their behavior. This was one machine
and one model. The [protocol](../../../campaign/README.md) kept project
revisions, issue requests, rotating order, time allowances and grading
criteria fixed. Public checks now show the observed value on assertion
failure. The new preflight verified local acceptance and denied access
to a file outside the checkout before any live call.

The common closing sentence changed from “The controller runs all checks”
to “The controller grades independently.” All workflows could read the
same Python runtime. Only Swarmspace supplied the local helper. All 75
baseline calls tried their own `uv run` commands, compared with two of 81
previously. Logs recorded 18 denied commands in 13 solo sessions, 66 in
46 scripted sessions and nine in eight queue sessions. All were ad hoc
`uv run` commands. No local acceptance command was denied. The baseline
slowdowns of 52% and 63% make the apparent 35% and 38% Swarmspace time
advantages sensitive to how the comparison was run. For context, this
rerun's 519.29 seconds is close to the original solo and script totals
of 527.50 and 516.35 seconds. A stronger control would give all three
workflows the same runnable public checks and identical instructions about
when to use them.

## A separate experiment with fewer workers

Can the queue verify 20 behaviors while dispatching fewer than 20 tasks?
The [offline replay](grouping.json) compared one task per issue with one
per file. Both used the pinned upstream patches, deliberately omitted the
first issue of each project on the first pass and resumed incomplete work.
Both reproduced all five reference trees and passed every check.

| Policy | Planned tasks | First dispatches | Resume dispatches | Total launches | Gates | Seconds |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| One issue per task | 20 | 19 | 6 | 25 | 30 | 58.58 |
| One file per task | 13 | 13 | 5 | 18 | 23 | 48.47 |

The missing Marshmallow prerequisite deferred one issue until resume in
the first policy. Grouping put both changes in the same task. The grouped
queue used 28% fewer launches including retries and finished 17% sooner.
This measures orchestration with known patches. A real worker may take
longer on several issues, and retrying a group can repeat good work.
The grouping experiment used no model calls and contributed nothing to
the live timings above.

### What to try next

Keep an independent check for each requirement while letting scheduling
change during a run. Start related edits together, recheck all affected
requirements on each candidate and split out only unresolved work. For
the Click miss, a separate worker could derive examples for both commands
and options from the request before seeing any patch. Admit new checks
only after validating their expected behavior against the specification
and demonstrating a failure on the base. Keep the final grader private.

The next live comparison should measure time and cost to a fully correct
backlog with identical local check access. Count repeated failures and
review minutes. Grouping alone has no demonstrated live accuracy benefit.

## Reproduce the totals

The [archive](results.json) records the plan, hashes, per-call usage,
command counts, prompt sizes, queue counters, grading outcomes and patch
digests. It covers all 45 trials and 135 model calls at commit `b5c4e13`
on macOS arm64 with Python 3.12.16, Codex CLI 0.179.0 and
`gpt-6.1-terra` at medium effort. Time includes setup, dispatch, integration
and grading. It excludes qualification, sandbox preflight and human review.
Human review time was unmeasured. The estimated $1.49 total uses the same
[repository rates](../../../../crates/swarm-queue/src/cost.rs) per million
uncached input, cached input and output tokens as the first run. Billing
can differ.

```sh
uv run --offline --no-project python -B bench/campaign/report.py \
  bench/results/2026-12-21/campaign-recheck/results.json --usd-per-million 0.50 0.05 3
```
