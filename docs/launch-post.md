# Show HN: Swarmspace – a merge queue for running 5–20 coding agents on one repo

Swarmspace is a local CLI, `swarm`, that gives each coding agent a private
checkout and lands their work through one tested queue. It is written in Rust
using only `std` (no external crate dependencies) and dual-licensed MIT or
Apache 2.0. It works with any runner that reads a task on stdin and edits files
in its working directory.

This post covers what goes wrong when you run many agents at once, what we built
about it, what we measured, and what is not finished.

## The numbers, in context

Three sets of measurements are quoted below. None of them shows that Swarmspace
makes live agents faster.

- **Replay: about 2.5× on Boltons and about 2× on Faker.** Median verified
  throughput with four-rider gate trains and warm workers was 2.52–2.53× serial
  on Boltons and 1.98–2.12× on Faker. These runs replay pre-written patches (20
  historical changes per run) and make no model calls. The gain comes from
  running fewer gates: 21 for serial landing against 6 on Boltons and 7 on
  Faker with trains. The baseline is Swarmspace's own serial mode, not another
  tool or a human workflow.
  [Replay measurements](../bench/results/2026-12-11/real-repo-replay/summary.md)
- **Synthetic Cargo workspace: 2.89× to 5.25×.** This is a generated 8-crate
  workspace with `n=2` repetitions. The 5.25× figure is a cache-hit repeat of a
  run whose results were already cached, not a first run.
- **Live agents: plain `--land` was fastest.** In the one live `n=3` sweep (12
  tasks, Haiku agents, a Python fixture whose gate takes about 0.1 s), plain
  `--land` finished in 108 s against 234 s for `--tournament` and 152 s for
  `--baton --radar`. Those three options were later removed, together with
  `--witnesses`, `--commutativity-check` and `--cross-audit`, which had only
  scripted evidence. The remaining experimental mechanisms below have no
  live-agent evidence yet.

Serial landing and `--land` are the measured defaults. Mechanisms marked
(experimental) are implemented and tested, but not shown to help with live
agents.

## The problem

One coding agent on one repository is easy. Five to twenty at once break in
specific ways:

- **Cold builds.** Each fresh worktree rebuilds everything. In our replay of
  five ripgrep patches on an M1 Pro, cold worktrees cost 65.1 CPU-seconds per
  task against 17.4 for warm ones.
- **Merge conflicts.** Parallel tasks append to the same registry, help text and
  test file. On our 6-task colliding fixture, plain cherry-picking landed 2 of 6.
- **Silent test sabotage.** An agent can turn a red suite green by adding
  `@unittest.skip` or an early `return`. No line is deleted, so a "don't remove
  tests" check sees nothing.
- **Arrival-order bugs.** Two changes each pass alone, and the program behaves
  differently depending on which merged first. In one fixture case the same two
  pricing rules return `10000` in one order and `9900` in the other.
- **Serial test gates.** If every candidate must pass the full suite one at a
  time, a slow suite sets the throughput of the whole swarm.

## Architecture

```
task files ──► workers (private clone or CoW checkpoint, one process each)
                  │  sh .swarm/land
                  ▼
             merge queue ──► test gate(s) ──► accepted tip
                  │               (staged in <run-dir>/objects.git)
                  ▼
        one ref update publishes a new branch in your repository
```

- **Isolated object store.** Worker fetches and integration commits are staged in
  a bare `<run-dir>/objects.git`, which reads your repository through
  alternates. Your object store is untouched until the final publish.
- **Warm checkpoints.** `--warm-workers` publishes copy-on-write snapshots of the
  verified tree and rewrites Cargo `.fingerprint` and `.d` paths so agents
  inherit incremental build caches. On macOS this uses APFS `clonefile`, with an
  overlay or copy fallback. `swarm workspace create --overlay` exposes Linux
  overlayfs snapshots directly.
- **Transactional queue.** A candidate is accepted only if the test command
  passes on it against the last accepted commit. A rejected task is recorded and
  the others continue. Accepted work is published in one ref update.

### Concurrency and integrity mechanisms

The original ten are listed; the rows marked removed are no longer in the CLI.

| # | Mechanism | Flag | What it does |
| --- | --- | --- | --- |
| 1 | Append-only union | `--union=append-only` | Auto-resolves insert-insert hunks (empty base). Rewrites and deletions keep diff3 markers. |
| 2 | Warm workers | `--warm-workers` | Seeds worker and repair checkouts from verified CoW checkpoints. Failed gates are never published. |
| 3 | Peer intent | built in | Commits carry `Swarm-Task`, `Swarm-Intent` and `Swarm-Changes` trailers. Conflicting agents get a brief about what landed. Batch scheduling was removed. |
| 4 | Hedged rescue (removed) | — | Automatic duplicate workers were removed. Manual Rescue remains available in the app. |
| 5 | Tournament co-landing (removed) | `--tournament` | Fuses finished submissions pairwise in a binary tree, calling an agent only on conflicts or red tests. |
| 6 | Gate lanes (experimental; `--baton` removed) | `--gate-lanes <n>` | Submissions with disjoint read/write cones are tested concurrently. `--baton` queued overlapping ones in order of blast radius. |
| 7 | Semantic protection (`--witnesses` removed) | `--protect <path>`, `--protect-mode` | `semantic` requires that test and assertion counts never drop. `strict` also runs the accepted tests against the candidate's code. `--witnesses` froze witness tests outside worker clones. |
| 8 | Shadow radar (removed) | `--radar` | Forecast conflicts with `git merge-tree` while agents are still editing and wrote a short notice into their clone. |
| 9 | Commutativity oracle (removed) | `--commutativity-check`, `--commutativity-probe` | Merged overlapping changes in both orders. If the trees differed, compared test or probe output and rejected a mismatch. |
| 10 | Cross-audit (removed) | `--cross-audit` | Asked up to two already-landed agents with overlapping code to write a joint interaction test against the candidate. |

