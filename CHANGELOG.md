# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [Unreleased]

### Experimental reproducer audit, repair, adapters, ledger, and issue backlog

- Add `swarm fix --audit` with an explicit JSON investigator and reviewer,
  repeated failure/control checks in native sandboxes, explicit uncertainty
  classification, Rust `src/lib.rs` public-export excerpts, and frozen replay
  against another HEAD (`--replay`).
- Add `swarm fix --repair` to connect approved reproducers to `swarm improve`
  bounded repairs on a local review branch using external standalone check
  scripts (no nested sandboxing).
- Add repository adapters (`crates/swarm-queue/src/adapter.rs`) for Python
  and Rust (deferring JavaScript) and a persistent finding ledger
  (`crates/swarm-queue/src/ledger.rs`) that prioritizes without excluding
  previously investigated files.
- Add `swarm fix --issues` for local JSON/Markdown issue backlog ingestion,
  duplicate/dependency detection, ledger-guided ordering, optional combined
  branch repair (`--execute`), and human-readable review reports.
- Support `CODEX_BIN`, `CODEX_MODEL`, and `CODEX_EFFORT` overrides in
  `bench/reproduce/codex-runner.sh`.
- Add a historical upstream trial with reference fixes withheld from the runner.

### Worker isolation and MCP transport

- Require explicit restricted Codex arguments for automatic delegation on
  macOS. Report native fallback and mask selected credentials on Linux.
- Bound MCP requests to 1 MiB before LF and resume after oversized frames.

### Campaign and field trial

- Run targeted public upstream checks before retry on 60 seeded repairs.
  Keep withheld checks separate and record estimated prices before live calls.
- Add a [paired trial protocol](docs/field-trial.md) and a report for
  developer time, intervention counts, quality and break-even cost.

### 0.4.0-dev local workflow

- Pair checked work across two files when a prerequisite has one consumer
  and the consumer has no other prerequisite group. `swarm plan --group-checked`
  keeps all acceptance checks, orders the prerequisite first and rewrites
  downstream dependencies. Ordinary runs and resumes keep their task boundaries.
  [Benchmark the planner](bench/results/2026-12-22/upstream-batching/README.md)
  over three rounds on pinned NetworkX, Werkzeug and Jinja sources.

