# Scaling check-driven scheduling to a 20-issue Boltons backlog

Exploratory follow-up run against the frozen [protocol](protocol.md) and binary
from the [smaller suite comparison](../README.md). All 20 historical Boltons
issues were combined into one project backlog (`L`, 15 target files). One solo
Codex session competed against a five-worker Swarmspace team across two rounds
with reversed order. Both arms used GPT-6 Luna at medium effort, per-file write
permissions (with an explicit prompt note to try edits before reporting
permissions errors), no in-session testing, and no editing retries.

## Summary

| Two rounds (40 issue attempts) | Solo Codex | Swarmspace (5 workers) |
|---|---:|---:|
| Public examples passed | 11/40 | 31/40 |
| Independently graded fixes | 11/40 | 24/40 |
| Complete backlogs | 0/2 | 0/2 |
| Total wall time | 71.41 s | 83.60 s |
| Seconds per graded fix | 6.49 | 3.48 |
| Model sessions | 2 | 10 |
| Weighted token usage | 718,882 | 2,577,959 |
| Submissions with no changes | 0 | 0 |

## Per-round breakdown

| Round | Ran first | Workflow | Files changed | Public passed | Graded | Elapsed | Units |
|---:|---|---|---:|---:|---:|---:|---:|
| 1 | solo | Solo | 3/15 | 4/20 | 4/20 | 28.17 s | 274,164 |
| 1 | solo | Team | 14/15 | 17/20 | 13/20 | 45.43 s | 1,136,512 |
| 2 | team | Team | 11/15 | 14/20 | 11/20 | 38.17 s | 1,441,447 |
| 2 | team | Solo | 5/15 | 7/20 | 7/20 | 43.24 s | 444,718 |

## Findings

- **Solo stopped far short of the backlog.** Unlike earlier early-stop cases
  caused by perceived permission errors, both solo runs actively edited files
  and still stopped after touching only 3/15 and 5/15 files respectively.
- **Swarmspace more than doubled verified fixes (24/40 vs 11/40)** at 46%
  fewer seconds per graded fix (3.48 s/fix vs 6.49 s/fix), using 3.59× the
  weighted tokens. In round 2, Swarmspace was simultaneously faster (38.17 s vs
  43.24 s) and solved more issues (11/20 vs 7/20).
- **Worker-level integration blast radius hurt round 2.** In round 2, one
  worker owned three independent files (`boltons/tbutils.py`,
  `boltons/mathutils.py`, `boltons/listutils.py`, covering B03, B08, B10,
  B15). A single `AttributeError` in `boltons/listutils.py` (`self.to_list()`)
  failed `test_barrel_list` and caused the queue to reject all three files
  together. Isolating and salvaging independent components inside a worker's
  submission — plus running a targeted retry on failed components — is the
  direct follow-up motivated by this run.
- **Limits.** Neither workflow ran tests inside the coding session or received
  retries, and neither completed all 20 issues in one pass. Do not pool these
  exploratory pairs with the smaller comparison.

## Artifacts

[Protocol](protocol.md) · [Driver](scale.py) · [Plan](plan.json) ·
[Controls](controls.json) · [Results](results.json)
