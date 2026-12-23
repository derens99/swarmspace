# Parallel GPT-6 Luna teams on 20 real Boltons issues

**Ten workers delivered the most correct fixes per minute. Three had the
lowest estimated token cost per fix among the five team sizes.** Twenty
delivered one more correct fix per run than ten, at 57% more elapsed
time and 69% more model spend per run on average.

We ran the same 20 historical maintenance requests twice at each team
size. Each run produced one local review branch. A fix had to pass its
public example and every selected upstream regression for that issue.
All final branches passed the 340 existing tests in the gate. Each round
used the same issues, so there are 20 distinct issues and 40 attempts
per team size.

| Workers | Correct in R1 / R2 | Correct overall | Seconds R1 / R2 | Fixes/min | Est. USD/run | Est. USD/fix |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 0 / 0 | 0/40 | 5.4 / 14.3 | 0 | 0.00121 | undefined |
| 3 | 13 / 11 | 24/40 | 52.0 / 52.8 | 13.74 | 0.01283 | **0.00107** |
| 5 | 12 / 8 | 20/40 | 49.3 / 46.7 | 12.50 | 0.01594 | 0.00159 |
| 10 | 15 / 15 | 30/40 | 40.1 / 39.7 | **22.55** | 0.02630 | 0.00175 |
| 20 | 16 / 16 | **32/40** | 79.0 / 46.5 | 15.30 | 0.04432 | 0.00277 |

The ten main runs used 78 metered sessions and an estimated $0.20122.
Including the extra solo and sequential checks, the 14 runs used 86
sessions and an estimated $0.23235.
Throughput and unit cost include unsuccessful work. We used fixed token
prices for comparability. The estimates exclude local compute, independent
grading and any difference between the price model and actual billing.

## How much did parallel execution help?

The one-worker times reflect early exits. Both original solo sessions
interpreted a parent-directory restriction as blocking edits, despite an
explicit checkout exception. The second session could read the source.
Two additional solo sessions with identical settings scored 0 and 2.
One stopped after a patch failure and the other addressed only the first
two issues. Pooling all four gives 2/80 in 91.4 seconds and $0.00477 per
fix. These failures make a speedup claim against a diligent solo developer
unreliable.

We repeated the three-worker assignments with a single slot. Both
schedules verified **24/40**, with some differences in which issues
passed. Running three sessions concurrently delivered **2.39 times as
many verified fixes per minute** at 6.8% higher estimated cost per fix.
This comparison holds the split and session count fixed. It gives the
clearest evidence for a speed gain from parallel execution.

| Three sessions | Correct in R1 / R2 | Mean seconds | Fixes/min | Est. USD/fix |
| --- | ---: | ---: | ---: | ---: |
| Sequential | 12 / 12 | 125.3 | 5.75 | 0.00100 |
| Concurrent | 13 / 11 | 52.4 | 13.74 | 0.00107 |

All requested session counts overlapped in both rounds. At 10, all ten
sessions were open together for 17.9 and 13.7 seconds. At 20, the
corresponding times were 21.0 and 18.8 seconds. The average numbers of
active sessions over the full 20-worker runs were 8.03 and 12.52. The
first run waited for a time-zone session lasting about 74 seconds. Tool
use and provider waits count as session time.

## Did larger teams solve harder problems?

Ten and twenty both solved the same 15 issues in both rounds. Twenty
also fixed the time-zone fold in round one and floating-point ranges in
round two. Three issues resisted every main team. They involved traceback
alignment, table formatting and spooled streams. The first 20-worker
branch passed **all 20 public examples** but failed withheld cases on
four issues. Counting merged patches or passing examples would overstate
quality.

The number of fixes did not increase at every step. In round two, two
of five patches failed the existing suite. The queue rejected all four
issues in each patch together. The ten-worker run lost one patch covering
a single issue. Neither 20-worker run had a merge conflict or rejection.
Smaller assignments can limit the cost of a bad change.

No team sent a message or posted a note. Increasing team size also changed
the prompt size, patch boundaries and total model spend. This experiment
shows how much work different configurations delivered on one backlog.
It cannot establish that agents reason better together or that ten is
optimal on other repositories. The main comparison has two repetitions
on one machine. The scheduling control was added after seeing solo exits.

[Protocol and rerun commands](protocol.md) · [Per-session usage and scores](results.json)
· [Offline audit](audit.py) · [Live driver](../../../protocols/luna_width.py)