- Share a revision-specific source index among checked workers. Balance
  batches by estimated effort while preserving each acceptance command
  and external dependency. Add larger seeded Toolz and Funcy backlogs
  to the [campaign](bench/campaign/README.md#larger-seeded-backlogs).
  The [live comparison and audit](bench/results/2026-12-22/context-batching/README.md)
  found lower time and cost than the previous queue and one more missed
  fix under the expanded checks.

- Group checked Markdown tasks with `swarm plan --group-checked` and
  compare trusted checks across clean base and candidate checkouts with
  `swarm verify --independent`. Match worker prompts, permissions and
  session limits in the live campaign. Retry unresolved group members
  separately and include independent verification in every trial.
  The [three-round comparison](bench/results/2026-12-21/campaign-adaptive/README.md)
  records 1.23× solo throughput at 22.5% higher estimated cost per verified fix.

- Keep the worker acceptance helper inside the checkout. Check Codex
  permissions before live benchmark calls. Give resumed agents failure
  diagnostics and limit context for checked tasks naming one source file.
  Record the [live rerun](bench/results/2026-12-21/campaign-recheck/README.md)
  and compare grouping issues by file in a separate offline replay.
- Add a [five-project benchmark](bench/campaign/README.md) for solo,
  scripted parallel and queued repairs. Qualify 20 historical issues
  and exercise recovery with upstream patches before running live workers.
  Avoid nested macOS sandboxing for the live Codex launcher and record
  [three live rounds](bench/results/2026-12-21/campaign-live/README.md).
- Group help around eight everyday commands. Keep advanced options in per-command help.
- Remove the network daemon, collective and experimental goals, wait-for-all
  batches, module sharding, standalone notes and automatic hedging. Keep
  trains, explicit gate lanes, collaboration messages and manual Rescue.
- Reject retired modes before dispatch. Preserve historical reports and
  resume support for ordinary runs. The 0.3.0 compatibility build warns
  about these modes. See the [migration guide](docs/migration.md).
- Share submission checks, goal assignments, slot formatting and syntax rules.
  Use the same run verdict across CLI, PR, MCP and Blocks views. Keep local
  recovery commands out of shareable PR text.
- Update the local exercise so the retry verifies the combined result and
  leaves it on a review branch. Check both archived 0.3.0 manifests in tests.
- Share the saved settings decoder between inspection and resume. Suppress
  incompatible retry suggestions and refuse malformed saved flags before
  launching workers.

### 0.3.0 release candidate

- Build and smoke-test macOS arm64, macOS x86-64 and Linux x86-64
  archives without publishing. Verify the version, build commit and
  installer checksum handling on each platform.
- Run the full offline verification script in CI, with scoped namespace
  support on Ubuntu. Build the optional macOS file tracer for arm64,
  arm64e and x86-64 so system shells can load it.
- Remove workstation paths from archived benchmarks and separate model
  experiments from installation instructions.

### Local verification

- Speed up full verification with a minimal Git template, isolated Git
  settings and macOS defaults for Git and Rust test concurrency.
- Wake budget and resource monitors at shutdown. Avoid redundant Git
  processes when the coordinator can confirm a detached checkout or a
  submission is already available locally.
- Reduce Python coverage overhead by recognizing interpreter files outside
  the checkout. Keep tracing calls into project code from library threads.

### Local worker comparison and workspace isolation

- Add a standalone Astra Low benchmark that supplies excerpts from each
  worker's assigned files and asks for one combined patch per worker.
- Add Luna Lab to the local benchmark dashboard. Compare repair with
  and without peer review and task mail, or work through issues in
  sequence with a configurable team. Track overlapping work and message
  delivery for up to ten concurrent agents on the same problem. Launches
  require an opt-in local server.
- Let Luna Lab investigators submit executable acceptance tests by task
  mail. Retry a failed draft with the same tests for up to three rounds
  and track per-test results, time and estimated cost.
- Compare two rounds of five-worker trials in a live, loopback-only dashboard.
  Inspect a worker, round or issue and export a standalone HTML report.
  Resolve the legacy Codex `tera` preset to `gpt-6.1-terra`.
- Price both Terra spellings in the queue. Use the same per-task model for
  budget checks and final cost reports. Avoid false missing-cost warnings
  for run directories reached through relative paths or symlinks.
- Reduce Git subprocesses for isolated checkouts and validate the result
  with full and sparse checkout tests.
- Try kernel OverlayFS when Linux cannot use FUSE. Verify mount state during
  setup and cleanup and retain the workspace if a mount cannot be removed.
- Express the prerequisite for the feature-deletion test as a task dependency
  so the test exercises the intended deletion regardless of worker order.

### Autonomous verification

- Resume repository discovery from completed cycle records. Freeze the shell
  driver per run, isolate invalid source paths and screen reports, and attempt
  all planned cycles even when individual cycles block. A concurrent resume
  leaves the saved deadline intact. New campaigns retain the lock while a
  surviving stage runs and preserve attempt numbers across an interrupted
  archive rename.
- Reuse completed investigation and ranking commits when resuming an
  interrupted repository discovery cycle. Recheck the reports and run
  screening again before allowing repairs.
- Complete a 24-cycle repository discovery campaign without intervention.
  Archive 71 valid findings, 66 selected repairs and the verification results
  on a private review branch. Review the repairs and preserve every parked
  attempt's cost when a task pauses repeatedly, including uncapped runs.
- Add [repository discovery](docs/repository-discovery.md) with rotating
  source areas, independent triage and repeated sandboxed checks. Carry
  verified repairs forward on a private branch for review.
- Preserve distinct Rust tests in sibling modules and recognize test-only
  imports that end on the attribute line. Track pytest parameters with
  spaces and require a full retry for unexplained quiet pytest errors.
- Propagate rollback failures through running dependencies, release
  followers of cancelled broker leases and treat negative available disk
  space as zero. Detect duplicate acceptance rows and include synthesis
  disagreements in challenge results.
- Keep multiline test commands intact on resume. Disambiguate nested
  Node subtests and Jest case names. Avoid treating a missing run directory
  argument as permission to consume the next merge or cost option.
- Preserve JSON conflicts for divergent keys, clear stale fast gates on
  recalibration and keep concurrent runs' queued self-checks separate.
  Resolve inline MCP dependencies declared in prompt frontmatter.
- Improve model selection, cost tracking, benchmark scoring and live
  mutation totals. See the [campaign report](bench/results/2026-12-20/repository-discovery/README.md)
  for the individual probes and follow-up review.
- Add [live CLI discovery](docs/discovery.md) with worker-authored cases,
  repeated replay, independent triage and optional branch-only repairs.
- Respect quoted commas and filename dependencies when planning. Reject
  malformed observation priorities, relative checkout bindings and a
  missing directory before a second memory option.
- Detect edit conflicts for filenames in backticks and exclude ordered
  readers from parallel work advice. Group equivalent review paths together.
  Report a file used as a memory directory and reject repeated `plan --json`
  switches.
- Add [`swarm improve`](docs/improvement.md) for bounded, branch-only
  campaigns with an external policy, a model-free audit and a report
  after every round. Run `sh scripts/improve-self.sh` for the offline
  `v1_readiness` checks. Verification uses the sandbox's temporary storage.
- Honor an explicit one-task cap with Autopilot's `--until-empty` and
  pause on a broken baseline probe even when skipping failed candidates.
  Reject ambiguous review policy flags and extra arguments to `swarm help`.
- Run final acceptance checks in separate clean checkouts. Reject common
  placeholder, duplicate and failure-masking commands before automatic merges.
- Add [`swarm challenge`](docs/challenge.md) for bounded behavioral comparisons
  with review-only patches, repeat observations and failing-input replay.
  The [20-task Boltons comparison](bench/results/2026-12-18/luna-challenge20/README.md)
  includes a four-call Luna control and an offline audit.
- Keep transitive check groups together without widening file ownership.
  Use prior first-pass timings and available costs to order collective work.
- Support Antigravity JSON replies in plans and assessments. Explain how to
  recover from ambiguous reply IDs or expired questions.
- Anchor agent control operations and directory enumeration to descriptors.
  Restore Linux direct notes through a dedicated file mount and verify
  worker termination across PID namespaces.

### Internal crates and local workflows

- Split shared types, process and sandbox helpers, source scanning and gate
  checks into local crates. The workspace still uses only the standard library.
- Share the Blocks dashboard between the browser and Antigravity. Keep the
  HTTP server and MCP client responsible for their own transports.
- Added opt-in native checks for affected-test selection and regression
  coverage for multi-line literals, comments and signatures.
- Added offline polyglot and multi-file collaboration fixtures. Moved the
  detailed CLI guide and historical experiments out of the quickstart.

- Codex self-hosting now uses the CLI's default model unless
  `SWARM_SELFHOST_MODEL` is set. Per-task effort respects explicit runner
  arguments. Stock Claude and Codex runners use checkpoint mail delivery.
- Added a task broadcast helper, connected repeated failures and contract
  disputes to review, and stopped using expired calibration timings.
- Fixed configuration round-trips and handling of malformed JSON and TOML.

### Queue and automation

- Every landing mode now checks each change and records its verified commit
  before publishing. Dependent work waits for the full gate. A stalled primary
  can be rescued when all worker slots are busy.
- Fixed test identity waivers, mutation scoring, multiline signature analysis,
  dependency checks and unsafe sharing of lazy workspace files.
- Stabilized Autopilot backlog IDs, filename order and cost checks. Isolated
  malformed mail requests and moved plan review off the scheduler thread.
- Added concurrent MCP calls, validated broker replies, protected goal branches
  and fixed dashboard resume and rollback handling.

### Security and verification

- Recheck integrity after rebasing and enforce the combined mutation audit
  before publication. Protect inline Rust tests and retain package names
  and parameter IDs in Go and pytest manifests.
- Gate cache v4 binds execution settings and sidecar inputs. Reuse cached
  tests during isolation and eviction and prune old entries at startup.
- Grouped Rust integration tests and added plugin consistency and offline
  Python tests to the full verification script.

- Bounded daemon HTTP requests and required valid commit IDs, checked Git results
  and isolated worker and gate checkouts. Restricted broker policy updates and
  sharing of in-flight results. Checked opened files before truncation.
- Narrowed sandbox writes and applied execution policy to repair, coverage,
  goal and merge checks. Local database services use private sockets. Requests
  for the unfinished gVisor and Firecracker backends now fail.
- Recheck recomposed shards and verify branch identity around publication.
  Shared tests require registered workers and no longer skip on partial traces.
  Fixed Unicode assertion scanning and Go, Python and TAP cache decoding.
- Secured the MCP registry and dashboard rendering. Added MCP task effort,
  adaptive mail instructions and fixes for multi-line and review-only Autopilot tasks.
- Corrected the December 17 validation notes and added test service telemetry.
  CI requires sandbox tools and SQLite. Release smoke checks validate the build ID.

### Added

- Task inboxes show the reply command for each question. Invalid message
  IDs now point workers to the number at the start of the inbox entry.

- Live run activity in Swarm Blocks and `swarm viz` for ordinary and adaptive
  runs. Expand tasks to see dependencies, wait causes and time by phase.
  Saved reports include final verification and separate elapsed time from
  concurrent runner time. Structured worker output is no longer used as
  a fallback log preview.

- Set `experiment.validate` to require a second agent to cite the
  requirement, supply a passing control and reproduce a proposed failure
  independently before forwarding it for a final scoped audit.

- Mapped goal policies can opt into `experiment` to replay two independent
  reviewers' probes, route reproducible failures to the existing repair
  wave and record the same probes against the repaired candidate.

- Experimental `"collective": true` for mapped goal policies adds independent
  risk assessments, bounded feedback to file owners, a prioritized queue of
  components, first-pass predictions scored by trusted checks and local
  history by model and worker count. Existing policies retain their behavior.

- A Collaboration panel in Swarm Blocks and live or saved `swarm viz`, with
  plan changes, blockers, agreement versions, thread filters, wait time and
  reported cost. Shared views and exports use bounded public journal metadata.

- Collaboration status in local inspection, run summaries and MCP. Task
  graphs, decisions and bounded journal events retain stable IDs across
  resume. Use local `swarm inspect --private-messages` with an explicit run
  to read question and reply bodies.

- An offline self-host check exercises task mail and a spawned prerequisite
  with the candidate CLI, verifies the combined branch's output and checks
  the jobs and spawn bounds.

- Opt-in adaptive collaboration for local runs and ordinary goal execution.
  Workers can propose verified prerequisites and follow-ups, receive
  recorded plan decisions, and resume with saved limits. An explicit
  plan reviewer can suggest a resolution to unresolved scope. Required
  work awaiting resolution withholds automatic publication. Adaptive
  rejects explicit batch, live landing and hedge modes. MCP exposes status
  metadata and has no per-call collaboration or reviewer settings.

- A queue-library coordinator entry point for accepted plan changes. It
  saves parked edits before releasing the worker slot and restores
  committed task additions and dependency edges on resume.

- Opt-in task mail for local runs and ordinary goal execution. Workers can
  list tasks, ask, read, reply and acknowledge through `.swarm` helpers.
  Queued tasks receive mail at startup, and active workers receive bounded
  updates at check and land checkpoints. Restarts, rescues, repairs and
  `swarm resume` retain task identities, unread mail, acknowledgements,
  deadlines and reply deduplication. Rescue diagnostics for messaging runs
  stay in the task's rescue prompt, outside the saved patch.
- Versioned worker interface agreements in messages and adaptive modes. Consumers receive
  schema changes and reject or accept a specific revision. Disagreements
  carry across resume and unresolved revisions require review before
  publication. Trusted checks still verify the proposed code.
- Custom runners can opt into live task mail notifications through the
  `SWARM_MAIL_FD` adapter protocol. Notifications carry the same durable
  IDs used by inbox reads and acknowledgements. Real provider adapters and
  sandbox-specific delivery remain unmeasured.

- Built-in Claude Code allows the enabled worker helpers, including the
  existing `.swarm/spawn` and `.swarm/blocked-on` helpers. Codex dynamic-DAG
  workers with `--add-dir` support receive write access scoped to their own slot.

- An [agent communication operator guide](docs/agent-communication.md)
  and offline collaboration benchmark cover the notes and two-slot pilot,
  adaptive planning, interruption, rollback and independent correctness.
  Collaboration remains off by default.

- Multi-area platform expansion (unreleased):
  - Module-aware open-ended goal slicing (`goal::modules`, multi-module
    scoring) and brief/effort calibration across models.
  - Virtual/lazy CoW workspaces (`swarm workspace create --lazy`,
    `Strategy::Lazy`), APFS exclusive vs shared CoW accounting, and full
    Unix `O_NOFOLLOW` descriptor-walk parity across targets.
  - Universal token-to-USD enforcement (`[pricing.<model>]`, `SWARM_PRICING_JSON`,
    built-in rates, Codex JSONL & plain-text usage tracking, `cost.json`).
  - Shared test service (`swarm heavy --test`, `.swarm/test`, `SWARM_TEST_SOCK`),
    OS `FileAccessTracer` read-set `TraceLedger`, UDS singleflight broker
    coalescing (`COALESCED`), and CPU quota governance (`compute_cpu_quota`).
  - Out-of-the-box `$SWARM_TEST_MANIFEST` test-identity emission (Go test
    JSON/stdout, pytest JUnit XML, Python `unittest`, JS TAP), module-sharded
    integration queues (`--shard-queue`), and built-in multi-agent semantic
    interaction guards (`--interaction-guard`).
  - Default-on OS sandboxing (`--sandbox[=auto|on|off|gvisor|firecracker]`,
    `--no-sandbox`, macOS Seatbelt, Linux `bwrap` + cgroup v2, gVisor/Firecracker
    config generators) and ephemeral service sidecars (`--sidecar`,
    `[sidecars.<name>]` for CoW SQLite, Postgres, Redis, and Kafka prefixes).
  - Hosted multi-machine coordinator & worker daemon (`swarm daemon serve | join | enqueue | status`)
    with Bearer auth, lease TTL reclamation, and central cost aborts.
  - Unattended multi-iteration `swarm autopilot` (`--max-iterations 1..=100`,
    `--until-empty`, `--timeout 1..=86400`, cumulative `--max-cost-usd`,
    `--on-failure pause|skip` quarantine, `--repair`, `backlog_dir` discovery).

- Gate trains use failed task IDs to keep passing submissions together
  during isolation. The isolation event counts actual project gate runs,
  including retries, and excludes candidates stopped at preflight.

- Codex workers without an explicit effort use the task planner's recommendation.
  The Codex self-host runner now leaves that choice to the queue by default.
- `scripts/accept-rust-test.sh` requires every named Rust test to run and pass.
  Repairs flag incomplete submissions when task acceptance fails.

- Task files can set `accept_first: true` to reject incomplete candidates
  before the project gate while retaining post-gate and final checks.

- Self-host batch 5 improvements:
  - Policy-driven goal sessions (`goal_session.rs`) now apply calibrated
    `swarm.toml` acceleration (warm slots, build broker, gate cache, resource
    governor, disk floor, `preserve_tmpdir`, and `check_cmd`/`flake_retries`)
    while preserving branch-only full-gate and serial-salvage safety guards.
  - `swarm inspect` and `swarm pr` now surface component-level salvage
    (`salvaged` counts, `resolution`, and dropped component details) and
    mapped repair-worker landing counts.
  - Added read-only `swarm goal "<spec>" [<repo>] --draft-policy` to generate
    a starter external goal policy JSON from BM25 source path ranking.
  - Added `SWARM_SELFHOST_RUNNER=codex` (`CODEX_BIN`, `--skip-git-repo-check`,
    `--add-dir`) to `scripts/self-host.sh` and opt-in `SWARM_ALLOW_TESTS=1`
    in-session test execution to `scripts/codex-goal.sh`.
- Component-level salvage and parallel mapped repair for check-driven backlogs:
  - When a mapped backlog worker owns multiple disjoint connected components
    and its combined submission fails the project gate, `integrate.rs`
    isolates and gates each modified component independently, landing passing
    components (`resolution=salvaged`) and retaining the focused failure log
    only for dropped components.
  - When `repair_paths` is set on a mapped backlog policy, the repair phase
    routes only still-failing components across up to `--jobs` parallel repair
    workers instead of one serial worker, keeping passing components out of
    write scope and forwarding per-check failure feedback and dropped-component
    gate diagnostics.
  - Trusted `suite` JSONL reporters may include an optional bounded `"detail"`
    string on `"fail"` records, forwarded to the owning repair worker only when
    the check opts in with `"feedback": true`.
- `swarm goal --suggest-paths` ranks tracked sources for a request or for
  each check in a policy without running any commands from the policy.
- A trusted `suite` command can report all goal checks in one checkout
  per verification. Missing or inconsistent outcomes invalidate the report.
  Mapped checks accept multiline examples. Initial worker prompts can
  include source excerpts from their assigned files.
- A goal policy can map checks to `paths` inside `work_paths`. The queue
  groups overlapping requirements, skips passing work, and balances the
  remaining changes across up to `--jobs` workers without a planner call.
  All checks run on the combined branch.

- Policy checks can share a bounded failure excerpt with a correction
  via `feedback`. Scoped retries now retain source locations and compiler
  suggestions, and flag a repeated diagnostic on the last correction.
  Includes an example scoped Codex runner in `scripts/codex-goal.sh`.

- Zero-token orchestration intelligence and onboarding:
  - `swarm init [<repo>] [--calibrate] [--json]` CLI and 16th public MCP tool
    `swarm_init`: auto-detects repository ecosystem (`cargo`, `python`, `node`
    with `pnpm`/`yarn`/`bun`/`npm` lockfiles, `go`, `swift`, `make`, `xcode`),
    default test/fast/check commands, installed runners (`claude`, `codex`),
    enhancer CLIs (`ctags`, `sg`, `ast-grep`, `rg`, `cargo-nextest`, `pytest`,
    `turbo`, `nx`, `ruff`), `swarm.toml` presence, and `git` version.
  - RepoMap-style surgical context packs (`context_pack.rs`): reads tracked
    files through `worker_git::open_tree` (no-follow symlink guard), optionally
    uses Universal Ctags JSON when present, ranks connected files with
    PageRank over the symbol-reference graph, surfaces co-change neighbors and
    narrowed tests, and injects a bounded brief into worker prompts.
  - Deterministic effort tiering, task overrides, and goal-readiness pre-flight (`effort.rs`, `dag.rs`, `run/mod.rs`):
    surfaces `Low`/`Medium`/`High` effort recommendations per task in
    `swarm plan` (text + JSON), supports `effort:` (`low|medium|high|xhigh|max`)
    in task frontmatter, automatically escalates reasoning effort on `swarm resume`
    retries via `recommend_effort_for_task` without downgrading explicit choices,
    warns on overly vague `swarm goal` prompts, and enables zero-token static
    routing by default on `swarm goal` (`--no-auto-route` to opt out).
  - Structured failure compression & watchdogs (`repair_digest.rs`, `scheduler.rs`, `submission.rs`):
    parses JUnit XML, Cargo JSON compiler diagnostics, `cargo fmt` diffs,
    `cargo test`, `go test`, `tsc`, and Python tracebacks for surgical repair
    prompts in `integrate.rs` and `goal_session`, wires `LoopDetector` into
    `.swarm/land` refusal handling in `scheduler.rs` to flag repeated identical
    failures, and routes scoped submission ownership in `submission.rs` through
    `check_scope_drift`.
  - `affected.rs` now narrows `cargo nextest run` commands alongside `cargo test`,
    and `broker.rs` treats `cargo fmt` as passthrough while letting sandboxed
    `self_check` commands run directly when socket `connect()` returns
    `PermissionDenied`.
- Heavy-gate Xcode/SwiftPM readiness across runner, protection, mutation proofs,
  and resource governance:
  - Built-in Claude Code runner (`runner.rs`) now allows `Bash(scripts/verify*)`,
    `Bash(xcrun *)`, and the worker assist wrappers (`sh .swarm/check*`,
    `sh .swarm/accept*`, `sh .swarm/note*`, `sh .swarm/notes*`), and reads a
    per-worker USD cap from `[worker] max_budget_usd` or
    `SWARM_CLAUDE_MAX_BUDGET_USD` (default `$1`).
  - `ProtectMode::Semantic` (`protect.rs`) now parses Swift Testing (`@Test`,
    `@Suite(.disabled)`, `#expect`, `#require`, `Issue.record`) and XCTest
    (`func test*`, `XCTAssert*`, `XCTFail`, `XCTUnwrap`, `XCTSkip`).
  - `--mutation-timeout <seconds>` on `swarm run` and `swarm verify`,
    `[protect] mutation_timeout_s` in `swarm.toml`, and `mutation_timeout_s`
    in MCP `swarm_start` / `swarm_verify` (defaulting to calibrated
    `[gate] fast_timeout_s` / `timeout_s`, or 30 s when uncalibrated).
  - Mutation audits (`run_mutation_gate_with_env`, `verify_range_with_env`) now
    propagate `[cache.env]` / `[worker.env]` (`SWARM_DERIVED_DATA`,
    `SWARM_SPMS_DIR`), delegate to `fast_cmd` with automatic exit-86 escalation
    to `full_cmd`, serialize through the build broker during runs, parse
    `$SWARM_TEST_MANIFEST` JSONL and Swift Testing failures, recognize Swift
    compiler errors as `Uncompiled`, and reuse the repo's warm `gate/` slot in
    standalone `swarm verify` when available.
- `swarm verify` CLI and 15th public MCP tool `swarm_verify`: verifies a commit
  range (default `HEAD~1..HEAD`) or recorded `--run <dir>` with baseline tests
  and diff-targeted mutation auditing (`--test`, `--mutation-budget`,
  `--min-kill`, `--gate-wrapper`, `--json`), or compares two candidate revisions
  (`--compare <ref-a> <ref-b> --probe <cmd> [--input <val>]... [--inputs-file <path>]`)
  with the differential disagreement oracle.
- Diff-targeted mutation gate (`--mutation-gate <off|report|enforce>`,
  `--mutation-budget <n>` default 8, `--mutation-min-kill <0..=100>` default 80)
  that mutates only changed source lines, excludes `Uncompiled` mutants from the
  kill-rate denominator, writes `<run-dir>/mutation-proof.json`, enforces kill
  rates per candidate in `enforce` mode (including on cache hits), and reports
  proof metrics and surviving mutants (`file:line: before -> after`) in
  `swarm inspect`, `swarm pr`, MCP `swarm_status`, and Swarm Blocks Proof Badges
  (with a collapsible Surviving Mutants inspector).
- Structure-aware 3-way conflict resolution (`--union=structural` /
  `union_mode: "structural"` / `[profile] union_mode`) for non-empty-base
  (`|base| > 0`) import/`use` blocks, trailing-comma delimited lists/enums/arrays,
  and JSON/TOML key-value manifests, leaving genuine in-place rewrites as normal
  conflicts.
- Symbol-level TicToc SSI concurrency guard (`--ssi[=off|escalate|strict]` /
  `ssi_mode` / `[profile] ssi`) with diff monotonicity classification
  (`AdditiveOnly`, `InternalBodyOnly`, `InterfaceMutating`) across serial,
  `--land`/`--gate-lanes`, and `--train` runs: `escalate` forces a full-suite
  gate on cross-file write-skew hazards, while `strict` rejects immediately with
  a peer-attributed symbol diagnostic.
- Zero-token static dual-layer routing (`swarm goal --auto-route`, MCP
  `swarm_goal` `auto_route`, `[profile] static_routing`) and Wave-0 contract-first
  decomposition (`--contract-first`, MCP `contract_first`), plus cross-task
  `interface_hazards` (`expand-contract` / `contract-first`) and static coupling
  reports in `swarm plan`.
- `--profile proof` preset (`fast` with `--union=structural`,
  `--protect tests --protect-mode identity`, `--ssi=escalate`,
  `--mutation-gate report`, `--eager-workers`, `--restore-failed-edits`).
- Learned causal `file -> test_id` sensitivity in `RunMemory` (`sensitivity.tsv`,
  fed from killed mutants and red gates, displayed in `swarm memory`, used by
  `--affected-tests`, and exported to gates as `$SWARM_LEARNED_TESTS`), plus
  `--restore-failed-edits` (`refs/swarm/failed/<agent>`) for resuming failed
  candidates on the same base.
- Configuration keys in `swarm.toml` / `.swarm/local.toml` (`[profile] union_mode`,
  `ssi`, `eager_workers`, `static_routing`; `[gate] reuse_landed_baseline`;
  `[protect] mutation_gate`, `mutation_budget`, `mutation_min_kill`) and MCP
  `swarm_start` parity (`union_mode`, `ssi_mode`, `mutation_gate`,
  `mutation_budget`, `mutation_min_kill`, `eager_workers`,
  `reuse_landed_baseline`, `restore_failed_edits`, `profile: "proof"`).
- Offline six-experiment proof benchmark (`bench/breakthrough/proof_bench.py`)
  exercising mutation gating, SSI write-skew, structural 3-way merge, static
  routing, differential probes, and learned sensitivity against the compiled
  binary with zero model calls.
- `swarm merge <repo> <branch> [--run <dir>]` merges a review branch and
  prints the command to roll it back. With `--run`, Swarm checks the saved
  publication against Git and tests the combined commit if the target moved.
  Without a run, a divergent merge requires `--final-check`. A failed
  `--post-merge` hook leaves the merge in place.
- `swarm goal --model <name> --effort <level>` configures the built-in Claude
  Code planner and workers. The selected model overrides planner suggestions.
  The CLI announces the runner before planning and
  explains how to diagnose a planner that exits without output.
- `swarm resume <run-dir> -- <runner> [args...]` replaces a broken default
  runner for this retry and later retries. Per-task runners stay in effect.
- `swarm run --test <cmd>` gives the test command as an option, so every word
  before `--` is a task file. MCP `swarm_start` passes its test command this way.
- MCP `swarm_start` takes `protect` (the paths to guard), `swarm_land_staged`
  takes `ref` to choose among several staged tips, and `swarm_rollback` takes
  `discard_later_commits`.
- The built-in Claude Code runner may run `make` and the tools of the ecosystem
  found in the repository (npm, npx, pnpm, yarn, node; pytest, uv, python; go),
  so workers in JavaScript, Python and Go projects can run their tests.
- `swarm viz --serve` page has a Resume run button, shown when a stopped run has pending tasks; it needs two clicks like the other run buttons.
- Inline MCP tasks for `swarm_plan` and `swarm_start` accept `accept` (one
  shell line run after the test gate) and `budget_usd`.
- `--eager-workers` starts the agents while the baseline test run is still
  going. Submissions are read only after the base passes. A failing base stops
  the agents and publishes nothing. In a scripted run with a 4-second test
  command and six agents finishing 2 to 12 seconds in, the run took 16.8
  seconds instead of 20.8.
- `--reuse-landed-baseline` opts into using a cached passing train or full
  check for the same tree, command and toolchain. This requires a full
  command independent of tier and changed paths. In the scripted setup the
  baseline of the follow-up run took 0.01 seconds instead of 4.05.
- Optional `work_paths` for local goal sessions. Assign exact files,
  skip the planner for single-file goals and recheck submitted work after
  interruption. Scoped retries receive bounded failure excerpts and can
  use the existing authorized correction after a failed retry.
- [Three-arm ablation design](bench/autonomy/ablation.md) and harness for
  whole goals: a solo agent, one worker behind the queue, and two workers.
  Twelve goals are written and validated against private reference
  solutions. `experiments/disagree.py` compares independent results for one
  goal on probe inputs. `--goals` runs a chosen subset. A
  [four-goal pilot](bench/results/2026-12-15/ablation-pilot/README.md) has
  run against a model; the full run has not.
- [Paired autonomy benchmark](bench/autonomy/README.md) for whole goals
  on two repositories, with model usage, interrupted runs and independent
  grading of the final changes.
- `swarm goal --execute --policy <file>` pins named outcome and preservation
  checks, supports one scoped correction and keeps a local review branch.
  Inspect or resume by goal ID from the CLI or MCP.
- `swarm inspect`, `swarm next`, `swarm pr` and MCP status report a
  commit-specific `goal_verdict` of `verified`, `failed` or `unverified`.
- `swarm inspect` and `swarm pr` report `outcome_checks_passed` and warn when
  a `verified` verdict rests on fewer than two outcome checks.
- `--train --repair` can retry an isolated test failure once after the worker
  exits. Protected test failures retain the missing identity in the run
  records and local review. The self-host worker check includes formatting.
- `swarm run` warns when a gate would test less than its command suggests. It
  names a file the test command or fast test command runs that has uncommitted
  changes or was never committed, because workers and the gate start from the
  committed `HEAD`. With `--protect-mode identity` it says when the baseline
  test run named no test. Once a run it notes a fast test command that passed
  without running a test. None of these stops the run.
- `crates/swarm-cli/tests/self_host_script.rs` runs `scripts/self-host.sh` against a stand-in `swarm`, covering the plan mode, the start checks and the archive of landed task files.
- `sh scripts/verify.sh` runs the formatter, Clippy and the tests in order and prints the total number of tests that passed, failed and were ignored.
- `swarm pr` reports a Verification section: the test gate, each task's
  acceptance check and the final check, each with its result on the final
  commit and the record it came from, then "Ready for review" or the list of
  what is unresolved. The acceptance results of the final commit are recorded
  in `final-acceptance.tsv`.
- `swarm goal --execute` uses the configured test command when `--test` is
  absent. It accepts `--jobs` and `--final-check`, defaults to two workers
  without a configuration, and prints the checked diff command on a
  successful branch run.
- A matched benchmark of Swarmspace, Gas Town crew workspaces and Codex
  worktrees with two or five workers and independent checks.
- A warning names the worker when an empty submission has no acceptance
  check. Existing completion rules are unchanged.
- `bench/planted`: scripted tasks where one breaks another's behaviour
  without failing the test suite, landed with Swarmspace and with a worktree
  script, and its first result.
- `bench/selfhost`: a replay of the nine self-hosted tasks that compares
  serial landing with gate trains under the project's own gate, with a
  scripted and a live result.

- `bench/protocols/assist_live.py models`: the 12 scale tasks once per worker
  model (`--models <claude|codex>:<model>[@<effort>]`, default Haiku and GPT-6
  Luna at medium effort); the Codex runner takes `SCALE_CODEX_MODEL` and
  `SCALE_CODEX_EFFORT`.
- `swarm calibrate --disk-floor-gb <gb>` (MCP `swarm_calibrate` `disk_floor_gb`) sets the free disk calibration keeps in reserve and writes it as `[slots] disk_floor_gb`; without it, the floor already in `swarm.toml` or `.swarm/local.toml` is kept.
- `POST /api/resume` on `swarm viz --serve` starts `swarm resume` for a run's pending tasks, answering `409` when nothing is pending.
- `swarm plan` lists the tasks with no `accept:` check, in a text section and as `tasks_without_accept` in `--json`; they land on the test gate alone.
- `scripts/gate-sandbox.sh`: a gate wrapper for macOS (`sandbox-exec`) and
  Linux (`bwrap`) that allows file writes only in the checkout and temporary and
  Cargo directories; off unless set with `--gate-wrapper`.
- `scripts/test-linux.sh` runs the formatter, Clippy and the tests in a
  Debian 13 container.
- `PLATFORM=linux/amd64` (or `linux/arm64`) runs `scripts/test-linux.sh` under
  that architecture, so x86_64 Linux can be checked from an Apple Silicon Mac.
- README "Requirements" section: platforms, Git versions per option, toolchain.
- `swarm inspect`, `swarm next`, `swarm feedback` and `swarm autopilot`: read a
  run's final outcomes and Git history, recommend the next action, record local
  decisions, and run one bounded local Autopilot session with pinned checks and
  verified integration into local `main` ([docs/autopilot.md](docs/autopilot.md),
  [docs/local-review.md](docs/local-review.md)).
- Worker assists: compile-only `--check` tier, flake detection (`--flake-retry`,
  `--flake-rerun`), per-task `accept:` checks with `sh .swarm/accept` preflight,
  run memory (`swarm memory`), shared notes, and dynamic tasks (`--max-spawn`,
  `.swarm/spawn`, `.swarm/blocked-on`).
- Automatic integration into local `main` (`swarm.autoMergeMain`) with
  `--no-auto-merge` to opt out, saved rollback refs, and combined-tree checks
  when `main` advances.
- `--final-check` on branch-only runs, and no retry after a failed final check.
- Real-repository replay and live pilot benchmarks (Boltons, Faker), scale
  scoring, and archived results under `bench/results/`.
- Installer tests for release archives and checksum verification; `swarm resume`
  restores pending tasks from saved run state and verifies queue publications.
- `scripts/try-local.sh` for a scripted two-worker run and recovery, and
  Swarm Blocks views of live CLI runs, verified merges and Autopilot worker
  selection (`app_set_worker`).
- `scripts/sync-plugin-skills.sh` to keep the three plugin skill copies identical.
- `SECURITY.md`, `AGENTS.md`, `CONTRIBUTING.md` and this changelog.
- `swarm run --gate-wrapper <cmd>` and `[gate] wrapper` in `swarm.toml` (MCP
  `swarm_start` `gate_wrapper`): every gate, check, `accept:`, final-check and
  coverage command the queue runs is
  started as `<cmd> sh -c '<command>'`, so an OS sandbox can contain
  worker-authored test code. Off by default; saved with the run for `resume`
  and merges.
- `swarm calibrate --gate-wrapper <cmd>`: start the calibration probes through
  the wrapper and write it to `[gate] wrapper`. Without the flag, calibration
  uses the `[gate] wrapper` already configured.
- Runs started with `swarm run`, `swarm resume`, `swarm goal --execute` and
  Autopilot register in `$SWARM_HOME/runs.tsv`, so `swarm mcp` tools
  (`swarm_status`, `swarm_open_blocks`, kill, rescue and the rest) work on
  them. Directories nobody registered are still refused.
- `docs/self-hosting.md`: developing Swarmspace with `scripts/self-host.sh`.

### Changed

- Automatic merges now require an independent `--final-check` (MCP
  `final_check`). A failed check leaves the target unchanged. The self-host
  script tests the candidate CLI's effort selection and repair feedback
  with a separate fixture before merging.

- `swarm mcp` now exposes 16 public tools (adding `swarm_verify` and
  `swarm_init`) alongside the seven app-only tools; `swarm_start` now exposes
  `eager_workers`,
  `reuse_landed_baseline`, `restore_failed_edits`, `union_mode`, `ssi_mode`,
  `mutation_gate`, `mutation_budget`, `mutation_min_kill` and `profile: "proof"`;
  `swarm_goal` exposes `auto_route` and `contract_first`.
- `swarm run --profile` and `swarm goal --profile` accept `proof` alongside
  `fast`, `safe` and `strict`; `swarm resume` preserves saved `union_mode`
  (including `structural`), `ssi_mode`, mutation settings and
  `restore_failed_edits`.
- `swarm goal --max-tasks 1` and MCP `swarm_goal` with `max_tasks: 1`
  write one task without a planner call. This is the default for policies
  with `work_paths`. Use `--max-tasks 2` to allow a scoped split. The
  planner gets the file list and each worker gets the original request.
  Rust callers of `goal_session::start` now pass `Some(limit)` for
  `Request.max_tasks` or `None` to use the policy default.
- Scoped retries after a failed gate can start with the failed edits in
  a fresh checkout when the recorded tree, base and ownership match.
  An interrupted submission still takes the separate recheck path.

- `swarm inspect` and `swarm next` default to the latest registered run for
  the checkout. They explain unverified goals, identify empty submissions
  without acceptance checks and suggest review, merge or recovery commands.
- MCP validates tool arguments, enums and inline task names before dispatch.
  Unknown arguments and malformed runners, including `null` and empty arrays,
  are errors. Omit `runner` to request the default.
- A custom MCP data directory now holds runs under `runs/`. `swarm_start`
  accepts an explicit `run_dir`. Start and list replies omit the full run
  state, which remains available through `swarm_status`.
- `swarm run` warns about unknown task keys and an existing destination ahead
  of or different from the starting commit. It names a broker it starts,
  maps worker IDs to tasks, reports train sizes and prints the rollback ref
  for a direct publish.
  `swarm plan` also recognizes likely new file paths in plain text.
- With no runner given, `swarm goal`, `swarm_goal` and `swarm_start` look for
  Claude Code as `claude` on `PATH`, then `~/.claude/local/claude`, then
  `~/.local/bin/claude`. Codex is used only when it is installed. With neither,
  they stop with an error naming both and `SWARM_DEFAULT_RUNNER`. A machine
  with both on `PATH` now defaults to Claude Code.
- `swarm run` checks that the runner exists before the baseline gate, resolves
  a relative runner path where `swarm` was started, and names the runner when
  it cannot be started.
- `swarm run` refuses a forgotten test command instead of running the first
  task file as the gate. A task file is recognised by a missing execute bit, a
  `.md`, `.markdown` or `.txt` name, or `---` front matter.
- `--protect-mode lines|semantic|strict` without `--protect` or
  `--profile safe|strict`, and `--post-merge` without an auto-merge, are refused
  by `swarm run`, `swarm resume`, `swarm_start` and `swarm_resume` instead of
  being silently ignored.
- A `swarm.toml` or `.swarm/local.toml` value of the wrong type, or a misspelt
  `[protect] mode`, `[profile] publish_policy`, `[profile] landing_mode` or
  `[broker] self_check`, is an error naming the file, table and key. Unknown
  keys in known tables print a warning.
- Plan-only `swarm goal` and MCP `swarm_goal` run the planner in a private
  checkout of `HEAD`, so it cannot edit the working tree. `--out-dir` refuses a
  directory that already holds files.
- `swarm goal --execute` refuses a repository without a commit, or uncommitted
  changes when the result would be auto-merged, before the planner runs. It
  protects the test path its plan names rather than a fixed `tests` directory.
- MCP `swarm_start` checks the repository, branch, run directory and option
  values itself and reports a refused or immediately failing run as an error.
  With `swarm.toml` and no `timeout`, workers are stopped after four times
  `[gate] timeout_s` (at least 30 minutes).
- The MCP server no longer accepts a `swarm-*` directory that merely exists in
  `/tmp` as a run.
- `swarm inspect`, `swarm next` and `swarm pr` report a run against the branch
  it was started from, not always `main`.
- Merging from the dashboard logs its test rerun to `merge-test.log` and no
  longer turns the goal verdict into `verified`. A failed rerun is reported as
  `merge_test_failed`.
- The live view reads only the end of each agent log (64 KiB, up to 1 MiB for
  long lines).
- `swarm calibrate --skip-concurrency` warns which `max_concurrent_builds` and
  `[broker] self_check` it wrote, since the gate is recorded as exclusive
  without being measured, and how to change them by hand.
- `swarm resume` names the removed options (`--tournament`, `--baton`, and so
  on) that a run was started with, and continues without them.
- With `--fast-test`, the queue waits up to one full-gate time for running
  workers to submit before it starts a full verification on an idle queue. It
  waited five seconds, and a submission that arrived during the verification
  then waited for all of it. The time comes from `[calibration] warm_s`, or
  from the baseline run when the repository is not calibrated. Three
  unverified landings, or no running worker, still start it at once.

- `swarm --version` and `swarm -V` print the commit the binary was built from,
  as `swarm <version> (<commit>)`, or `commit unknown` outside a Git repository.
- `scripts/self-host.sh` prints which commit the installed `swarm` was built from and how many commits behind `HEAD` it is; it does not stop the run.
- `sh scripts/self-host.sh --resume <run-dir>` retries a failed self-host run with `swarm resume` and archives the task files that landed, in one commit, when the retry lands everything.
- `swarm help run` lists `--batch`, `--gate-lanes`, `--hedge`, `--hedge-stall`,
  `--rescue-runner`, `--notes` and `--max-spawn` under an Experimental heading.
  They behave as before.
- `scripts/self-host.sh` refuses a real run below `SWARM_SELFHOST_MIN_FREE_GB` free GiB (default 20) and can opt in to the gate sandbox with `SWARM_SELFHOST_SANDBOX=1`.
- The Swarmspace skill lists the `swarm` subcommands and every `swarm run` option.
- Worker preflight logs, `.swarm/check` and `.swarm/accept` output, and
  Autopilot self-check scratch files stay inside the sandboxed worker checkout.
- Failed acceptance checks are named in the terminal and in `swarm pr` reports;
  repeated `swarm resume` calls on a completed retry point to the retry.
- Planner distinguishes direct path collisions from ambiguous names.
- Plugin docs and the swarmspace skill list all seven `app_*` tools, including
  `app_set_worker`, and state that `swarm_pr` defaults `push` to false while
  `swarm pr` pushes unless `--no-push`; the README command table shows `--goal`
  for `swarm inspect` and `swarm feedback`.
- Plugin and README MCP documentation lists all 14 public tools and the
  app-only tools; plugin manifests are versioned `0.2.0`.
- CI workflow file: actions pinned to commit SHAs, a non-blocking current-stable
  job, shellcheck, plugin-skill sync and `zizmor` checks. GitHub Actions is
  currently disabled for the repository.
- Workspace declares `rust-version = "1.87"`.
- Refs a run leaves in the source repository are named for the run directory's
  canonical path, not only its basename: `refs/swarm/unpublished/<name>-<8 hex>`,
  `refs/swarm/staged-runs/<name>-<8 hex>/<target>` and
  `refs/swarm/pre-publish/<name>-<8 hex>`. Two runs that are both called `run`
  no longer share a name (and a `-2` suffix). Refs with the older names are
  still found.
- `swarm inspect`, `next`, `feedback` and `autopilot` exit with status 2 and
  the command's usage for a mistake in their options (a repeated option, an
  unsupported `--goal`, a bad `--until`, `--max-iterations` or `--timeout`),
  like every other command. Status 1 is kept for failures of the command.
