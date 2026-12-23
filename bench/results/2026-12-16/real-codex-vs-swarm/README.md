# Real Solo Codex (Tests Enabled) vs Swarmspace on a 20-Issue Backlog

On a 20-issue Boltons maintenance backlog (15 target files) where **both
workflows can run `pytest` and public checks inside their checkout** and **both
get two passes** (initial pass plus one repair pass with failing public check
diagnostics), five-worker Swarmspace with parallel mapped repair and suite
failure details solved **3.11× as many independently graded fixes** (**28/40 vs
9/40**) at **2.44× fewer seconds per verified fix** (**5.48 s/fix vs 13.37
s/fix**) and **1.18× weighted tokens per verified fix** (153,720 vs 130,613
units/fix).

## Primary comparison (2-pass workspace-write, tests enabled)

Both arms used ChatGPT Codex CLI `0.178.0-alpha.5`, `gpt-6-luna` at `medium`
effort, workspace-write inside their private checkout (with `.git`, `.swarm`,
and `/private/tmp` denied so neither could access withheld `grader/` tests),
in-session `public-check.sh` and `public-gate.sh`, and ceilings of 360 s and
4,000,000 weighted units. Order reversed across the two rounds.

| Two rounds (40 issue attempts) | Solo Codex (2-pass, tests on) | Swarmspace (5 workers + mapped repair) |
|---|---:|---:|
| Public examples passed | 12/40 | 39/40 |
| Independently graded fixes | 9/40 | 28/40 |
| Publicly complete backlogs (`20/20` public) | 0/2 | 1/2 |
| Fully graded backlogs (`20/20` private) | 0/2 | 0/2 |
| Total wall time | 120.33 s | 153.37 s |
| Seconds per graded fix | 13.37 | 5.48 |
| Model calls (initial + repair) | 4 (2 + 2) | 15 (10 + 5) |
| Weighted token usage | 1,175,516 | 4,304,159 |
| Weighted tokens per graded fix | 130,613 | 153,720 |

### Per-round breakdown

| Round | Ran first | Workflow | Files changed | Public passed | Graded | Elapsed | Calls (repair) | Units |
|---:|---|---|---:|---:|---:|---:|---:|---:|
| 1 | solo | Solo | 7/15 | 7/20 | 5/20 | 66.70 s | 2 (1) | 600,257 |
| 1 | solo | Team | 15/15 | 20/20 | 14/20 | 74.71 s | 7 (2) | 2,087,700 |
| 2 | team | Team | 15/15 | 19/20 | 14/20 | 78.66 s | 8 (3) | 2,216,459 |
| 2 | team | Solo | 2/15 | 5/20 | 4/20 | 53.63 s | 2 (1) | 575,259 |

## What made the difference

- **Parallel scope + targeted single-file repair.** Across both rounds,
  Swarmspace touched all 15/15 files in wave 1, ran the single-checkout `suite`
  reporter with bounded per-check `"detail"` on failures, and dispatched **only
  2 single-file repair workers in round 1 and 3 single-file repair workers in
  round 2** — leaving all passing components untouched and pushing public pass
  rates to **20/20** and **19/20**.
- **Solo context saturation on 20-issue backlogs.** Even with workspace-write
  access, in-session `pytest`/`public-check.sh`, and a full second repair pass
  with failing check diagnostics, solo Codex edited only 7/15 files in round 1
  and 2/15 files in round 2 before stopping.
- **In-session tests prevented gate rejections.** Because workers ran
  `public-gate.sh` inside their checkouts, all initial and repair submissions
  passed the project gate (`salvages=0`). Component-level salvage remains active
  when workers cannot or do not run the full gate (such as blind workers in
  [suite/scale](../suite/scale/README.md) round 2, and covered by offline CLI
  integration tests).
- **Earlier per-file-sandbox run ([per-file-run/](per-file-run/results.json)).**
  Before switching both arms to 2-pass workspace-write, an initial 1-pass
  per-file-sandbox run produced **31/40 graded** (37/40 public: 16/20 and 15/20
  in 83.83 s and 83.25 s) for Swarmspace (recovering a stalled wave-1 worker
  via parallel mapped repair in both rounds), while 1-pass solo stalled at 0/20
  in both rounds after emitting empty `/bin/zsh -c ''` tool calls. Both runs
  are archived transparently; the primary table above uses the steelmanned
  2-pass workspace-write comparison.
- **Limits.** In round 1, Swarmspace reached `20/20` public (`goal_verdict:
  verified`) while missing 6/20 withheld upstream regression cases (`14/20`
  graded). A `verified` verdict covers only the configured checks; keep human
  review and strong acceptance tests. Results cover one 20-issue Python backlog
  over two rounds on one model (`gpt-6-luna@medium`) and do not change the
  recommendation to use solo Codex for small 1–2 file requests.

## Audit and reproduction

Verify all archived arithmetic and invariants offline (zero model calls):

```sh
uv run --offline --no-project python -B bench/results/2026-12-16/real-codex-vs-swarm/audit.py
```

Artifacts: [Protocol](protocol.md) · [Driver](compare.py) · [Audit](audit.py) ·
[Plan](plan.json) · [Controls](controls.json) · [Results](results.json) ·
[Initial per-file run](per-file-run/results.json)
