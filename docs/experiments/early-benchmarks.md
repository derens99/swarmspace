# December 10 and earlier — Gate benchmarks, pilots and replays

[Experiment archive](README.md) · [Current status](../status.md)

Historical notes from 2026. Commands, defaults and counts refer to the builds described here.

## Exclusive-lock slow-gate benchmark (2026-12-10)

Synthetic 8-task workload (7 clean tasks + 1 broken task, moving `main` with an
outside commit and dirty/untracked files in the primary checkout, machine-wide
exclusive build lock, and tiered fast/full gates) run via
`python3 bench/protocols/exclusive_train_bench.py --quick` against `main`
commit `d4b7870`:

| Arm | Wall s (calibrate s) | Gates (fast/full) | Broken-task isolation s | Warm hits | Lock waits | Dirty worktree intact | Published directly to `main` | Full suite | Speedup |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| `serial-v01` | 18.817 (—) | 9 (0/9) | 1.509 | 0 | 0 | Yes | No (`bench/` branch) | 1/1 pass | 1.00× |
| `v02-tiered-train` | 11.249 (4.042) | 11 (6/5) | 0.261 | 11 | 0 | Yes | Yes (`ff-clean` CAS) | 1/1 pass | **1.67×** |

`v02-tiered-train` reused the persistent `gate/` slot across all 11 gate runs
(1.37 MB total slot footprint), cut broken-task isolation latency by **5.8×**,
landed all 7 clean tasks onto moving `main` with `ProtectMode::Identity` active
and zero lock contention, and preserved the unrelated dirty and untracked files
in the primary checkout.

## Swift/Xcode real-world scratch-clone pilot (2026-12-10)

End-to-end validation on an isolated APFS scratch clone of a real multi-package
Swift/Xcode iOS repository (~3,627 commits, real Xcode 27.2 + iOS Simulator,
path names containing spaces, machine-wide verify lock; source repository kept
strictly read-only):

- **`CoChangeGraph` (`swarm plan`)**: Mined 3,627 commits (2,858 non-giant,
  2,464 files) in **0.36 s** cold and **0.04 s** cached, cleanly separating
  disjoint Swift test targets while surfacing script/test co-change edges.
- **Live 3-task run on `main`**: Landed **3/3** real Swift Testing unit tests
  (passing `xcrun swift-format lint --strict`, 3,800+ Swift tests, Simulator UI
  verification, and repo audits) via `ff-clean` directly onto scratch `main`
  while preserving both an unstaged edit and an untracked file in the primary
  checkout.
- **Warm slot, broker, and governor**: Persistent `gate/` slot ran a 2-rider
  batched fast train in **20.96 s** (vs 296 s base full gate), serialized all 4
  gate invocations with **0 overlapping `xcodebuild` processes**, and triggered
  the live resource governor under real macOS swap pressure (shedding
  `self_check` and throttling worker concurrency automatically).
- **Hardening landed on `main`**: All 7 real-world issues surfaced by the pilot
  were fixed and verified before tagging `v0.2.0` (`cd1fecc`, `64bb74c`,
  `d4b7870`) — nested Xcode/SwiftPM ecosystem detection, `$SWARM_HOME`
  propagation into `swarm.toml` and broker sockets, clean worker slot cloning
  excluding ignored build trees, black-box artifact-growth measurement and
  graceful Stage 2c budget fallback in `calibrate`, train coalescing window,
  per-rider telemetry + governor log deduplication, and decoupling gate object
  sync from `built_sha` promotion.

## Heavy-gate Rust workspace benchmark (2026-12-10)

Two repetitions (`n=2`) on an 8-crate Cargo workspace (6 disjoint feature crates + `core_math` + `app_cli`, 12 modules per crate, 500 ms fixed test cost per crate, 8 concurrent tasks) archived under [bench/results/2026-12-10/heavy-gate](../../bench/results/2026-12-10/heavy-gate):