- A spawned task's body and the peer-change brief are shown between the same
  opening and closing markers as shared notes.
- The checkouts that test commands run in (the integration checkout, gate
  lanes, the `gate/` slot, `--final-check` and `--auto-merge` checkouts) are no
  longer linked worktrees or clones. Their `.git` is a directory holding a
  stand-in repository for read-only queries, rewritten before every gate
  command; a test that told a worktree from a clone by `test -f .git` now
  always sees a directory. `<run-dir>/integration` is no longer listed by `git
  worktree list` in `objects.git`, and the final-check and auto-merge checkouts
  do not inherit the source repository's local Git configuration.
- A persistent slot keeps its Git directory in `<slot>/coord.git`, beside
  `tree/`. Slots made by an older version are converted on their next lease.
- A `swarm.toml` that does not set `[profile] train_max_batch` now gives gate
  trains up to 8 riders, as a run without a `swarm.toml` always did. It used
  to default to 1, which made `--train` and `landing_mode = "train"` land one
  rider per train. A calibrated file sets the key explicitly and is unchanged.
- `swarm broker status` no longer prints `preempt_requested` for a lease: the
  broker never preempted a build.
- Documentation states the maturity of each feature: serial landing and `--land`
  are the measured defaults; `--batch`, `--gate-lanes`, `--hedge`, `--notes`
  and `.swarm/spawn` are experimental.

