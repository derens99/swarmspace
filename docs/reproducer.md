# Audit, replay, repair, and triage reported issues

The experimental `swarm fix` workflow turns natural-language issue reports
into independently reviewed, repeatable executable tests, connects validated
findings to bounded repairs on a local review branch, adapts to unfamiliar
Python and Rust repositories, tracks finding history without excluding
productive files, and processes local issue backlogs.

## Phase 1: Audit one reported issue

```sh
swarm fix --audit 'Describe the incorrect behavior and intended contract' /path/to/repo \
  -- sh /absolute/path/to/swarmspace/bench/reproduce/codex-runner.sh > /tmp/audit.json
```

The runner reads instructions and JSON source excerpts on stdin and returns
one JSON object on stdout. `SWARM_AUDIT_STAGE` is `investigate` or `review`.
Each invocation has 120 seconds and a 16 KiB response limit. The supplied
Codex adapter honors optional `CODEX_BIN`, `CODEX_MODEL`, and `CODEX_EFFORT`
environment variables (for example, `CODEX_MODEL=gpt-6-luna`), ignores user
CLI configuration, disables shell tools, and uses an empty working directory.

The source ranker selects up to three Python or Rust files (up to 12,000
characters each, centered on a named definition). For Rust modules, it also
includes a bounded excerpt of `src/lib.rs` public exports (`pub mod`,
`pub use`, `pub fn`, `pub struct`, `pub enum`) so investigators and reviewers
only reference reachable public APIs.

The report records:

- `base`, `issue`, `status`, `uncertainty` (`low`, `high_ambiguous`,
  `medium_unconfirmed`, or `rejected_expectation`), `sources`, and `adapter`
- `proposal` (evidence, probe kind, failure body, control body)
- `review` (independent expectation review decision and reason)
- `runs` (two independent failure/control execution pairs)

Status is `reproduced` only when the failure example fails by assertion and
its control passes on both repetitions under native Seatbelt or bubblewrap
isolation. Other outcomes include `passed`, `not_reproduced`,
`needs_decision`, `rejected`, `control_failed`, `unstable`, and `no_source`.

## Replay a frozen test

```sh
swarm fix --replay /tmp/audit.json /path/to/fixed/repo
```

Replay requires an approved report with status `reproduced`. It makes no
model calls and executes the same test bodies and controls on `HEAD`.

## Phase 2: Repair an approved reproducer

```sh
swarm fix --repair /tmp/audit.json /path/to/repo \
  --test 'make test' --jobs 1 --max-rounds 5 --budget 2 \
  -- /path/to/worker [args...]
```

`--repair` re-verifies the frozen reproducer against current `HEAD`, writes
an external private policy and standalone probe check scripts (so
`swarm improve` can execute them inside its own gate sandbox without nested
sandboxing), and runs bounded repairs on one local review branch. It never
auto-merges or modifies `main`. Pass `--json` for machine-readable output.

## Phase 3: Repository adapters and finding ledger

- **Adapters** (`crates/swarm-queue/src/adapter.rs`) reuse repository module
  detection for Python (root/`src` layouts, `.venv` detection, external dep
  detection) and Rust (`Cargo.toml`, `src/lib.rs` export extraction, offline
  Cargo detection). JavaScript is detected and marked deferred until Rust
  and Python are proven reliable.
- **Finding ledger** (`crates/swarm-queue/src/ledger.rs`) persists per-file
  investigation and repair history outside the repository under
  `$SWARM_HOME/ledgers/`. It never excludes previously investigated files;
  instead it scores candidates by recent commits, historical defect density,
  coverage, unexplored status, prior rejections, dependency changes, and age.

## Phase 4: Local issue backlog triage and repair

```sh
swarm fix --issues /path/to/issues-dir-or-json /path/to/repo \
  --execute --repair-runner 'codex -a never exec --ephemeral --sandbox workspace-write -m gpt-6-luna -c model_reasoning_effort=low -' \
  --test 'make test' --jobs 2 --max-rounds 5 --budget 5 \
  -- sh /absolute/path/to/swarmspace/bench/reproduce/codex-runner.sh
```

Reads a JSON array file or a directory of `.md`/`.txt`/`.json` issue files
(supporting optional YAML-like `id`, `title`, `depends_on`, and `paths`
frontmatter). Duplicate IDs and dependency cycles fail immediately. Declared
`paths` strictly bound edit authorization (never widened by retrieved source
excerpts). Declared `depends_on` prerequisites must resolve and overlap
before repair dispatch; missing, rejected, ambiguous, or disjoint unmet
prerequisites block the dependent issue. The base commit is pinned across
audit and repair; moving `HEAD` aborts with an explicit error. Pass
`--repair-runner` when your audit runner is read-only so repair workers can
invoke a self-sandboxing CLI (like `codex`) directly without double-sandboxing.
With `--json`, stdout contains exactly one JSON document. Unsuccessful runs,
audit errors, blocked prerequisites, and incomplete repairs exit non-zero.

The [historical trial](../bench/reproduce/README.md) keeps reference fixes
out of investigation context and scores them only through replay.
