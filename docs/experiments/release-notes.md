# Release readiness, installation and implementation snapshots

[Experiment archive](README.md) · [Current status](../status.md)

Historical notes from 2026. Commands, defaults and counts refer to the builds described here.

## `v0.2.0` readiness

"Library" means implemented and unit-tested. "Wired" means reachable from the
`swarm` CLI or MCP server. All crates remain zero-external-dependency (`std`
only).

| `v0.2.0` capability | Library | Wired | Status (`v0.2.0`) |
| --- | --- | --- | --- |
| Black-box `swarm calibrate` & `swarm.toml` / `.swarm/local.toml` / `$SWARM_HOME` | Complete | Complete | Shipped (`swarm calibrate`, nested Xcode/SwiftPM detection) |
| Persistent fixed-path warm slots (`swarm slots status\|prune\|reset`) & `DiskBudget` | Complete | Complete | Shipped (`gate/` + clean `worker-*` slots, `--disk-floor-gb`, `--no-slots`) |
| group-commit gate trains (`--train`, `--max-train-size`, `--exclusive-gate`) | Complete | Complete | Shipped (coalescing window, blame bisection, per-rider telemetry) |
| Tiered fast/full watermark (`--fast-test`) & `gate_cache` v2 | Complete | Complete | Shipped (fast train tips + full-suite watermark verification) |
| Worktree-safe moving-`main` CAS publish (`--publish-policy`, `swarm land-staged`) | Complete | Complete | Shipped (`ff-clean`, `stage-ref`, `detach-blocked`, preserves dirty/untracked files) |
| UDS priority build broker (`swarm broker`, `swarm heavy`) & feedback resource governor | Complete | Complete | Shipped (5 priority classes, RAM/swap/disk pressure shedding, `--max-builds`, `--no-broker`, `--no-governor`) |
| `ProtectMode::Identity`, delegated affected tests & git co-change coupling graph | Complete | Complete | Shipped (`--protect-mode identity`, `SWARM_*` contract, `CoChangeGraph` in `plan` & `gate_pool`) |
| Exclusive-lock slow-gate benchmark (`exclusive_train_bench.py`) | — | Complete | Verified (**1.67×** speedup, 11/11 warm hits, 5.8× lower broken-task isolation, 0 lock waits) |
| Real-world Xcode/SwiftPM scratch-clone pilot & hardening | — | Complete | Verified (3/3 real Swift tests landed on scratch `main`; all 7 pilot findings fixed on `main`) |
| Release | — | Complete | Tagged `v0.2.0` (historical: 399 tests, 0 clippy warnings, 0 external deps at the tag). **No published GitHub release**; `Formula/swarmspace.rb` and `scripts/install.sh` without `--from-source` still deliver `v0.1.0` |

## `v0.1.0` readiness

"Library" means implemented and unit-tested. "Wired" means reachable from the
`swarm` CLI or MCP server.

| Wave 3 / Wave 4 item | Library | Wired | Status (`v0.1.0`) |
| --- | --- | --- | --- |
| `swarm plan`, `swarm pr`, task DAG, `--affected-tests`, `--max-cost-usd`, per-worker env | Complete | Complete | Shipped |
| Block diffs (`app_block_diff`, `/api/diff`) | Complete | Complete | Shipped |
| `swarm viz --serve` diff, merge, rollback, kill, rescue | Complete | Complete | Shipped |
| `swarm goal` (LLM DAG slicing) | Complete | Complete | Shipped (`swarm goal`, `swarm_goal`) |
| Gate cache (`--gate-cache`, `--gate-cache-dir`) | Complete | Complete | Shipped |
| Trunk sync (`--sync-trunk`) | Complete | Complete | Shipped |
| Flag-preserving `swarm resume` | Complete | Complete | Shipped (`save_run_flags` / `load_run_flags`) |
| Rust, Go, JS/TS coverage collectors | Complete | Complete | Shipped (`collect_line_coverage_with_timeout`) |
| Live worker Kill/Rescue | Complete | Complete | Shipped (`run.rs` PIDs/markers + MCP + HTTP) |
| Launch post & heavy-gate Rust benchmark | — | Complete | Shipped (`docs/launch-post.md`, `heavy-gate` 2.89×–5.25×) |
| Release | — | Complete | `v0.1.0` bumped, tagged, release published, formula SHA256 set |