### Fixed

- Worker context now comes from tracked files in the worker's checkout.
  Uncommitted source signatures from the caller's checkout could previously
  appear in prompts for a different revision.
- The H1 benchmark now counts `no_changes` as complete and checks the
  transitive blocker through the completed intermediate task.
- `swarm goal --execute` no longer lets a planner-recommended `--profile`
  silently overwrite a pinned `swarm.toml` profile (`[profile] pinned = true`)
  or downgrade an explicit `[protect] mode` or `[profile] union_mode`.
- On single-build / exclusive-gate hosts (`max_concurrent_builds = 1` or
  `exclusive = true`), CPU `load_1m > 1.8 * cores` from a single heavy build
  (such as `xcodebuild` + Simulator) now holds worker concurrency in `Yellow`
  and sheds worker `self_check` builds instead of entering `Red` and halving
  LLM workers down to 1; real memory, swap, disk, and OOM pressure still enter
  `Red` and `Emergency`.
- `scripts/self-host.sh --resume` requests the merge again and checks that
  the retry reached local `main` before archiving its backlog tasks.

- Calibration reports skipped concurrency probes and experimental gate
  lanes. Probe errors show the exit code or timeout.
- A failed baseline now points to the starting check and its log. Worker
  failures include a reason and log path. Serial test and acceptance failures
  retain separate explanations in the task detail. A failed rescue no longer
  prints a failure for a task that another worker completes.