| Arm | Wall s | Repeat wall s | Median gate s | Narrowed gates | Full suite | Speedup |
| --- | --- | --- | --- | --- | --- | --- |
| `cold-serial` (`--cold-gate`) | 71.66 | — | 7.21 | 0 / 18 | 2/2 pass | 1.00× |
| `warm-land` (`--land --warm-workers`) | 57.56 | — | 5.13 | 0 / 18 | 2/2 pass | 1.25× |
| `warm-lanes-affected` (`--land --warm-workers --gate-lanes 4 --affected-tests`) | 24.83 | — | 3.53 | 14 / 18 | 2/2 pass | 2.89× |
| `warm-lanes-affected-cache` (`... --gate-cache`) | 25.08 | 13.64 | 3.95 | 28 / 32 | 4/4 pass | 2.86× (5.25× repeat) |

## Live 12-agent `fixture-scale` sweep (2026-12-10)

Three repetitions (`n=3`, 15 live runs = 180 Haiku agent executions) on the 12-task `fixture-scale` workload (5 disjoint modules, 6 overlapping pricing rules, 1 breaking signature/return-type mutator, 14 held-out acceptance classes) at commit `30dd971`, archived under [bench/results/2026-12-10/fixture-scale](../../bench/results/2026-12-10/fixture-scale):

| Arm | Runs | Full land | Held-out | Wall s (med [min–max]) | Gates (med) | Repairs | Cost $ (med [min–max]) |
| --- | --- | --- | --- | --- | --- | --- | --- |
| `land` (`--land`) | 3 | 3/3 (12/12) | 3/3 | 108.1 [101.4–120.5] | 13.0 | 0 | \$0.165 [0.156–0.170] |
| `land-append-only` (`--land --union=append-only`) | 3 | 3/3 (12/12) | 3/3 | 112.2 [100.3–135.6] | 13.0 | 0 | \$0.171 [0.143–0.180] |
| `gate-lanes` (`--land --gate-lanes 4`) | 3 | 3/3 (12/12) | 3/3 | 133.2 [106.7–137.5] | 13.0 | 0 | \$0.183 [0.168–0.187] |
| `baton-radar` (`--land --baton --radar --union=append-only`) | 3 | 3/3 (12/12) | 3/3 | 151.8 [135.7–178.3] | 13.0 | 0 | \$0.206 [0.151–0.231] |
| `full-scale` (`--tournament --union=append-only --radar --gate-lanes 4 --warm-workers`) | 3 | 3/3 (12/12) | 3/3 | 233.9 [212.7–250.7] | 12.0 | 0 | \$0.168 [0.167–0.181] |

Every single run landed all 12 tasks with zero repairs and passed all 14 held-out acceptance classes. Because `fixture-scale`'s Python test gate runs in ~0.1s, serial `--land` and `--land --union=append-only` had the lowest median wall time (108–112s) while `full-scale` (`--tournament`) achieved the lowest gate count (12.0 vs 13–15) and matching median cost (\$0.168); parallel gate lanes and tournament fusion pay off most on heavier build/test gates (e.g. Cargo workspaces).

## Live pilot

On an Apple M1 Pro, five Codex processes independently worked on deletion
detection, lease overflow, two library tests and benchmark documentation at
Swarmspace commit `be4ad48`. The local run tested and landed all five in
31.5 seconds, with zero conflicts. Worker checkout took about 0.06 seconds
each, agent processes took 13.6–28.9 seconds, and each serial test gate took
about one second. This is one small run with independent tasks.

## Protocol lab on colliding tasks

Six Haiku workers took six tasks built to collide: four append to the same
registry, help text, README table and test file, one renames a helper, and one
adds a module that calls it. Held-out checks scored the final branch.
[Method and limits](../../bench/protocols/README.md)

