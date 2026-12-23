# Live comparison on five Python projects

**Solo Codex passed all 60 issue attempts and had the lowest estimated
cost per correct fix.** The parallel script finished 11.15 seconds sooner
overall but missed four fixes. Swarmspace passed two more attempts than
the script and took 30% longer. Compared with solo, Swarmspace took 28%
longer and used about three times the estimated spend.

| Workflow | Correct by round | Total | Seconds | Seconds/fix | Calls (retries) | Est. USD | Fixes/USD |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Solo Codex | 20, 20, 20 | 60/60 | 527.50 | 8.79 | 18 (3) | 0.204 | 293.5 |
| Parallel script | 18, 19, 19 | 56/60 | 516.35 | 9.22 | 63 (3) | 0.433 | 129.4 |
| Swarmspace | 20, 19, 19 | 58/60 | 672.75 | 11.60 | 62 (2) | 0.617 | 94.0 |

Each project cell gives correct attempts out of 12 and total elapsed seconds.

| Project | Solo Codex | Parallel script | Swarmspace |
| --- | ---: | ---: | ---: |
| Click | 12 · 114.39 s | 12 · 79.36 s | 12 · 116.31 s |
| Marshmallow | 12 · 80.44 s | 11 · 120.13 s | 12 · 144.65 s |
| Packaging | 12 · 69.86 s | 12 · 58.45 s | 12 · 89.52 s |
| Platformdirs | 12 · 135.24 s | 9 · 174.06 s | 10 · 210.86 s |
| sqlparse | 12 · 127.57 s | 12 · 84.35 s | 12 · 111.41 s |

The script was fastest in eight of 15 matched trials, solo in seven and
Swarmspace in none. A single trial accounts for more than the script's
overall time advantage. In round three on sqlparse, solo took 65.88
seconds and the script took 22.22. Solo finished sooner in each of the
first two rounds across all projects combined.

## Where the fixes failed

All 45 final submissions passed the selected regression suites and stayed
in scope. Two issues account for all six misses.

- **Platformdirs drive roots.** Solo recovered on retry in all three rounds.
  The script failed twice per round. Swarmspace passed on its first attempt
  in round one, then failed both attempts in rounds two and three. The
  failed parallel retries tested for a six-character drive after
  `ntpath.splitdrive`. On Python 3.12, the drive component of
  `\\?\C:work` includes the word `work` and is ten characters long. The
  guard never ran. Solo's round-two retry checked the path before splitting.
- **Marshmallow null handling.** In round one the script's later required
  field change replaced a null input with a sentinel before validation.
  The combined patch passed every public example but accepted null even
  with `allow_none=False`. Only the withheld example caught this.

## What the timing measures

The queue accepted 58 of 62 submissions. Four failed acceptance and none
had merge conflicts. Across 15 trials, setup plus final grading took
about 35 seconds per workflow. Dispatch, editing, integration and retries
accounted for the remaining 493 seconds solo, 481 scripted and 638 queued.

**Sandbox caveat.** The standard Swarmspace prompt asked workers to run
`sh .swarm/accept`. The Codex sandbox denied at least one command containing
that check in every queued call. Across all command types the logs show
116 denials in 62 queued calls, two in one solo call and two in one script
call. The coordinator ran all 62 queue acceptance checks separately.
The final grader also ran independently. This configuration measures
the cost of those unsuccessful worker attempts alongside normal queue
work. It cannot isolate queue overhead.

For the next comparison, first verify that a worker can run the public
check under the same permissions or keep checks coordinator-only in all
three prompts. Then test whether showing a concrete failing value on
retry prevents the repeated drive-root error. Keep withheld examples
private throughout.

## How to read the counts

Three rounds repeated the same 20 historical Python issues. Each round
ran all three workflows on each project, rotating who went first. Each
trial started from a fresh export of the same pinned tree and covered
four issues. That gives 45 trials and 60 chances to pass per workflow.
The [qualification records](../campaign/qualification.json) match the
live fixtures. All 40 public and withheld examples failed on the starting
trees and passed on the combined upstream fixes.

A fix counted only if the final combined patch stayed in scope, passed
the selected upstream suite and passed both examples for that issue in
fresh checkouts. Only public results informed retries. There were no
injected failures. Solo received one backlog. The script dispatched
dependency waves and Swarmspace used its queue and normal worker
instructions. Both parallel workflows had four slots. Each workflow had
180 seconds per issue per pass, pooled for solo, and one retry opportunity.

Elapsed time includes setup, execution, integration, retries and grading.
It excludes downloads, qualification and human review. Review time was
unmeasured. The estimates use the [repository rates](../../../../crates/swarm-queue/src/cost.rs)
of $0.50 per million uncached input tokens, $0.05 cached and $3 output.
All 143 scored calls had usage records, including the eight retries.
The three workflows together cost an estimated $1.25. Actual billing
may differ.

## Run record

We ran `swarm 0.4.0-dev` at `3b02e52` on macOS arm64 with Python 3.12.16,
Codex CLI 0.179.0 and `gpt-6.1-terra` at medium effort. Two failed
launches produced no usable model usage records and were excluded.
The older CLI could not run this model. After switching CLIs, the first
queue launch hit nested macOS sandboxing. We kept the two completed
Click baselines, corrected the launcher and continued in the planned
order from the first queue trial. Every scored queue run used Codex's
checkout permissions without an additional outer Seatbelt sandbox.
The separate gate sandbox stayed active for all three workflows.

The [archive](results.json) contains the order, binary hashes, trial
timings, usage, queue summaries, test outcomes, final tree IDs and patch
digests. Worker transcripts and patches remain private. See the
[protocol](../../../campaign/README.md) for issue selection and exclusions.
These are small published fixes a model may have seen, with selected tests
and finite examples. Repetition measures consistency on this sample.
It does not extend coverage to 60 distinct bugs.

Regenerate the aggregate and per-trial tables offline from the repository root.

```sh
uv run --offline --no-project python -B bench/campaign/report.py \
  bench/results/2026-12-21/campaign-live/results.json --usd-per-million 0.50 0.05 3
```