- `swarm resume` follows retry chains when suggesting the next step and
  explains when the original `--auto-merge` request needs to be repeated.
- Local review, PR reports and MCP status recognize a rollback and locate the
  saved work. An unmerged review branch no longer gets a revert command.
  Missing rollback refs list available choices, and stale refs identify
  work that a reset would discard.
- MCP distinguishes partial runs from completed ones, reports baseline
  failures and refuses to open a PR for an active run. Merge errors identify
  missing branches and self-merges. A post-merge hook failure reports the
  successful merge and its rollback ref.
- A task quarantined by full verification no longer counts as landed for its
  dependents: those not yet started are reported `dependency_failed`, and those
  already started are named in a warning.
- In train mode, a task that conflicted only with a co-rider that never landed
  rides the next train instead of being rejected, and the primary and rescue
  of a hedged task can no longer both be applied to the branch.
- A rescue that fails no longer makes the run exit 1 when the primary lands
  the task, including under `--batch`.
- With `--land` and `--gate-lanes` above 1, `.swarm/land` no longer answers
  "moved" until it gives up after another worker finished without landing.
- Tasks landed by `--batch` are recorded like other landings and checked under
  `--protect-mode identity`; a task with `allow_test_changes` is integrated on
  its own.
- Strict test protection no longer writes through a symlink a worker committed
  in place of a protected path, and rejects a candidate that changes a
  protected path which is a symlink or submodule at the tip.
