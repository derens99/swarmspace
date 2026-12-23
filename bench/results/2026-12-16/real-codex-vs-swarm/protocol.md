# Real Solo Codex (Tests Enabled) vs Swarmspace on a 20-Issue Backlog

Frozen protocol before any live model calls. Compare an **uncrippled solo Codex
session** (allowed to run unit tests and public checks inside its checkout)
against **Swarmspace** (five parallel Codex workers, check-driven scheduling,
component-level salvage, unified `suite` verification with per-check failure
details, and one automatic parallel mapped repair pass — also allowed to run
unit tests and public checks inside worker checkouts).

## Setup

- **Workload:** All 20 historical Boltons issues (`B01`–`B20`, 15 target files)
  from base commit `1d525271754ed7aea7f2347ed16ddbcedb1097a3`, reusing the
  exact qualified public examples and withheld upstream private regressions from
  `bench/results/2026-12-16/backlog/`.
- **Model and CLI:** ChatGPT Codex CLI `0.178.0-alpha.5`, `gpt-6-luna` at
  `medium` effort, fresh ephemeral sessions, `web_search="disabled"`, no
  network or delegation.
- **In-session testing (both arms):** Both solo and Swarmspace workers receive
  read-only access to the base Boltons test suite (`original/tests`), a local
  Python 3.12 + `pytest` virtualenv outside `/private/tmp`, and two helper
  scripts (`public-check.sh` for the 20 public examples and `public-gate.sh`
  for the existing unit tests). Neither arm can access the withheld `grader/`
  regression tests.
- **Write scope & passes:** Both arms get workspace-write access inside their
  private checkout (with `.git`, `.swarm`, and `/private/tmp` denied so neither
  can access `grader/`), and file scope is verified by the queue/scorer. To
  match Swarmspace's initial wave + one parallel mapped repair pass, solo also
  gets up to **two consecutive sessions**: if any public check fails after
  pass 1, solo gets a second session in the same checkout with the failing
  public check diagnostics.
- **Ceilings:** 360 seconds wall time and 4,000,000 weighted token units per
  trial (fresh input = 10, cached input = 1, output = 50).
- **Order:** Two paired rounds with reversed order: Round 1 (`solo`, `team`),
  Round 2 (`team`, `solo`). Keep every outcome, including partial progress or
  early stops.

## Scoring

Freeze each arm's final submitted tree (solo checkout or Swarmspace published
review branch), verify strict file scope, unpack to a clean `grade/` directory,
and run the existing unit-test gate, all 20 public checks, and all 20 withheld
private upstream regression suites. An issue counts as solved only if the gate
passes, both its public and private checks pass on the combined tree, and the
run stayed within the time and usage ceilings.

Report public passes, independently graded solves, complete backlogs, elapsed
wall time, seconds per graded fix, weighted token units, total model calls,
salvage events, and repair wave activity.