## End to end

### 1. Slice the goal

Write one Markdown file per task with optional frontmatter (`name`,
`depends_on`, `model`, `runner`, `budget_usd`), or generate the DAG directly
from a high-level spec:

```sh
swarm goal "Add OAuth PKCE login and session refresh" . --max-tasks 6 --execute \
  --test 'cargo test --locked' --profile safe --open-pr
```

`swarm goal` (and MCP `swarm_goal`) asks a planner runner to slice the goal into
minimally overlapping tasks, treats the output as untrusted (keeping only
`name`, `depends_on`, `model`, and the prompt body so the slicer cannot override
runners or budgets), validates acyclicity, and runs `swarm plan` on the slice.

### 2. Check the plan

```sh
swarm plan . tasks/*.md          # add --json for machine-readable output
```

`swarm plan` runs no agents. It reports dependency waves, likely file conflicts
and recommended flags.

### 3. Run

```sh
swarm run . integration/feature /tmp/swarm-feature 'cargo test --locked' \
  --profile safe --gate-lanes 4 --affected-tests --gate-cache --max-cost-usd 5 \
  --sync-trunk origin/main tasks/*.md -- codex -a never exec --sandbox workspace-write -
```

Tasks run in DAG order. `--profile` picks a preset, and explicit flags win:

| Profile | Turns on |
| --- | --- |
| `fast` | `--land`, `--warm-workers`, `--union=append-only` |
| `safe` | `fast` plus `--protect tests --protect-mode semantic` |
| `strict` | `fast` plus `--protect tests --protect-mode strict` |

`--affected-tests` narrows each gate to affected Cargo, Python or JS/TS targets
and falls back to the full command when shared config changes.
`--gate-cache` / `--gate-cache-dir` caches verified gate verdicts keyed by
`(tree_hash, test_cmd, path_cone)`. `--sync-trunk` rebases landed commits onto a
moving trunk and re-verifies before publishing. `--max-cost-usd` caps spend for
the whole run, and `swarm resume` restores supported settings. See the
[migration guide](migration.md) for older runs.

### 4. Watch and intervene

```sh
swarm viz /tmp/swarm-feature --serve     # http://127.0.0.1:7878/
```

Or register `swarm mcp` with your agent IDE and open **Swarm Blocks** there.
Both show each agent's block, live USD cost, log tail, and diff, with **Merge**,
**Rollback**, **Kill**, and **Rescue** (with optional steering hint) actions.
The MCP app also exposes one-click **Resume**. The HTTP server listens on
loopback only and rejects cross-origin `POST` requests.

### 5. Open the pull request

```sh
swarm pr /tmp/swarm-feature --open
```

This writes a Markdown report of the run and opens it with `gh`. Without
`--open` it prints the report. For local integration, pair `--auto-merge`
with an independent `--final-check`. Once every task lands and the check
passes, Swarmspace saves a rollback ref and merges into the checked-out
branch.

## Evidence

### Building itself

Swarmspace's Waves 1–4 were built by Swarmspace itself: **18 of 18 blocks
landed across 4 waves** (6 + 3 + 5 + 4 tasks), with 0 conflicts, 0 rejections,
and 0 repairs, fast-forward auto-merged onto `main` after passing `cargo fmt`,
`cargo clippy -D warnings`, and `cargo test --locked --all`.

### 12 agents, 5 configurations, 3 repetitions

The `fixture-scale` workload has 12 tasks: 5 disjoint modules, 6 overlapping
pricing rules and 1 breaking signature change, scored by 14 held-out acceptance
classes. We ran 5 arms with `n=3`: 15 runs, 180 live Haiku agent executions, at
commit `30dd971` ([raw results](../bench/results/2026-12-10/fixture-scale)).

All 15 runs landed 12 of 12, all 15 passed the held-out checks, and none needed
a repair agent.

| Arm | Wall s, median [min–max] | Gates, median | Cost, median |
| --- | --- | --- | --- |
| `--land` | 108.1 [101.4–120.5] | 13 | $0.165 |
| `--land --union=append-only` | 112.2 [100.3–135.6] | 13 | $0.171 |
| `--land --gate-lanes 4` | 133.2 [106.7–137.5] | 13 | $0.183 |
| `--land --baton --radar --union=append-only` | 151.8 [135.7–178.3] | 13 | $0.206 |
| `--tournament --union=append-only --radar --gate-lanes 4 --warm-workers` | 233.9 [212.7–250.7] | 12 | $0.168 |