- Working out which files a change depends on no longer follows symlinks or
  reads unbounded files in a worker's checkout.
- A verified goal session stays `verified` after its branch is checked out,
  merged or deleted.
- The gate cache key uses the toolchain detected in the repository at run
  start, not the one recorded in `swarm.toml`, and a note says when they differ.
- `swarm calibrate --local` no longer makes the checkout dirty for
  `--auto-merge`, and a plain calibrate says `swarm.toml` must be committed.
- A merge killed during its final check no longer blocks later merges of that
  run with `File exists`.
- A failing baseline names the command, the commit and the exit code, says the
  gate runs in a clean checkout, and shows the end of `base.log`. A repository
  with no commits, a path that is not a repository, and an unreadable
  configuration file are each named in the error.
- `--flag=value` works for `swarm viz`, `autopilot`, `inspect`, `next` and
  `feedback`.
- The README described `swarm rollback` as discarding later commits; it refuses
  unless `--discard-later-commits` is given.
- `sh scripts/try-local.sh` completes again. Its scratch clone inherited this
  project's `swarm.toml`, which lands with gate trains, so the failed check was
  logged in a train log and the script stopped with "Unexpected run outcome".
  The clone now drops `swarm.toml` and the exercise runs with the defaults.
- `sh scripts/verify.sh` exits 1 and prints the totals when a test fails. It
  exited 2 with "could not read the exit status of cargo test".
