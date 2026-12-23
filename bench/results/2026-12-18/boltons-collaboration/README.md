# Boltons pilot · 18 December 2026

Adaptive solved 8 of 18 attempts and collaboration off solved 6 of 18.
**No worker used peer communication or changed the plan.** Every trial
started with a single issue in a single file. These runs measure what
happened when adaptive features were available. They provide no evidence
that using those features improved outcomes. Keep collaboration opt-in
and use interdependent assignments to test it directly.

## What passed

| Metric | Off | Adaptive |
| --- | ---: | ---: |
| Full fixes | 6/18 | 8/18 |
| Public example passed | 17/18 | 15/18 |
| Withheld cases passed, including partial credit | 21/48 | 26/48 |
| Existing test regressions | 0 | 0 |
| Runs ending without an accepted patch | 1 | 3 |
| Median submission time | 31.63 s | 31.81 s |
| Total submission time | 603.28 s | 675.38 s |
| Worker calls including repairs | 18 | 20 |
| Fresh input tokens | 255,400 | 281,958 |
| Cached input tokens | 2,253,296 | 2,433,665 |
| Output tokens | 16,505 | 18,515 |
| Estimated total cost | $0.05633 | $0.06179 |
| Estimated cost per full fix | $0.00939 | $0.00772 |

A passing example was weak evidence of a complete fix. Of 32 submissions
that passed their public example, 18 missed at least one withheld case.
All 32 accepted patches changed only the assigned file. The four
unsuccessful runs left the base unchanged. Its B03 group already passed
one case, which is included in the case count.

| Issue | Off, fixes in 3 attempts | Adaptive, fixes in 3 attempts | Withheld cases per attempt |
| --- | ---: | ---: | ---: |
| B01 · iterutils | 3 | 3 | 1 |
| B02 · strutils | 3 | 3 | 1 |
| B03 · tbutils | 0 | 1 | 2 |
| B05 · timeutils | 0 | 1 | 2 |
| B06 · tableutils | 0 | 0 | 4 |
| B18 · ioutils | 0 | 0 | 6 |

Both modes solved six matched pairs. Adaptive alone solved B03 in the
first repetition and B05 in the third. Off alone solved none. Both missed
ten pairs. Only two pairs differed, and these are repeated attempts at
six issues. The result is too small to establish a reliable advantage.

## Where the time went

Across all 36 runs, submission took **21 min 19 s**. Independent grading
added **41.37 s** across the frozen candidates. The largest interval,
**18 min 8 s** (85% of submission time), was inside a Codex session with
no separately observable tool running. The trace cannot distinguish
generation, network delay, provider queuing or buffered tool output there.

| Non-overlapping submission time in seconds | Off | Adaptive |
| --- | ---: | ---: |
| Session with no observable tool | 510.138 | 577.957 |
| Preparation, integration and unclassified queue gaps | 56.724 | 59.172 |
| Queue verification including baseline | 21.245 | 22.399 |
| Observed worker tests | 8.795 | 9.502 |
| Initial checkout and setup | 4.409 | 4.228 |
| Acceptance checks | 1.278 | 1.401 |
| Observed edit operations | 0.673 | 0.698 |
| Other observed worker tools | 0.019 | 0.011 |
| Commands referencing Swarm helpers | 0.003 | 0.007 |
| **Total** | **603.284** | **675.375** |

- Worker sessions summed to 519.63 s off and 588.18 s adaptive. These
  durations overlap the wall clock above. Two adaptive B05 repairs
  used 65.68 s of session time and both failed acceptance. The remaining
  public failures were B18 off in repetition two and B03 adaptive in
  repetition three. Every failed run counts toward time and cost.
- The observer timestamped runner events on receipt. It saw 41 edit
  operations and 82 test commands. Paired events sometimes arrived almost
  together. Durations for these actions can be severe underestimates.
  Measured edit time cannot tell us how long the model spent coding.
  Coordinator checks used start and finish markers. Tests took priority
  over worker actions and were excluded from the residual queue interval.
- The 42 commands referencing helper paths could include inspection.
  Swarm recorded zero messages, notes, new tasks, plan changes, requeues,
  parked time or question waits. No test retries occurred. No dependency,
  worker-slot, build-slot or memory wait was identified. Uninstrumented
  time remains unclassified. Provider wait was unavailable separately.
- The submission clock runs from trial setup through candidate export.
  Grading was 20.84 s off and 20.53 s adaptive. Neither clock includes
  building the harness, qualifying controls or testing Swarmspace itself.

## Method

The pilot used the merged Swarmspace revision `22bd8a72e633`. Both arms ran the
same pinned debug executable. The [trial records](results.json) include its
SHA-256, base commit, control hashes, trial order, verified Git tips, trees,
usage, activity totals and grades. The new activity panel was developed
separately during the pilot. A local observer measured these runs.

Each trial started with one historical issue, one named file, its public
example and the same initial assignment in a fresh local checkout with an
isolated Swarm home and ephemeral Codex session. We reused the
[Boltons controls](../../2026-12-16/real-codex-vs-swarm/controls.json),
[public examples](../../2026-12-16/backlog/requests_public.py) and
[project grader](../../2026-12-16/backlog/project.py). Before dispatch, all
26 control checks behaved as expected. The existing suite passed on both
base and reference. Each public example and private group failed on base
and passed on reference. A group failure can include some passing cases.

Trial pairs ran serially. Mode order alternated by issue and reversed in
the second repetition, giving each mode nine first positions. Each call
used Codex `gpt-6-luna` at medium reasoning effort, without web search
or nested agents. Local `swarm run` supported both modes with the same
two worker slots, train queue, repair enabled, no auto-merge, no persistent
memory, no warm slots and no build broker. Worker file permissions and
the gate sandbox were the same in both arms. The `paths` task header
was ignored by this CLI. Each prompt specified its target and the scorer
independently required a change to that file alone, as a regular file.

Limits were 300 seconds per worker, 60 seconds per check, 360 seconds to
freeze a submission and 4 million weighted tokens per trial. The token
limit was a scoring condition. No private candidate tests ran until all
36 submissions were frozen. The grader checked each verified tip against
its review branch and exported tree, then ran the existing suite (154
tests, one deselected), the public example and that issue's withheld
regressions. An unsuccessful run without a patch was graded on base. A
full fix required a successful in-scope submission within both limits,
passing every check. No attempts were dropped.

Costs use the [prior protocol's fixed estimates](../../2026-12-17/validation/protocol.md)
of $0.10 per million fresh input tokens, $0.01 cached and $0.50 output.
Cost per fix divides the estimate for all calls in the arm by its full
fixes. These estimates exclude local compute and do not measure billing.

The [activity trace](activity.jsonl) contains one row per trial. Each event
gives seconds since setup began, the actor and the observed category.
Check identifiers are local to each trial.

Run `uv run --offline --no-project python -B audit.py` here to replay the
clocks and check paired order, scores and token accounting. This audit needs
no credentials. It recomputes the report from the records without running
models or executing submitted code. The archive excludes worker logs,
private tests, prompts and executable patches.