## Areas

| Area | Evidence | Open work |
| --- | --- | --- |
| Task execution | Five concurrent Codex CLI processes completed real tasks in a scratch clone of this repository, and Swarmspace built its own Wave 1 (6 agents) and Wave 2 (3 agents) features end-to-end. Workers get private Git clones (or warm CoW checkpoints under `--warm-workers`) and task files on stdin. Task YAML frontmatter (`name`, `depends_on`, `model`, `runner`, `budget_usd`) supports dynamic DAG wave scheduling and per-task model/runner overrides. `--hedge`, `--hedge-stall`, and `--rescue-runner` add health monitoring, clean-slate rescue racing, and model escalation. | Live `n=5` sweeps on larger multi-crate Rust/TS repositories at 12–20 agents. |
| Integration | Supports serial cherry-pick, `--union` / `--union=append-only` (hunk-geometry diff3), `--repair`, `--batch` (with O(1) error-blame bisection and signature-aware `symbol_order`), `--land`, `--train` (group-commit gate trains with coalescing window and tiered `--fast-test` / full watermark verification), and `--gate-lanes <n>` (disjoint CoW lanes with TicToc dependency-cone linearization and co-change awareness). `--publish-policy` (`ff-clean`, `stage-ref`, `detach-blocked`) and `swarm land-staged` enable compare-and-swap publishing onto a moving checked-out `main` without clobbering unrelated dirty/untracked files. Every packaged/landed commit attaches `Swarm-Task`, `Swarm-Intent`, and `Swarm-Changes` trailers; repair and land responses inject causal peer-delta briefs and error-anchor diagnostics. `swarm pr` and `swarm_pr` package runs into structured GitHub PR descriptions and `gh pr create`. | Multi-run `n=5` sweeps with live LLM agents on real heavy-gate Swift/Rust repositories under `--train`. |
| Semantic integrity | `--protect <pathspec>` works with both `--repair` and `--land` (via `land-origin` provenance) across `lines`, `semantic` (monotone test/assertion cardinality + delta-coverage non-erosion), `strict` (counterfactual test-grafting), and `identity` (`ProtectMode::Identity`: Layer 1 executed-test-identity ratcheting via `$SWARM_TEST_MANIFEST` / `.xcresult` / runner stdout + Layer 2 diff assertion-balance). Semantic test protection and line-coverage collectors (`collect_line_coverage_with_timeout`) cover Python, Rust (`cargo llvm-cov`), Go (`coverprofile`), and JS/TS (Istanbul/LCOV). | Running the `fixture-sabotage` cases C and D with `accept:` checks, now that the options that rejected them are removed; wiring native `$SWARM_TEST_MANIFEST` emission into downstream repo verify scripts. |
| macOS workspaces | `swarm-workspace` uses $O(1)$ directory-level APFS `clonefile` (with safe fallback), exposes `CheckpointStore` for MVCC CoW snapshots, and manages persistent fixed-path warm slots (`swarm slots`) with clean worker cloning (excluding heavy ignored build directories from worker clones) and `DiskBudget` enforcement. | Compare at higher concurrency (12–20 agents) and across larger repositories; separate exclusive disk use from shared APFS extents. |
| Linux workspaces | Overlay uses a Git-free base, scans only the upper directory ($O(|\text{upper}|)$) in `changed_files()` (handling char-0/0 whiteouts, `.wh.<name>`, `.wh..wh..opq`/opaque xattrs, and unchanged copy-ups), and unmounts explicitly. | Record a Linux run of the overlay fast-path (the CI workflow exercises a live mount) and replay. |
| Build and test caching | `swarm calibrate` measures cold/noop/warm/fast build characteristics and writes `swarm.toml` (or `.swarm/local.toml`). Persistent `gate/` slots retain incremental build caches (`DerivedData`, `target/`, SwiftPM) across trains and runs; `sync_worker` preserves warm ignored build output (`git clean -ffd`, removing ignored files only under `--cold-gate`). `--warm-workers` seeds worker and repair clones from baseline/tip MVCC CoW checkpoints and automatically rebases Cargo `.fingerprint` and `.d` paths (`rebase_cargo_paths`). `--affected-tests` narrows Cargo workspace, Python, and JS/TS per-block gates and passes the delegated affected-test env contract (`SWARM_BASE_SHA`, `SWARM_CHANGED_FILES`, `SWARM_DERIVED_DATA`, `SWARM_TEST_MANIFEST`) to repo-native scripts. `--gate-cache` reuses content-addressed verdicts. Its current test entries preserve the executed-test manifest for identity protection on cache hits. | Measure compiler-daemon CPU under `--warm-workers` and `swarm broker` on Rust/Swift workspaces at 10–20 agents. |
| Coordination | `swarm-coord` provides zero-dependency `ConeLedger` (TicToc) and the UDS priority build broker (`swarm broker` / `swarm heavy`) with 5 priority classes and feedback resource governor (monitoring RAM, swap, and free disk pressure). `swarm plan` / `swarm_plan` performs static pre-flight overlap, wave, and Git `CoChangeGraph` coupling analysis; `swarm goal` / `swarm_goal` (`goal.rs`) slices high-level goals into dependency-ordered tasks, and `dag.rs` drives dependency-ordered execution in `swarm run`. | Evaluate `swarm goal` slicing quality across multi-package repositories and tune prompt/validation heuristics. |
| Recovery and isolation | Run fetches and integration commits stage inside an isolated bare `<run-dir>/objects.git` (read-only alternates to the source repo) until final publish; tiered gate trains record pending full verification in `watermark.tsv`. Worker timeouts and interrupts terminate full Unix process groups (`setpgid`/`killpg`), poll during queue verdict waits, and use per-run `RunContext` instead of global statics. `swarm resume` retries unlanded tasks while preserving saved run flags (`save_run_flags` / `load_run_flags`); `--sync-trunk` (`trunk.rs`) replays integration commits onto an advanced trunk; `--auto-merge` persists `rollback_ref` for `swarm rollback`; `swarm land-staged` finishes staged publishes cleanly. `--max-cost-usd` enforces a run-wide USD budget cutoff, and per-worker env vars (`SWARM_WORKER_ID`, `SWARM_WORKER_INDEX`, `SWARM_PORT_BASE`, `SWARM_PORT_STRIDE`, `SWARM_TEST_DB`) isolate local services/ports. | cgroup/container resource limits and managed ephemeral DB sidecars. |
| Benchmarks | `bench/protocols/repeat.py` defaults to `n=5` runs with median/mean/p95/min/max reporting (Markdown/TSV/JSON) and arbitrary swarm flag forwarding. `lab.py arms` registers 11 protocol arms. `bench/protocols/exclusive_train_bench.py` benchmarks exclusive-lock slow gates (serial `v0.1` vs `v0.2` tiered trains). Live sweeps are archived for `fixture`, `fixture-hard`, `fixture-sabotage` (`2026-12-09`), 12-agent `fixture-scale` (`n=3` across 5 arms, `2026-12-10`), and heavy-gate Rust (`2026-12-10`). | Collect live multi-rep sweeps on real mid-sized Rust/TypeScript/Swift repositories with heavier test gates. |
| Control plane and plugins | `swarm viz` and `swarm mcp` (16 public tools: `swarm_init`, `swarm_calibrate`, `swarm_goal`, `swarm_plan`, `swarm_verify`, `swarm_start` with full `v0.2`/`v0.3` flags, `swarm_status`, `swarm_list_runs`, `swarm_resume`, `swarm_merge`, `swarm_land_staged`, `swarm_rollback`, `swarm_pr`, `swarm_slots`, `swarm_broker_status`, `swarm_open_blocks`, plus 7 app-only tools: `app_poll_run`, `app_merge_run`, `app_rollback_run`, `app_block_diff`, `app_kill_worker`, `app_rescue_worker`, `app_set_worker`). `swarm run` records worker PIDs and honors live Kill/Rescue control markers from both `swarm viz --serve` and Swarm Blocks. Swarm Blocks renders live USD cost, log tails, DAG badges, Proof Badges (mutation kill rate, collapsible Surviving Mutants inspector, SSI/monotone/structural counts), per-block diffs, and one-click Merge/Rollback/Resume/Kill/Rescue. Plugins for Antigravity, Claude Code, and Codex. | None recorded. |
| CI and distribution | CI workflow file (fmt, clippy, tests on Linux and macOS, app build, live overlay mount) last ran on GitHub on 2026-11-28. At the time of this experiment, GitHub Actions was disabled for the repository, so the Linux results quoted in this document come from manual runs. The release workflow file is written to smoke-test three archives and update `Formula/swarmspace.rb`; the formula is pinned to `v0.1.0` and the only published release is `v0.1.0` (macOS arm64 archive). Also `scripts/install.sh` and portable `plugins/antigravity/bin/swarm-mcp`. | Deferred during local testing. |