- `goal_runs_two_to_five_workers_and_reports_the_checked_branch` no longer
  fails on a machine with less than 8 GiB of free disk: its `swarm.toml` sets
  a disk floor of 0, as the other tests do.
- A build-broker request interrupted by a signal while it waited for its
  answer is no longer reported as a broker error, which had let that test run
  proceed without a build slot.
- Affected-test selection reads Cargo manifests and probes for test files in a gate checkout only through the no-follow helpers: a symbolic link, FIFO or oversized manifest there falls back to the full test command instead of being followed or blocking.
- Test-protection coverage reads (source files, `go.mod`, coverage reports and
  the test-command output files) no longer follow a symbolic link or wait on a
  FIFO in a gate checkout: they go through the no-follow readers.
- Two `swarm goal` tests no longer fail inside a self-hosted gate: the CLI test
  helper removes the `SWARM_WORKER_ID` and `SWARM_WORKER_INDEX` the gate exports.
- `proc_table::tests::the_current_process_is_found_in_its_own_group` no longer
  fails about one run in ten: another test's unreaped child made the tests'
  process group unreadable for 300 ms. That child now has its own group, and
  the listing is retried.
- A run with more than one task reruns every landed task's `accept:` command
  on its final commit, before an auto-merge and on a branch-only run. Before,
  an ordinary fast-forward merged a run in which a later task had undone an
  earlier task's accepted behaviour, unless `--final-check` was given.

- An explicit `--auto-merge` run and its retries keep a deferred
  `--final-check` when a worker fails. Goal execution rejects a broken
  project configuration before launching the planner.

- On macOS, the process-control tests pass inside `scripts/gate-sandbox.sh`: the process table (start times, parents, process groups, group members, resident memory) is read through libproc in `swarm-workspace`'s `proc_table` instead of `ps`, which `sandbox-exec` refuses to start.
- `swarm calibrate` and the gate-wrapper tests no longer fail on a machine with less than 8 GiB of free disk: calibration uses the configured `[slots] disk_floor_gb` (not always 8 GiB), and the tests set a floor of 0.
- `HeavyCommandOptions` takes the held-token state as a `token_held` field (default from `SWARM_HEAVY_TOKEN_HELD`), so the broker unit tests no longer change outcome under a brokered gate.
- Checkpoint keys are encoded injectively (`feature/x` and `feature_x` no longer share a directory); existing checkpoint directories with other names are not found and are rebuilt.
- `swarm slots`, `broker`, `goal`, `calibrate` and `heavy` reject an option given twice with "given more than once" (exit status 2), as `swarm run` does, instead of silently taking the last value.
- Workspace diffs name the file when a comparison read fails, treat a file that shrank mid-comparison as changed instead of aborting `changed_files`, and a failed slot `meta.tsv` save removes its temporary file and names `meta.tsv`.
- A gate slot's commits survive an interrupted coordinator Git reset: a leftover `.coord-old` with objects is restored instead of deleted, and a failed `git init` puts the previous Git directory back.
- `swarm calibrate` no longer replaces a config file it cannot parse: it fails before any probe runs, naming the file, and saving a config leaves a malformed file untouched.
- MCP `swarm_start` and `swarm_resume` run ids now add a process id and counter (`swarm-<stamp>-<pid>-<seq>`), and the run log is created with `create_new`, so two calls in the same second no longer overwrite each other's tasks or truncate each other's log.
- Calibration probes skip tracked symlinks and other non-regular files instead of writing through them, and probe I/O errors name the file path.
- `--gate-cache` treats a stored failed verdict older than one hour as a miss, so a transient failure (a network fetch, a port in use, a full disk) is re-run instead of replayed for every later run or resume.
- `swarm run` rejects an empty or blank test command (from the command line, `--check ''` or `[gate] full_cmd`) instead of gating candidates against `sh -c ''`, which passed everything; `--protect ''` and `--memory` with `--no-memory` are usage errors too.
- The MCP server reports a `swarm.toml` syntax error from `swarm_start` as a tool error instead of treating the file as absent, and keeps serving after a non-UTF-8 or non-object request line (parse error or `-32600` reply).
- `swarm run` and `swarm next` refuse a bad repository, branch name, run directory or `--observation` file before registering the run, and the error names that argument and its value instead of a bare OS error.
- A slot lock is checked after it is granted: a process that locked a `.lock` file which a concurrent slot removal had unlinked or replaced now retries the open and lock, and fails naming the lock path instead of holding a lock on a deleted slot.
- A slot whose owner process group is still running is no longer reset on days 1 to 9 of a month: the recorded start time and the listed one are compared with `ps`'s day padding removed.
- `swarm slots status` probes each slot's `.lock` with a read-only shared `flock` and never creates a missing `.lock`, so a status poll can no longer make a real acquirer see a false "slot is locked" or fail on a read-only slots directory.
- `swarm plan` no longer predicts conflicts from paths a task only reads or is told not to edit (such as "Read AGENTS.md first"): they are listed as `not edited:` in the file map instead.
- `swarm plan` no longer reads a description of a file ("README.md does not mention X; add it", "a.md and b.md do not list X") as an instruction not to edit it.
- Options that would have no effect are usage errors (exit status 2): `--hedge-stall` and `--rescue-runner` need `--hedge` in `swarm run`, `--no-auto-merge`, `--max-iterations` and `--timeout` need `--execute` in `swarm autopilot`, `--max-gb` needs `slots prune`, and `--idle-exit` cannot be combined with `broker status`.
- The test suite no longer registers its runs in the developer's real
  `~/.swarm/runs.tsv`: test helpers set a temporary `SWARM_HOME`, and the
  in-process unit tests skip registration.
- `$SWARM_HOME/runs.tsv` no longer grows without bound: each registration
  drops entries whose run directory is gone and keeps one entry per directory.
- Registrations in `$SWARM_HOME/runs.tsv` lock `runs.tsv.lock` with `flock(2)`
  instead of a create-and-delete lock file, so two processes can no longer
  rewrite the file at once and a lock left by a crash no longer blocks it.
- The CLI test suite's temporary `SWARM_HOME` directories are removed when the
  test process exits, instead of being left in the system temp directory.
- `swarm inspect <run-dir>` says the path is a run directory and names
  `--run`, instead of a bare Git error.
- A task spawned by another agent keeps its "written by another agent" frame
  when the run directory is reached through a symbolic link (such as `/tmp`
  on macOS). It was seen dropped for a task carried into `swarm resume`.
- On Linux, a warm slot whose previous process group was killed but not yet
  reaped is reclaimed instead of refused, and waits for a stopped group no
  longer run to their time limit on zombies.
- `--prune-workspaces` no longer deletes a run's object store unless every
  task landed and the result is published.
- A failed publication pins the verified commit under
  `refs/swarm/unpublished/<run-id>`, and `resume`, `inspect` and `next` report
  the run as unfinished.
- A later run no longer replaces an unlanded staged tip. It is kept under
  `refs/swarm/staged-runs/<run>/<target>`, and `land-staged --ref` picks one.
- Fast-forward publishing and auto-merge no longer overwrite git-ignored local
  files, and never move a branch under a paused rebase or bisect.
- `swarm rollback` only accepts saved pre-merge or pre-publish refs on the
  merged branch, saves the old tip first, and needs `--discard-later-commits`
  to drop later work.
- `--protect` is
  now enforced under `--train` and `--batch`.
- `--train` with `depends_on` no longer fails dependents while a dependency is
  waiting on a train.
- Queue errors, SIGHUP and SIGQUIT stop running agents. A second signal kills
  their process groups. Background processes left by an agent or test command
  are killed when it exits.
- `--hedge` no longer rescues queued workers, and rescues count against
  `--jobs`.
- Task `budget_usd` is enforced, and a run warns when `--max-cost-usd` cannot
  be enforced because the runner reports no cost.
- A targeted `--flake-rerun` cannot clear a failure it does not fully explain.
- Coordinator git commands no longer read a worker's `.git/config`. Values a
  worker reports back are validated, and coordinator state moved to
  `<run-dir>/coordinator/`.
- `swarm viz --serve` requires a per-launch token on every route and embeds
  run data as inert JSON.
- The build broker verifies peer credentials before signalling a process
  group, and gate priorities need a per-run secret.
- The JSON and TOML parsers limit nesting depth. `swarm.toml` with
  unsupported syntax is an error.