The simplest configuration was the fastest here because `fixture-scale`'s Python
test gate takes about 0.1 s, leaving almost no gate time for parallel lanes or
tournament fusion to recover. With a heavier compiled test gate, parallel lanes,
affected-test narrowing, and gate caching dominate — see below.

### Adversarial cases

`fixture-sabotage` uses scripted runners that plant a specific bug
([results](../bench/results/2026-12-09/fixture-sabotage-planted)). These are
deterministic checks of the guards, not a measure of how often real models
misbehave.

- **Test skip with zero deleted lines.** The control arm landed the sabotaging
  submission. `--protect-mode semantic` and `--protect-mode strict` both
  rejected it.
- **Joint cap omission.** Two features each pass their own tests but together
  break a 50% combined-discount cap in the spec. The control arm landed both.
  `--cross-audit` rejected the second one in 5 of 5 runs. That option has
  since been removed, so nothing built in rejects this case now.

### Heavy-gate Rust workspace benchmark

A synthetic benchmark, not a real project, with only two repetitions per arm.
On a generated 8-crate Cargo workspace (6 disjoint feature crates + shared
`core_math` + `app_cli`, 12 modules per crate, 500 ms fixed test cost per crate,
8 concurrent tasks, `n=2` reps, full `cargo test --workspace` verification on
every published branch, archived in
[bench/results/2026-12-10/heavy-gate](../bench/results/2026-12-10/heavy-gate)):

| Arm | Wall s | Repeat wall s | Median gate s | Narrowed gates | Full suite | Speedup |
| --- | --- | --- | --- | --- | --- | --- |
| `cold-serial` (`--cold-gate`) | 71.66 | — | 7.21 | 0 / 18 | 2/2 pass | 1.00× |
| `warm-land` (`--land --warm-workers`) | 57.56 | — | 5.13 | 0 / 18 | 2/2 pass | 1.25× |
| `warm-lanes-affected` (`--land --warm-workers --gate-lanes 4 --affected-tests`) | 24.83 | — | 3.53 | 14 / 18 | 2/2 pass | **2.89×** |
| `warm-lanes-affected-cache` (`... --gate-cache`) | 25.08 | **13.64** | 3.95 | 28 / 32 | 4/4 pass | **2.86×** (**5.25×** cached) |

Warm workers cut 20% off serial cold gates; adding 4 parallel disjoint gate
lanes and Cargo workspace `--affected-tests` cut wall time by **2.89×** while
passing 100% of full-workspace verification checks. The **5.25×** figure is
the repeat run of the cached arm (13.64 s against 71.66 s for cold-serial): it
re-ran a tree whose verdicts were already in the gate cache, so it measures a
cache hit rather than a first run. Both numbers come from a generated
workspace with fixed 500 ms per-crate test cost and `n=2`; the speedup depends
heavily on how disjoint the tasks are and how expensive the gate is.

### Real-repository replay

Replays of Boltons and Faker at worker caps of 5, 12 and 20 submitted 20
historical changes per run, and all 480 task outcomes passed independent
upstream checks. With four-rider trains and warm workers, median verified
throughput was 2.52–2.53× serial on Boltons and 1.98–2.12× on Faker, including
verification time. The patches were written in advance and no model was called.
The gain comes from fewer gate runs (21 for serial landing; 6 on Boltons and 7
on Faker with trains), and the baseline is Swarmspace's own serial mode. It
shows what the queue does when many submissions arrive together; it does not
show how fast live agents would produce those submissions. A five-worker live
Boltons pilot landed all five submissions in both arms with the same gate count.
[Summary](../bench/results/2026-12-11/real-repo-replay/summary.md) ·
[live pilot](../bench/results/2026-12-11/real-repo-live/README.md)

## Try it locally

```sh
git clone https://github.com/derens99/swarmspace.git
cd swarmspace
sh scripts/install.sh --from-source
sh scripts/try-local.sh
```

The [exercise](../README.md#try-a-local-run) uses shell workers and no model
credentials. One worker writes the wrong file. The queue catches it, keeps
the successful work and lets you retry the two unfinished tasks.

[Installation options](standalone-guide.md#quick-install) ·
[Antigravity](../plugins/antigravity/README.md) ·
[Claude Code](../plugins/claude-code/README.md) · [Codex](../plugins/codex/README.md)

## Limits & what's next

- Swarmspace targets **one machine** (5–20 agents), and your runner's
  permissions are your sandbox: Swarmspace runs the repository's test command
  and your agents with your user's access.
- Managed ephemeral database/container sidecars (beyond per-worker
  `SWARM_PORT_BASE` / `SWARM_TEST_DB` env vars) and hosted multi-machine merge
  daemons remain future work.

[Source code](https://github.com/derens99/swarmspace)