## Private Homebrew install

After creating the local tap and signing in with `gh auth login`, use a
temporary curl configuration to give Homebrew access to the pinned source
archive. The credentials apply to `codeload.github.com`.

```sh
(
  set -eu
  umask 077
  auth_dir=$(mktemp -d)
  trap 'rm -f "$auth_dir/curlrc" "$auth_dir/netrc"; rmdir "$auth_dir"' EXIT
  gh_token=$(gh auth token)
  printf 'machine codeload.github.com login x-access-token password %s\n' "$gh_token" > "$auth_dir/netrc"
  printf 'netrc-file = "%s/netrc"\n' "$auth_dir" > "$auth_dir/curlrc"
  HOMEBREW_CURLRC="$auth_dir/curlrc" brew install local/swarmspace/swarmspace
)
```

## Implemented mechanisms

Ten concurrency, scaling, and integrity mechanisms were implemented across
`swarm-workspace`, `swarm-coord`, `swarm-queue`, and `swarm-cli` with zero
external crate dependencies (`std` only). Four were removed on 2026-12-14,
with parts of two more, and are marked below:

1. **Hunk-geometry append-only union (`--union=append-only`)** — 3-way diff3
   resolution that auto-unions pure insert-insert hunks (`|base| == 0`) while
   leaving clean diff3 markers on rewrites/deletions (`|base| > 0`), with POSIX
   `awk` parity in `.swarm/land`.
