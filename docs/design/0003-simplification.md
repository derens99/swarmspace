# 0003 · Simplify Swarmspace around verified local work

Implemented locally against `0518a55` on December 21, 2026. The original
plan below uses the pre-change counts. See the [implementation record](#implementation-record)
and [migration guide](../migration.md) for the current behavior.

Make one workflow easy to learn. Give Swarmspace a backlog, state how to
check each outcome, and get a local branch with a clear account of what
passed, what failed, and what can be retried. Optimize for one machine.

## What users should see

The [CLI table](../../crates/swarm-cli/src/main.rs) currently defines 25
commands and 64 flags for `run`. The [MCP inventory](../../crates/swarm-queue/src/tools.json)
defines 23 tools including app actions. Group the CLI as follows. Keep all
supported commands discoverable in help and keep their existing names.

| Group | Commands | Decision |
| --- | --- | --- |
| Everyday work | `init`, `plan`, `run`, `goal`, `improve`, `inspect`, `resume`, `pr` | Lead help and the README with these eight. |
| Review and publication | `next`, `feedback`, `merge`, `land-staged`, `rollback` | Keep explicit decisions and recovery separate from reading status. |
| Local operations | `calibrate`, `slots`, `broker`, `heavy`, `memory`, `workspace` | Keep available for tuning and troubleshooting. |
| Integrations | `viz`, `mcp` | Keep both clients of the shared run state. |
| Specialized workflows | `autopilot`, `challenge`, `verify` | Maintain existing behavior. Freeze expansion this cycle. |
| Retire | `daemon` | Remove the multi-machine execution path after deprecation. |

Give people three starting points. Use `plan` and `run` for written tasks,
`goal` for a spec or resumable policy session, and `improve` for an audit
or repeated repairs against mapped checks. Keep the existing no-credentials
exercise first. Make review branches the recommended path and leave existing
merge settings intact.

## Remove in the next breaking release

Give each removal one release of warnings first. Each row is a separate,
revertible change. The motivation for the scheduler cuts is lower maintenance
cost. We have no usage telemetry establishing that these features are unused.

| Order | Retire | Migration and behavior lost |
| --- | --- | --- |
| 1 | `daemon serve/join/enqueue/status` and the network coordinator in `daemon.rs` | Use local `run --jobs` for one host. Remote leasing and multi-host execution have no replacement. Preserve the local Unix build broker and MCP server. |
| 2 | Goal policy `collective: true` and `experiment` including `validate` | Use ordinary mapped checks, `suite` and scoped `repair_paths`. Promote useful generated examples to reviewed checks. Retire scouting, learned collective assignments and automatic reviewer probes. Keep standalone `challenge`. |
| 3 | `--batch` and its wait-for-all scheduler | Recommend `--train` with `--max-train-size` for shared gates. Trains can start early. They do not guarantee a single all-worker batch or the same ordering. Preserve serial landing, `--land` and train failure isolation. |
| 4 | `--shard-queue`, TOML `[profile] shard_queue` and the MCP `shard_queue` input | Use ordinary scheduling or explicit `--gate-lanes` for concurrent verification. Module-specific routing goes away. |
| 5 | Standalone `--notes` and TOML `[worker] notes` | Keep notes inside `--collaboration messages` and `adaptive`. Mail adds capabilities, so require explicit opt-in. Keep historical notes and run memory readable. |
| 6 | `--hedge`, `--hedge-stall`, `--rescue-runner` | Drop automatic duplicate workers and alternate rescue commands. Preserve manual rescue from the app, one-winner handling, cancellation, ordinary `--repair` and explicit `resume`. |

The [collective comparison](../../bench/results/2026-12-17/collective/README.md)
found the same four complete fixes in twelve attempts with four ordinary
slots and four collective slots. Mean times were 53.1 and 122.8 seconds.
[Reviewer validation](../../bench/results/2026-12-17/validation/README.md)
completed none of twelve attempts on previously missed issues. These small
studies justify prioritizing the simpler path for this project. The
[16-worker trial](../experiments/2026-12-17.md) did successfully exercise
sharding alongside other features. Replay that fixture without sharding
and compare completion, wall time and gate counts before removing it.

## Consolidate before deleting code

1. **Submission handling.** Move the duplicate base validation, packaging,
   object fetch and reply handling in [scheduler.rs](../../crates/swarm-queue/src/run/scheduler.rs)
   and [train_loop.rs](../../crates/swarm-queue/src/run/train_loop.rs) into
   `run/submission.rs`. Keep lane selection and train enrollment separate.
   Move `submission_changed_files` out of `run/batch.rs` before removing batch.
   Test empty, invalid, failed-fetch and successful submissions in both paths.
2. **Goal sessions.** Keep the existing shared `Session`. Share any repeated
   assignment and check handling across `execute.rs` and `improve.rs`.
   Preserve audit-only success with findings, round limits, cost stops and
   resumable goal semantics. Extract `collective::response` for `challenge.rs`
   before deleting the collective module. Keep both discovery scripts on
   `improve` and preserve their JSON reports.
3. **Status and clients.** Use one source for destination, verdict, reasons
   and suggested commands across `inspect`, `next`, PR reports, MCP and
   Blocks. Keep ranking and feedback in the review layer. The web and MCP
   views already share state. Test their agreement on failed, partial,
   merged and rolled-back runs. Keep private messages out of shared output.
4. **Small duplicates.** Share the slot status formatter between CLI and MCP.
   Move common identifier and keyword rules from `semantic.rs` and
   `gate_pool.rs` into `swarm-syntax`. Test the existing differences in
   language keywords and standard types before extracting the common subset.

## Keep and protect

- Keep isolated checkouts, validated file access, sandbox and gate wrappers,
  process cleanup, test identity and assertion protection, and budget limits.
- Keep dependency scheduling, mapped file ownership, component salvage,
  scoped repair, final acceptance replay, independent auto-merge checks,
  publication guards, rollback and durable run records. A green project
  test alone must never become a verified goal.
- Keep warm slots, snapshots, gate caching, trains and the broker used by
  [self-hosting](../self-hosting.md). Preserve existing profiles and overrides.
- Freeze new work on adaptive planning, messaging, dynamic tasks, gate lanes,
  mutation checks, sidecars and heuristic guards. Keep their tests, existing
  defaults and public interfaces. Revisit only with a concrete user case or
  a comparison that isolates the feature.
- Preserve the benchmark archive and regression fixtures. Update active
  benchmark drivers to skip retired configurations explicitly and identify
  the compatible revision for historical reproductions.

## Delivery and acceptance

**First PR, no removals.** Group help using the existing command table.
Keep every flag in per-command help. Add a short task selection guide and
tests in `crates/swarm-cli/tests/help.rs`. Record a baseline with the
scripted local exercise, a mixed passing/failing train, mapped salvage,
final acceptance failure and resume. Save representative old manifests
with temporary paths and credentials removed.

**Compatibility release.** Land the consolidations independently. Warn on
explicit use of each retirement while preserving behavior and machine-readable
output. Inventory CLI, TOML, policy JSON, MCP, Rust exports, manifests and
active benchmark callers. Publish migration examples in the repository docs.
Keep all 25 commands, 64 run flags and 23 MCP tools working during this stage.

**Breaking release.** Apply the six removals in order. Reject retired active
settings before dispatch and name the exact input and migration. Accept
historical disabled values. Keep old reports inspectable. Resume ordinary
old runs, and refuse to reinterpret a run that needs a removed mode. Name
the compatible release for completing it. Check the MCP handler as well as
its schema. Preserve the 23 tools, with the retired input removed.
Target **24 commands, eight in the first group, and 58 run flags**.

**For each PR** run `sh scripts/verify.sh` with an isolated temporary
`SWARM_HOME`, one suite at a time. Record which tests were replaced and why.
Update the README, status, changelog, relevant guides and plugin documentation
for behavior changes. Sync plugin skills with `sh scripts/sync-plugin-skills.sh`.
Require the same accepted files, rejected tasks, final verdict and recovery
outcome on retained workflows. Block the affected cut if a retained workflow
regresses. Keep unrelated changes independently releasable.

**After simplification** compare the result with scripted worktrees on two
unfamiliar repositories using the same model, retry budget, task descriptions
and withheld tests. Count setup and review minutes, total elapsed time,
independently correct fixes, regressions and usage per correct fix. Use those
results to decide which frozen features warrant more work.

## Implementation record

The original ancestry and test counts below describe the December 21
builds. The [corrected candidates](../release.md) carry matching safety
changes on separate branches. Recheck each candidate independently.

The local 0.3.0 compatibility revision `7349269` keeps 25 commands, 64 run
flags and 23 MCP tools. It warns about the retired modes. The 0.4.0-dev
branch implements the six cuts and the shared code paths. It has 24 commands,
eight in the first group, 58 run flags and 23 MCP tools. The two stages are
available separately. The compatibility revision is an ancestor of the
development build, so both stages can be applied by fast-forward. Neither
has been published. Ship the warning stage
before distributing the breaking version.

Both stages passed `sh scripts/verify.sh` on macOS arm64. Comparing Rust
test names across the two builds finds 1,418 shared names, 60 names present
only in the compatibility build and 25 only in the development build. These
counts include moves and renames. Some existing tests gained assertions.

| Earlier test group | Names removed or moved | Coverage in the new build |
| --- | ---: | --- |
| Network daemon | 16 | Remove HTTP, leasing and remote submission tests with the server. Check the CLI migration error. |
| Collective and experimental goals | 13 | Test policy validation and refusal before dispatch. Keep mapped repairs, salvage, replay and challenge response parsing. |
| Batch and its interactions | 18 | Remove batch order and splitting assertions. Check train membership, rejection isolation, protected tests, coverage and submission errors. |
| Module routing | 6 | Test CLI, TOML and MCP migration. Keep the gate lane tests and replay the 16-worker case without routing. |
| Automatic rescue | 6 | Test worker limits, operator rescue, rescue packets, cancellation and a single winner. |
| Standalone notes | 1 | Move the memory and delivery test to the real CLI so its messaging subprocess runs the intended binary. Test CLI and TOML migration. |

Other additions check slot output, syntax filters and historical run flags.
Existing reporting tests compare failed, partial, merged and rolled-back
runs across clients. PR Markdown omits local commands that contain paths.
The offline Python suite adds five checks for historical benchmark drivers.

The original [local exercise](../../scripts/try-local.sh) produced the same changes
and task outcomes on the original build, the simplified build and a run
started on 0.3.0 and resumed on 0.4.0-dev. The first attempt accepted
`intro`, rejected `guide` and blocked `index`. Resume accepted the last
two. All three branches had the same stable patch ID. Each passed the two
available acceptance checks and kept the goal `unverified` because the
index had no acceptance check and there was no independent final check.

The revised exercise gives the index its own acceptance check and saves
an independent combined check for resume. Its patch ID stayed the same.
The normal retry verified all four outcomes. In a control run the retry
wrote a nonempty guide with the wrong content. All three task checks
passed, but the final check failed and the verdict was `failed`. Both
branches stayed local and separate from the checkout.

The [comparison and scale replay](../../bench/results/2026-12-21/local-comparison/README.md)
support retaining ordinary scheduling for the tested cases. Keep the
experimental features frozen. The two small repair jobs showed equal
correctness and lower elapsed time for the script.
