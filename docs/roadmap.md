# Swarmspace roadmap

**Help developers who already run coding agents in parallel spend less
time checking and integrating their work.** Give each worker a private
checkout, test changes together, and leave a local branch with a clear
record of what passed, what failed, and what can be retried.

Start with backlogs that have independent edits and executable acceptance
checks. Keep recommending solo work for small, one-off changes. Treat twice
solo throughput at lower cost as a research target.

## Local delivery status

| Milestone | Evidence and remaining decision |
| --- | --- |
| M0 | Verified the retained work at `65a7846`. The [experiment](../bench/results/2026-12-22/worker-sessions/README.md) is parked at `ea8392f`. |
| M1 | Passed local macOS and Linux checks on both lines. See [verification results](status.md#full-local-verification). Hosted CI for the corrected candidates remains pending. |
| M2A | Rehearsed the [local installations and upgrade](release.md#local-installation-rehearsal) for the trees now at `70c0ee7` and `49ced48`. Remote rehearsals, publication and the stable formula remain on hold. |
| M2B | Completed the [60-repair rehearsal](../bench/campaign/README.md#maintenance-and-retry-rehearsals) and a [five-effort Luna pilot](../bench/results/2026-12-23/luna-pilot/README.md). The larger cross-platform study remains open. Exclude the four pilot issues from the held-out workload. |
| M3 | The [trial protocol and observation sheet](field-trial.md) are ready. No developer time savings can be estimated without paired observations. |
| M4 | Corrected stale references and plugin instructions. Verification now checks local links, CLI flag coverage and MCP argument tables. Larger investments depend on actual trial outcomes. |

## What the local checks establish

The [macOS pilot](../bench/results/2026-12-23/luna-pilot/README.md) used
40 Luna sessions across low, medium, high, xhigh and max. Every workflow
verified all four seeded repairs at every effort. Each combination ran
once. Swarmspace grouped both issues in each project into a single worker,
so concurrent queue performance remains unmeasured in this pilot.

- **Scripted parallel work.** Swarmspace used 51% fewer estimated credits
  per verified fix than the two-worker script. Its throughput was 8.6%
  lower overall. Swarmspace finished first on PyDash and last on Underscore.
- **Solo work.** Swarmspace used 4.2% fewer estimated credits per verified
  fix and completed 5.0% fewer fixes per minute than solo. It missed the
  2× target. Start with solo Luna low for similarly small repairs.
- **Final verification.** The candidate stopped all seven planted
  regressions, including four where a later edit broke earlier work.
  It merged all three compatible controls. This establishes coverage of
  the scripted cases. The frequency on real backlogs remains unknown.
- **Developer time.** No paired observations are available. Keep
  review time, willingness to reuse the tool and break-even rates
  unreported until the [field trial](field-trial.md) has evidence.

## Order of work

| Milestone | Start when | Decision or deliverable |
| --- | --- | --- |
| M0 · Stabilize the campaign branch | Complete | A reproducible build with fresh workers and explicit concurrency |
| M1 · Fix release blockers | Local checks passed | Corrected compatibility candidate and matching fixes for 0.4.0 |
| M2A · Ship the releases | M1 for 0.3.0, M0 and M1 for 0.4.0 | Publish 0.3.0 before 0.4.0, with owner approval for each |
| M2B · Compare three workflows | M0 supplies a stable build | Measure what the queue adds over a parallel script and over solo work |
| M3 · Measure developer time | M2B establishes a repeatable protocol | Identify which backlogs justify using Swarmspace |
| M4 · Choose the next investments | After 0.4.0 and the field trials | Prioritize improvements tied to observed problems |

Release preparation and validation can proceed independently. The 0.3.0
line can ship while campaign work continues. Run one test suite or timed
campaign at a time on each host.

## Earlier evidence through December 22, 2026

The [five-project comparison](../bench/results/2026-12-21/campaign-adaptive/README.md)
repeated 20 historical Python issues three times with the same model and
effort. Human review time was unmeasured.

| Workflow | Verified attempts | Elapsed | Verified fixes/min | Estimated USD/verified fix |
| --- | ---: | ---: | ---: | ---: |
| Solo Codex | 60/60 | 572.42 s | 6.29 | 0.003641 |
| Parallel script | 57/60 | 545.78 s | 6.27 | 0.008297 |
| Swarmspace | 60/60 | 465.49 s | 7.73 | 0.004461 |

Against the script, Swarmspace delivered **23.4% higher verified throughput
at 46.2% lower estimated model cost per verified fix**. The script missed
the same Marshmallow requirement three times. Against solo, Swarmspace
delivered 1.23× throughput at 22.5% higher unit cost. In the ten project
rounds without sandbox denials, the throughput ratio fell to 1.07×.
Replicate the comparison before generalizing either result.

Two narrower results explain why the queue is worth testing further.

- [Final-commit checks](../bench/results/2026-12-14/planted-regressions/README.md)
  stopped all seven planted regressions and accepted all three compatible
  controls. Checking only at landing missed all four cases where a later
  edit broke an earlier fix. The fixture establishes that the check works.
  How often developers encounter this failure remains open.
- In a [scripted slow-gate benchmark](../bench/results/2026-12-10/heavy-gate/summary.md),
  warm parallel checks on affected modules took 24.83 seconds against
  71.66 seconds for cold serial checks. A cached repeat took 13.64 seconds.
  These timings cover a workload with artificial test delays.

See [project status](status.md) for the wider evidence and its limits.

## M0 · Stabilize the campaign branch

Split `codex/real-world-campaign` into independently reviewable changes.

1. Keep the shared source index and bounded excerpts. Keep weighted grouping
   and prerequisite pairing behind `swarm plan --group-checked`. Test that
   grouping preserves every acceptance command and dependency, including
   forks and joins. Ordinary runs and resumes keep their task boundaries.
2. Use fresh workers and explicit `--jobs` for 0.4.0. Park `--worker-sessions`
   with its explicit `-C <tree>` checkout fix and tests on an experiment
   branch. Drop `--dynamic-jobs` from the release. Keep both flags out of
   the shipping CLI, MCP schema and plugin instructions.
3. Preserve the campaign drivers, sanitized results, build revisions and
   reproduction steps. Separate experiments requiring the parked build
   from those supported by the release. Align the README, changelog,
   guides and plugins with the retained commands.

With [both flags enabled](../bench/results/2026-12-22/worker-sessions/README.md),
the queue took 391.53 seconds against 355.86 for the previous queue.
Both verified 144/144 attempts. A separate [checkout follow-up](../bench/results/2026-12-22/hybrid-complex/README.md)
recorded zero sandbox denials on resume but lacked a matched control.
Neither comparison isolates the effect of one flag.

**Exit when** the release changes are committed separately, the working
tree is clean and [full verification](../scripts/verify.sh) passes. Run
`sh scripts/verify.sh` with its temporary `SWARM_HOME` and record the
revision and separate Rust and Python totals in [status](status.md).

## M1 · Fix release blockers on both lines

The original compatibility candidate `7349269` contains the same sandbox
selection and unbounded MCP input read as the development line. Backport
the relevant fixes to the warning-only line, retain them on 0.4.0 and
record the replacement candidate commit in the [release checklist](release.md).
Keep the breaking removals out of 0.3.0.

- **Worker and gate isolation.** On macOS, prevent the Codex executable
  name alone from bypassing Seatbelt when runner arguments disable
  isolation. Make automatic fallback visible on stderr and set
  `SWARM_SANDBOX=none` when no sandbox applies. Keep required mode strict.
  On Linux, mask credential paths by default under bubblewrap. Test both
  workers and gates against temporary credential fixtures and verify that
  checkout writes and required build paths still work on real backends.
  Document remaining limits in [SECURITY.md](../SECURITY.md).
- **MCP input.** Bound memory while reading each newline-delimited request.
  Test the limit, an oversized unterminated frame and recovery on the next
  valid request. Return JSON-RPC `-32600` for an oversized request.
- **Safety and upgrade instructions.** Replace the Antigravity auto-merge prompt
  with a review-branch example. Require an independent `--final-check` in
  automatic merge examples. Verify installation, retry and migration
  instructions against the corresponding candidate.

**Exit when** the corrected commits pass the relevant regression tests and
[pinned macOS and Linux CI](../.github/workflows/ci.yml). Record which
sandbox backends ran. A fallback run cannot demonstrate backend isolation.

## M2A · Release 0.3.0, then 0.4.0

Follow the [compatibility contract](design/0003-simplification.md) and
[migration guide](migration.md). Rehearse each release with `publish=false`
on the exact commit that passed CI. Run the [local exercise](../scripts/try-local.sh)
and review release notes, source history, author and committer emails,
benchmark artifacts and logs. A version tag triggers publication. Obtain
owner approval before tagging and separate approval for any visibility change.

1. **0.3.0** must warn on explicit use of retired settings while preserving
   behavior and machine-readable output. Publish the corrected candidate.
   Check the downloadable archives, checksums, installer and Homebrew
   formula against the published version before proceeding.
2. **0.4.0** includes the retained M0 work and the same safety fixes.
   Verify that historical reports open, ordinary 0.3.0 runs resume and
   active retired settings fail before dispatch with migration guidance.
   Align the Antigravity app version with the workspace. Repeat the
   publication and installation checks.

**Exit when** users can install the published version, reproduce the first
run and retry, and follow the documented upgrade path.

## M2B · Test the value of the queue

### Make public failures actionable

In the [upstream study](../bench/results/2026-12-22/upstream-batching/README.md),
the Luna high queue verified 53/72 repair attempts. Two NetworkX submissions
lost 16 repairs to the final suite after the retry window closed. Public
checks triggered zero retries. One diagnostic replay exposed the empty-graph
requirement and recovered 8/8. Even perfect completion at the original
elapsed time would yield 7.40 repairs/minute against solo Terra medium's
8.24. Better acceptance alone cannot close that gap.

Run relevant public upstream tests inside the retry window for all three
workflows. Return bounded assertion details to the worker. Replay the
known failure to confirm that a retry can recover it. Keep withheld cases
and independent checks outside prompts and retries. Keep the final suite
on the combined commit. Exclude the diagnostic cases from the fresh study.

### Run one matched comparison

Use the [campaign protocol](../bench/campaign/README.md) with three workflows.

| Workflow | How it handles the same backlog |
| --- | --- |
| Solo Codex | One session gets the full backlog in dependency order. |
| Parallel script | Fresh workers run independent tasks in waves. The script checks scope, integrates changes and rolls back failed submissions. |
| Swarmspace | Group tasks with `swarm plan --group-checked`. Run fresh workers with the same slot limit as the script and integrate on a local review branch. |

- Select at least 60 distinct, held-out maintenance issues across unfamiliar
  repositories. Include Python and at least one of Rust or JavaScript.
  Choose multi-file backlogs with both independent and dependent tasks.
  Freeze the tasks, scoring rules, budgets and exclusions before the first
  live call.
- Match model, effort, per-issue instructions, permissions, public checks,
  retry opportunities and final grading. Rotate all three workflows through
  each position over three rounds. Run them sequentially on each host.
  Report macOS and Linux results separately, including sandbox denials.
- Count a fix only if it passes public, withheld and independent checks on
  the final commit and the submission passes scope and suite checks. Include
  setup, planning, calls, failed attempts, integration, retries and grading
  in elapsed time. Use one recorded rate table and distinguish estimates
  from billed usage. Record active review time separately in `review.csv`.
  Leave missing measurements blank.
- Report per-repository results and pooled totals, variation across rounds,
  distinct defects, escaped regressions and false stops. Use total verified
  fixes divided by total minutes for throughput. Include every call in cost
  per verified fix. Report zero completions explicitly.

**Exit with a separate finding for each question.** Report mixed results
as inconclusive and identify which workloads drove the differences.

| Question | Evidence needed for a positive claim |
| --- | --- |
| Does the queue improve on scripted parallel execution? | Repeatably higher verified throughput and lower unit cost at equal or better completion, with no increase in escaped regressions. |
| Does it meet the solo research target? | At least 2× solo verified throughput at lower cost per verified fix on matched models, with no loss of quality. |
| Does final verification prevent integration failures? | Reproducible cases where earlier checks passed, a later change broke the result and final replay caught it. Count compatible changes blocked in error too. |

Keep claims specific to the workloads that pass. Test source excerpts,
pairing and model-tier escalation separately, changing one factor at a
time. Savings from switching models belong in the model comparison.

## M3 · Measure developer time on real backlogs

Start with developers who already coordinate parallel agents. Compare
their usual workflow with Swarmspace on comparable, previously unseen
backlogs. Alternate which workflow each developer uses first.

1. Time active setup, writing checks, supervision, interventions, conflict
   resolution, review and rework. Record one-time onboarding separately.
   Keep waiting time and model usage separate from hands-on minutes.
2. Review anonymized diffs with the same checklist for correctness, scope,
   maintainability and regressions. Track rejected changes and fixes needed
   after review. Ask which workflow the developer would use again and why.
3. Compare active minutes per backlog and per verified fix alongside
   completion, escaped regressions, elapsed time and model cost. Report
   individual results so a single large backlog cannot hide extra work
   for other developers.

**Exit with a usage recommendation.** Recommend Swarmspace where developers
repeatedly save hands-on time at comparable quality. If model spending
increases, divide the extra cost by active hours saved on the same work
to show the break-even hourly rate. If the advantage holds only for slow
checks or interacting edits, narrow the recommendation to those cases.
If it disappears, address the largest observed source of manual work
before expanding the feature set.

## M4 · Invest where the trials show a need

Track small corrections such as the browser Resume instructions, stale
links and plugin option lists separately from release blockers.

| Observed problem | Next investment |
| --- | --- |
| Users struggle to start or connect a host | Improve `swarm init`, plugin launchers and installation diagnostics. Add distribution targets where demand is documented. |
| Documentation repeatedly diverges from behavior | Check local links and generate or validate CLI and MCP reference tables from their definitions. |
| Reviewers repeatedly catch missed requirements or conflicts | Test stronger acceptance examples or finer conflict detection against those failures. |
| Repeated changes to the same code cause defects | Strengthen checkout types, consolidate Unix helpers or split the affected module. Use maintenance outcomes to judge the change. |

Keep speculative scheduler work, new MCP options and broad crate splits
on hold. Reopen a parked experiment only with a reproducible problem and
a matched baseline. Fix newly discovered safety or correctness issues as
they arise.