| Arm | Agent runs | Landed | Tasks correct |
| --- | --- | --- | --- |
| Plain cherry-pick | 6 | 2 of 6 | 2 |
| Union merge | 6 | 5 of 6 | 5 |
| Plain + repair agent | 6 + 5 | 6 of 6 | 6 |
| Union + repair agent | 6 + 2 | 6 of 6 | 6 |
| Pave first, then plain | 1 + 6 | 6 of 6 | 6 on behaviour, 2 with the README check |

Union merge with a repair agent for what the test gate rejects landed
everything for two extra agent runs. `swarm run --union` reproduces the
union row on the same six submissions. Paving removed every conflict, including
the rename, and dropped the README rows the tasks asked for. This is one run
per arm on a toy fixture.

Run headless through `swarm run --union --repair`, the unpaved fixture landed
six of six in 48.7 seconds for $0.056. Paving first removed all four textual
conflicts and cost a further 158–214 seconds and about as much again, so it
did not pay for itself here. A pave prompt that requires every task
deliverable to survive kept the README rows.

On a harder fixture where six tasks rewrite one function, union landed two of
six, a repair agent landed six of six in about 180 seconds, and `--land`
landed six of six in 84 seconds with no repair agent. On six real tasks in
this repository with a 9.5-second gate, `--union --repair` took 292 seconds
and `--land` took 115, both landing six of six. Each is one run.

`swarm run --batch` lands all compatible submissions behind one test run and
puts a submission that removes a used definition last. On the colliding
fixture it landed five of six in either arrival order with three test runs,
where serial landing got five or one with seven. An agent that splits a rename
into an add-only task and a later cleanup task let all six land with no
repair. [Details](../../bench/protocols/README.md)

## macOS replay on ripgrep

Five patches from ripgrep 14.1.0 through 15.0.0, with two inapplicable patches
skipped. The run used an Apple M1 Pro, Rust 1.87.0, sccache 0.10.0, three
concurrent tasks, and `CARGO_BUILD_JOBS=3`. The patches were `9b42af9`,
`4a30819`, `6ebebb2`, `59212d0`, and `9da0995`. All setups ran
`cargo test --locked --offline --workspace`. [Ripgrep history](https://github.com/BurntSushi/ripgrep/compare/14.1.0...15.0.0)

| Setup | Prepare wall | CPU per task | All five tasks after preparation | Tree MB per agent |
| --- | --- | --- | --- | --- |
| Cold worktrees | — | 65.1 s | 52.4 s | 708 |
| Warm worktrees | 53.0 s | 17.4 s | 16.6 s | 708 |
| Warm worktrees with sccache | 43.2 s | 21.3 s | 18.6 s | 372 |
| APFS clones | 21.6 s | 26.6 s | 30.0 s | 731 |

All setups agreed with the cold reference, including the patch that failed
two tests. Serial history replay found zero conflicts among the five patches.
Warm private worktrees had the quickest replay after preparation. APFS
prepared one shared seed and took an average of 1.29 seconds per clone. Tree
sizes include shared extents, and sccache CPU excludes its daemon. The
sccache replay logged ten Rust cache misses and zero hits after warmup.

The bundled three-patch Rust probe also agreed with the cold reference on
macOS. After preparation, its cold, warm and APFS runs took 9.90, 0.58 and
1.16 seconds respectively. A separate fixture with two independently applicable
patches to the same line produced one serial history conflict.

## Earlier Linux toy results

These results were collected on 2026-11-25 before the replay used the CLI.

| Setup | CPU-s | Wall | New disk per agent | Results correct |
| --- | --- | --- | --- | --- |
| Fresh worktree, own build | 22.0 | 6.4 s | 217 MB | Yes |
| Overlay workspace over a pre-built base | 1.2 | 0.5 s | 64 MB | Yes |
| Fresh worktree, one shared build dir | 1.2 | 0.7 s | 8 MB | No |

Cargo's freshness check let one agent run another's binary from the shared
output directory. The [warm-base probe](../../bench/README.md) includes an
intentional test failure as a control for outcome comparisons.