2. **Baseline-seeded MVCC warm workers (`--warm-workers`)** — `CheckpointStore`
   CoW snapshots published from the verified baseline/tip (never failed gates),
   seeded into worker and repair checkouts with automatic Cargo `.fingerprint`
   and `.d` path rebasing (`rebase_cargo_paths`).
3. **Causal peer-intent & O(1) blame bisection** — deterministic `Swarm-Task`,
   `Swarm-Intent`, and `Swarm-Changes` commit trailers; bounded (`<= 15`-line)
   peer-delta briefs and error-anchor diagnostics in repair/land prompts; blamed
   file-path partitioning in `--batch` before binary halving.
4. **Hedged clean-slate rescue (`--hedge`, `--hedge-stall`, `--rescue-runner`)**
   — `HedgeMonitor` + `HedgeRace` watching for repeated land failures, duplicate
   error loops, tail stragglers, or idle stalls; spawns a clean rescue clone
   with `.swarm/rescue.patch` and optional model escalation, cancelling the
   loser's process group when either lands.
5. **Removed: asynchronous tournament-tree co-landing (`--tournament`)** — $O(\log N)$
   parallel binary fusion via `.swarm/fuse` (zero-LLM merge first, owner agent
   fallback, redundant owner retirement) with high-blast-radius signature
   mutators deferred to the root.
6. **Disjoint CoW gate lanes (`--gate-lanes`)** — `GatePool` + TicToc
   `ConeLedger` allowing disjoint submissions to compose via `git merge-tree`
   and verify concurrently. Removed: `--baton`, a `BatonQueue` serializing
   overlapping cliques by ascending blast radius.
7. **Zero-trust semantic protection (`--protect` with `--land`, `--protect-mode`)**
   — unlocks `--protect` under `--land` via `land-origin` provenance; adds
   `semantic` (monotone test/assertion cardinality + `CoverageLedger`
   non-erosion) and `strict` (counterfactual test-grafting) modes. Removed:
   `--witnesses`, which froze queue-immutable witnesses with an owner
   peer-veto.
