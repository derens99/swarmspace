# 0001: Shared workspace for agent swarms

Proposed 2026-11-24. See [status](../status.md) for the current implementation
and measurements.

> **Implementation banner (2026-12-13).** This document is the original design
> proposal and is kept as written. What exists today:
>
> - **Implemented:** private Git clones per worker; copy-on-write checkpoints
>   and APFS `clonefile` snapshots (`swarm-workspace`); a serial or gate-train
>   integration queue with a test gate (`swarm-queue`); a gate result cache
>   (`--gate-cache`); per-worker port and database environment variables
>   (`SWARM_PORT_BASE`, `SWARM_PORT_STRIDE`, `SWARM_TEST_DB`); and a
>   Unix-domain-socket build broker (`swarm broker`).
> - **Not implemented:** per-test read sets learned from file-access tracing
>   (fanotify or FUSE); a shared test service; network, PID or cgroup
>   sandboxes (netns/pidns/cgroup); and a snapshot store used by the runtime
>   (the `swarm-store` crate, a version-0 `GitSnapshotStore` that `swarm run`
>   did not use, was removed).

## Problem

The first target is 5–20 agents working on one codebase on one machine. With
one Git worktree per agent, checkout and rebuild costs grow with the number of
agents, and conflicts surface during integration.

Files are only a third of the problem. Each agent also reruns the full test
suite in its own copy, so test compute grows with N, and agents clash at
runtime: shared ports, databases and dev servers. The goal: adding an agent
adds roughly its own edits and model calls, and nothing else.

A design must answer: isolation (what an agent sees, when others see its
changes), conflict handling (prevent or resolve), integration (how changes reach
trunk and stay green), shared compute (builds, tests, indexes), and coordination
(who works on what).

Earlier stretch goals included under 10 MB extra workspace storage per agent
plus its edits and startup under 1 s. Build artifacts can exceed that storage
target even on a toy project. Measure workspace and build storage separately.

## Approaches

| Approach | Cost per extra agent | Isolation | Conflicts surface | Past 100 agents |
| --- | --- | --- | --- | --- |
| A. Shared checkout + locks | ~0 | None | Lock wait | No: contention |
| B. Overlay / copy-on-write workspace | Its diff | Full | Integration | Yes |
| C. CRDT / OT co-editing of source | ~0 | None | Silent semantic breaks | Unclear |
| D. Coordinator + patch queue | Small | Full for trunk | Integration, batched | Yes, with cache |
| E. Shared build/test cache | Saves compute | n/a | n/a | Yes |
| Baseline: worktree per agent | Full checkout + build | Full | Late merge | Costly |

Ratings are judgment, not measurement.

Evidence:

- Cursor ran hundreds of agents. Shared-file locking made "20 agents ... slow to
  the throughput of 1-3"; isolated copies per worker plus recursive planners
  worked; disk I/O became the hotspot; a dedicated integrator became a
  bottleneck; strict per-commit correctness serialized work.
  https://cursor.com/blog/scaling-agents ,
  https://cursor.com/blog/self-driving-codebases
- CAID (CMU, Mar 2026): isolated worktrees beat a shared workspace with soft
  isolation; gains fell past 4 agents due to integration overhead.
  https://arxiv.org/html/2603.21489v1
- Google CitC/Piper, Meta EdenFS, Microsoft VFS for Git use virtual workspaces
  over a shared store plus remote build caches (general knowledge).
- Jujutsu's lock-free operation log and first-class conflicts suit the queue
  (from memory; to verify).

## Decision (proposed)

Copy-on-write workspaces (B) over a shared snapshot store, a coordinator with a
task board and advisory leases, a batched integration queue (D) as the only
trunk writer, and a shared content-hashed cache (E). No CRDT editing of source;
locks only as hints.

Parts: snapshot store, workspace manager, coordinator, integration queue,
shared cache, shared test service, per-run sandboxes, agent CLI.

The first implementation uses task files, private Git clones, and serial
Git integration with a test gate. It publishes the accepted commits to a new
local branch. Overlay and APFS file snapshots are benchmarked separately.
Use run timings to decide where a planner, a cache or a different integration
strategy would help.

## Shared test and build compute

Agents do not run tests themselves; they ask a shared test service that runs
each distinct test once per distinct set of inputs.

1. Results keyed by a hash of the test id plus all its inputs (files read,
   lockfile, toolchain, env). Any earlier run with the same key is a cache hit.
2. Each test's read set is learned by running the suite on trunk under file
   access tracing (fanotify or FUSE). An agent's diff reruns only tests whose
   read set it touched. Guess: 10x or more fewer tests per agent.
3. Identical requests in flight are deduplicated (run once, many waiters).
4. Tiers: fast affected tests while working; a broader set once per queue
   batch; the full suite on trunk per batch or on a schedule.
5. Builds start warm: the base snapshot carries build outputs, so incremental
   compilers redo only what the diff dirtied.
6. One scheduler with a global CPU/memory budget and priorities.

The aim: each agent pays only for the tests its own change can affect. A
change to a widely used file still reruns most of the suite.

## Runtime interference

Every command runs in a short-lived sandbox sharing the workspace files and
build cache, adding only private runtime state:

| Clash | Fix | Tool |
| --- | --- | --- |
| Same port | Own network namespace per sandbox | netns |
| Same database | Throwaway DB cloned from a template | Postgres TEMPLATE, CoW data dir |
| Shared Redis/Kafka keys | Per-sandbox prefix or local fake | injected config |
| Temp/home collisions | Private /tmp and $HOME | mount namespace |
| Killing others' processes | Own PID namespace | pidns |
| Starving the machine | Per-sandbox limits under the global budget | cgroups |

v0: bubblewrap or plain namespaces; gVisor/Firecracker only for untrusted code.

## Benchmark

The [replay harness](../../bench/replay/README.md) applies independent commits
from history at a common base. Compare warm private worktrees, a compiler
cache, and copy-on-write snapshots on the same repository. It reports wall
time, command CPU time, allocated blocks, outcome differences and serial
history conflicts.

Live runs separately report checkout, agent, queue and validation time per
task, conflicts and landed changes per hour. Continuous trunk health and
compiler-cache daemon CPU are open measurements.

## Open questions

- Real conflict rate with a module-aware planner.
- When overlayfs stops being enough and a lazy FUSE/NFS layer is needed.
- Where one queue saturates; sharding by module as fallback.
- Every landing green vs fix forward with periodic repair passes.
- Language servers and test runners across thousands of views.
- Whether agents ever need to see each other's in-progress work.