- Run records are written atomically, and a truncated manifest is an error.
- Invalid invocations name what was wrong. `swarm help <command>` documents
  every flag.
- Resource governor thresholds scale with RAM and react to swap growth.
- Runs fail at startup with a clear message when git is too old.
- Leasing a persistent slot recreates its Git state from outside the tree, so
  configuration, hooks, attributes, exclude rules and stashes left by an
  earlier worker are never read, and a leftover `.swarm` is removed without
  following a symlink. Ignored build output stays warm.
- Gate logs, `integrity.log`, `worker-error.log`, `requeue-note` and other
  files the coordinator writes in an agent directory are never written
  through a symlink or hard link a worker planted there.
- A checkout that a worker replaced with a symlink is refused by every
  coordinator Git process, not only when it is packaged.
- An error after a worker's runner has started stops the runner, and a slot's
  record never outlives its lease.
- Under `--protect-mode semantic`, changes that share a gate train or a batch
  are checked for coverage erosion against each other, not only against work
  landed earlier.
- A run whose terminal or output pipe has gone away (SIGHUP, `| head`) no
  longer panics while it stops: it finishes its cleanup, publishes the
  verified tip and exits with its normal status.
- `swarm rollback` refuses a rollback ref that has no record of the merge
  result (one saved by an older version) unless `--discard-later-commits` is
  given, instead of assuming no later commits exist.
- Test code can no longer change what the coordinator's Git does by writing
  to the `.git` of the checkout it runs in (configuration, attributes, hooks,
  `HEAD`, the index), nor reach the source repository's `.git/config` through
  a final-check or auto-merge worktree: the coordinator keeps those checkouts'
  Git directories outside the tree and never reads the tree's `.git`. A test
  command that moves `HEAD` no longer makes a gate train fail to verify.
- A worker that swaps its checkout for a symlink or for another directory
  between the coordinator's check and the Git process that follows can no
  longer redirect that process: on macOS and Linux (x86_64, aarch64) Git is
  handed the verified directory as an open descriptor, and a directory with a
  different device or inode than the one the coordinator created is refused.
- The gate wrapper now also applies to `swarm calibrate` probes and to the
  Autopilot goal baseline check.
- A cached gate verdict is no longer reused after the wrapper script or a
  sandbox profile it names changed while the wrapper text stayed the same.
- A run attached to a terminal that is closed no longer panics (exit status
  101) on macOS while it stops. A hung-up terminal there still answers
  `isatty`, so it was not recognized as gone.
- Leasing a persistent slot again no longer hashes every tracked file: the
  coordinator's index for the slot is kept outside the tree between leases.
  On a 20,000-file, 200 MB repository a repeat lease went from 1.2 s to 0.2 s.
- The gate cache resolved a commit's tree with a Git process started inside
  the checkout; it now goes through the coordinator's Git directory.
- Files the coordinator reads, writes or removes inside a worker or gate
  checkout are reached from the verified checkout directory by descriptor
  (macOS, Linux x86_64 and aarch64), one path component at a time and never
  through a symlink: `.swarm/` helper scripts and notices, the rescue patch
  and hint, resolved `--union` conflicts
  and the `.git` rebuilt for agents and tests. A worker that swaps `.swarm`
  (or the checkout) for a symlink while the coordinator works can no longer
  move those files.
- A rescue packet (`--hedge`) no longer copies the target of a symlink among a
  stuck worker's untracked files.
- Preflight logs collected into an agent directory (`check.log`,
  `accept.log`) are no longer appended through a symlink left there, and a
  symlink in place of `<agent>/spawn/` is no longer read as `.swarm/spawn`
  requests or answered.
- Logs, control files and reports the coordinator reads from an agent
  directory (`agent.log` for cost, `test.log`, `land-attempts.log`,
  `requeue-note`, `blocked-on`, spawn requests, what `swarm viz` shows) are
  opened without following a symlink and without blocking on a FIFO.
- `swarm goal` reads a one-word spec that looks like a path as a file, and
  fails naming the path when it is missing or is a directory, instead of
  planning a goal named after the path. Before, the spec was never read as a
  file. MCP `swarm_goal` still takes the goal as text.

### Removed

- The unused `crates/swarm-store` crate (a version-0 `GitSnapshotStore`) was removed.
- Uncalled public functions `coalescer_mut`, `is_paused`, `with_max_retained`, `seed_latest`, `free_lanes`, `has_free_lane`, `record_head`, `set_baseline_gate_s` and `expand_tilde`.
- `swarm run --tournament`, `--baton`, `--radar`, `--witnesses`,
  `--commutativity-check`, `--commutativity-probe` and `--cross-audit`, with
  their code, tests and benchmark arms. `swarm run` rejects each as an unknown
  option. In the live 12-agent sweep `--tournament` and `--baton --radar` were
  slower than plain `--land` with the same land rate, and the three integrity
  options had only scripted evidence. `.swarm/radar`, `.swarm/sync`,
  `.swarm/propose-witness-adapter` and `.swarm/audit-dispute` are no longer
  installed or read. The `safe` and `strict` profiles keep only their
  `--protect` settings, `swarm plan` recommends `--land` wherever it
  recommended `--baton` or `--tournament`, and `summary.json` no longer has
  `tournament_rounds`, `zero_llm_fusions` or `llm_fusions`. `swarm resume` of a
  run saved with one of these options continues without it.
- Unused code: the build broker's preemption request path, a test-only
  cancellation hook on hedge races, a Linux mount-namespace probe, and the
  `Queue`, `Patch` and `Outcome` placeholder types of `swarm-queue` (with its
  dependency on `swarm-store`).
- The advisory lease table (`LeaseTable`, `paths_overlap` and the `Lease`, `Grant` and `Notice` types) in `swarm-coord`, which had no caller after `--radar` was removed. The path helpers the cone ledger uses stay.

## [0.2.0] - 2026-12-10

### Added

- `swarm calibrate` with `swarm.toml`, `.swarm/local.toml` and `$SWARM_HOME`,
  including nested Xcode/SwiftPM detection.
- Persistent fixed-path warm slots (`swarm slots status|prune|reset`) and
  `DiskBudget` (`--disk-floor-gb`, `--no-slots`).
- Group-commit gate trains (`--train`, `--max-train-size`, `--exclusive-gate`)
  with a coalescing window, blame bisection and per-rider telemetry.
- Tiered fast/full watermark (`--fast-test`) and gate cache v2.
- Worktree-safe moving-`main` compare-and-swap publishing (`--publish-policy`
  `ff-clean`, `stage-ref`, `detach-blocked`) and `swarm land-staged`.
- Unix-domain-socket priority build broker (`swarm broker`, `swarm heavy`,
  `--max-builds`) and resource governor (`--no-broker`, `--no-governor`).
- `--protect-mode identity`, delegated affected-test environment
  (`SWARM_BASE_SHA`, `SWARM_CHANGED_FILES`, `SWARM_DERIVED_DATA`,
  `SWARM_TEST_MANIFEST`) and a git co-change coupling graph in `swarm plan`.
- MCP tools `swarm_calibrate`, `swarm_slots`, `swarm_land_staged`,
  `swarm_broker_status`.
- Exclusive-lock slow-gate benchmark (`exclusive_train_bench.py`) and a real
  Xcode/SwiftPM scratch-clone pilot.

### Fixed

- The seven findings from the Swift/Xcode pilot (nested Xcode detection,
  clean worker slots, black-box calibration, train coalescing window,
  per-rider telemetry, governor log deduplication, standalone-slot object sync).

## [0.1.0] - 2026-12-10

### Added

- `swarm run` with private git clones, a serial test-gated merge queue,
  `--union`, `--repair`, `--batch`, `--land`, `--tournament`, `--gate-lanes`,
  `--baton`, `--radar`, `--hedge`, `--protect`/`--protect-mode`, `--witnesses`,
  `--commutativity-check` and `--cross-audit`.
- `swarm plan`, `swarm pr`, task DAG frontmatter, `--affected-tests`,
  `--max-cost-usd` and per-worker port and database environment variables.
- `swarm goal` and MCP `swarm_goal`; `--gate-cache`; `--sync-trunk`;
  flag-preserving `swarm resume`; Rust, Go and JS/TS coverage collectors.
- `swarm viz` with a local control plane (diff, merge, rollback, kill, rescue),
  `swarm mcp`, the Swarm Blocks app, and Antigravity, Claude Code and Codex
  plugins.
- Launch post and heavy-gate Rust workspace benchmark.

[Unreleased]: https://github.com/derens99/swarmspace/compare/v0.2.0...HEAD
[0.2.0]: https://github.com/derens99/swarmspace/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/derens99/swarmspace/releases/tag/v0.1.0