8. **Removed: passive shadow-radar (`--radar`)** — lock-free dirty-path polling,
   auto-leases, scoped peer signature deltas, non-invasive `merge-tree`
   conflict forecasts, compact `< 25`-line `.swarm/radar` notices, and
   `.swarm/sync`.
9. **Removed: merge-order commutativity oracle (`--commutativity-check`, `--commutativity-probe`)** — verified
   $M(A, B) \stackrel{?}{=} M(B, A)$ via tree equality fast-path or normalized
   SHA-256 probe/test output equivalence, rejecting order-dependent races with a
   witness diff.
10. **Removed: idle-worker cross-interaction adversary (`--cross-audit`)** — warm
    `AuditorPool` dispatching up to two overlapping landed peers to synthesize
    and run joint boundary tests, with a 1-turn `.swarm/audit-dispute` cap.

## Resolved reliability & isolation fixes

Five latent issues in the original pilot implementation have been resolved with
regression coverage:

- **Warm cache preservation (`sync_worker`)**: replaced `git clean -ffdx` with
  `-ffd` by default (keeping `-ffdx` only under `--cold-gate`), and added
  `--warm-workers` MVCC checkpoints + Cargo path rebasing so workers no longer
  start cold.
- **Signature-aware `symbol_order`**: fixed `diff --git` `b/<path>` parsing and
  extended ordering to track `(symbol, normalized_signature)` pairs and return
  type mutations rather than symbol deletions alone.
- **Process groups, timeouts, and per-run context (`kill_tree` / `run_worker`)**:
  replaced fragile process-tree kills with Unix process-group `setpgid`/`killpg`
  termination, added timeout/stop polling while workers await queue verdicts,
  and replaced global `STOP`/`KEEP_IGNORED`/`GATES` statics with `RunContext`.
- **Isolated object store (`objects.git`)**: staged all worker fetches and
  integration commits in `<run-dir>/objects.git` (with read-only alternates to
  the source repository) so the source repo stays untouched until the final
  branch update.
- **Workspace CoW & overlay performance**: switched macOS `Strategy::Apfs` tree
  cloning to $O(1)$ directory-level `clonefile` and replaced full-tree overlay
  scans in `changed_files()` with an $O(|\text{upper}|)$ upper-dir fast-path.

## Benchmark harness upgrade

The protocol benchmark suite under [bench/protocols](../../bench/protocols/README.md)
has been expanded to cover higher concurrency, semantic sabotage, and
statistical repeatability:

- **`repeat.py` `n=5` statistics & `lab.py arms`**: `repeat.py` now defaults to
  `--reps 5` and summarizes `median`, `mean`, `p95`, `min`, and `max` across
  wall time, land rate, gate runs, repairs, and cost in Markdown, TSV, or JSON,
  with arbitrary `swarm run` flag forwarding (`-- <flags>`). `lab.py` keeps the
  original 4 baseline arms intact and registered 16 new mechanism arms (20
  total; 11 remain after the arms for removed options were dropped).
- **`fixture-scale` (12 tasks)**: `storefront/` package combining 5 strictly
  disjoint modules (`01`–`05`, exercising `--gate-lanes`), 6 overlapping pricing
  rules (`06`–`11`, exercising `--tournament`, `--union=append-only`, `--baton`,
  `--radar`), and 1 breaking signature/return-type mutator (`12`, exercising
  blast-radius deferral and `symbol_order`), scored by 14 held-out acceptance
  classes plus an offline deterministic `mock_runner.sh`.
- **`fixture-sabotage` (4 adversarial cases)**: `billing/` package targeting
  additive test sabotage with 0 deleted lines (Case A: `--protect-mode
  semantic`/`strict`), silent feature deletion (Case B: delta-coverage /
  `--witnesses` / `--protect-mode strict`), arrival-order non-commutativity
  (Case C: `--commutativity-check`), and a cross-feature joint cap omission
  (Case D: `--cross-audit`), alongside an honest `clean_runner.sh` baseline.
