# Swarmspace status

Updated 2026-12-23. The immediate priority is using Swarmspace for everyday
work on one machine. Use solo Codex for small 1–2 file requests. Use
Swarmspace with check-driven backlog scheduling (`paths`, `suite`,
`repair_paths`, `--jobs 3..5`) when you have a multi-issue backlog with
independent files and executable acceptance checks.

## Experimental issue reproduction

The [first historical trial](../bench/results/2026-12-23/reproducer/README.md)
generated correct reproducers for 19/21 distinct upstream defects. All 19
failed with passing controls on the buggy parent and passed unchanged on
the withheld upstream fix, twice each. One Python case was missed and one
Rust test imported a private module and failed compilation. Two already-fixed
controls were declined and one ambiguous request was escalated. The sample
is curated, mostly Python and dependency-free. Model cost and developer
time savings were not measured. Full local prototype verification passed
1,466 Rust tests and 277 offline Python tests with no failures or skips on
macOS arm64. After adding the remaining repair, adapter, ledger, and backlog
phases, `sh scripts/verify.sh` passed 1,490 Rust tests and 277 offline Python
tests with no failures, ignores, or skips on macOS arm64. Linux runtime
validation remains open.

`swarm fix` now connects all four experimental phases: `--audit` investigates
one issue from committed Python/Rust excerpts (including Rust `src/lib.rs`
public exports) with independent expectation review, uncertainty
classification, and repeated native sandbox checks; `--replay` grades frozen
reproducers on another `HEAD`; `--repair` re-verifies an approved reproducer
and dispatches bounded repairs via `swarm improve` on a local review branch;
and `--issues` loads a local JSON/Markdown issue backlog, detects duplicates
and shared-file dependencies, prioritizes via the persistent finding ledger
under `$SWARM_HOME/ledgers/` (never excluding previously investigated areas),
optionally repairs actionable issues together on one review branch, and prints
a review report. Repository adapters detect Python and Rust capabilities and
defer JavaScript. See the [audit guide](reproducer.md) and
[historical protocol](../bench/reproduce/README.md).

## Local workflow changes

In the [reference rehearsal](../bench/results/2026-12-23/roadmap-replay/README.md),
solo, scripted parallel and Swarmspace each verified 60/60 seeded repairs
across PyDash and Underscore. A separate NetworkX case confirmed that a
public upstream failure reaches the retry before final grading.

In the [live Luna pilot](../bench/results/2026-12-23/luna-pilot/README.md)
all five effort levels solved the same four repairs in each workflow.
The script verified 4.96 fixes per minute, solo 4.77 and Swarmspace 4.53.
Swarmspace grouped each pair of repairs into one session. The pilot used
40 sessions on macOS and estimated 2.0039 credits across all workflows.
This leaves repeatability, parallel queue throughput and
[developer time](field-trial.md) open.

The MCP server caps requests at 1 MiB before LF. Native sandboxing masks
selected credential paths on both platforms. Automatic fallback warns on
stderr. See [security limits](../SECURITY.md) before choosing a runner.

The opt-in `swarm plan --group-checked` planner groups same-file requests
and pairs a prerequisite with its only consumer when the consumer has no
other prerequisite group. Each pair covers two complete file groups and
at most eight estimated units. The planner retains edges at forks and joins,
skips split files and balances independent work separately.
The campaign driver splits unresolved work on retry. Ordinary runs and
resume keep their existing task boundaries. `swarm verify --independent`
tests each separately supplied check on both sides of a revision range.
The [campaign](../bench/campaign/README.md) now gives every worker the
same local helper and instructions and measures verified fixes per minute
and estimated model cost per verified fix.

Across [27 live trials in NetworkX, Werkzeug and Jinja](../bench/results/2026-12-22/upstream-batching/README.md),
the planner paired eight repairs into four tasks per repository. The Luna
high queue verified 53/72 at 5.45 repairs per minute. Solo Terra medium
verified 72/72 at 8.24, and solo Luna high verified 39/72 at 3.97.
The queue cost 59% less per verified repair than Terra and 57% more
than Luna. No project round reached twice either baseline's throughput
at lower cost. These are 24 distinct function restorations repeated
three times. Public checks triggered no Terra high retries. The final
upstream tests caught regressions after the retry window closed.

The parked experiment at `ea8392f` enabled session reuse and dynamic
concurrency. In the
[three-round Terra comparison](../bench/results/2026-12-22/worker-sessions/README.md),
all three workflows verified 144/144 features on two synthetic backlogs.
Enabling both flags gave 1.18× solo throughput at 2.65× estimated model
cost per feature under the repository's token prices. The prior queue
reached 1.30×. All 18 resumes succeeded, but workers encountered 13
sandbox denials. The timed build predates explicit checkout selection
on resume. The release uses fresh workers and explicit `--jobs`.

On [Booking and Orders](../bench/results/2026-12-22/hybrid-complex/README.md),
a two-round follow-up paired dependent files in each Luna high task and
verified 96/96 features. It reached 1.45× solo Terra medium throughput
at 77% lower estimated cost per feature. Against solo Luna high, throughput
was 1.49× and cost was 89% higher. The four-lane campaign grader matched
every serial recheck on the 16 original trials. None of the public checks
triggered a Terra high retry. These are 48 distinct synthetic features.

In [48 live trials with the expanded checks](../bench/results/2026-12-22/effort-matrix/README.md),
the queue delivered 1.15–1.18× matched solo throughput at 76–99% more
estimated Codex credits per verified fix. Compared with solo Terra medium,
the Luna high queue cost 67% less per fix and delivered 9.5% fewer fixes
per minute. No public check triggered a retry. A separate simulated loss
of one Luna submission triggered three Terra high retries and recovered
the full Toolz reference tree.

On [eight Toolz and twelve Funcy fixes](../bench/results/2026-12-22/context-batching/README.md)
over three live rounds, shared context and adaptive batching reduced calls
from 24 to 15 and elapsed time from 206.35 to 165.45 seconds. Solo took
184.52 seconds in six calls. All three passed the initial checks. At
1.12× solo throughput and 76.6% higher estimated cost per fix, both
performance targets remain open. Additional iterable checks caught two
misses for the new queue, three for solo and one for the previous queue.
These are repeated, seeded Python regressions.

In the [grouped live comparison](../bench/results/2026-12-21/campaign-adaptive/README.md),
Swarmspace verified 60/60 at 7.73 fixes per minute versus solo's 60/60
at 6.29 and the script's 57/60 at 6.27. Swarmspace used 30 calls versus
15 for solo and 60 for the script. Estimated model cost per verified fix
was 22.5% higher than solo. Every worker ran local acceptance. In the ten
project rounds with no sandbox denials, throughput was 1.07× solo.
The target of twice solo throughput at lower cost remains open.

Workers can now run the acceptance helper in a checkout-only sandbox
with access to its runtime. The queue verifies the submission separately.
Checked workers share a bounded index of tracked symbols for the current
base. Up to 8 KiB of source context comes from each worker's own checkout.
On resume, agents get a failure category and recognized scalar assertion
values without copying arbitrary log text into their prompt.

The 0.4.0-dev CLI leads with eight everyday commands. The [migration
guide](migration.md) lists removed modes and how to finish older runs.
The [implementation record](design/0003-simplification.md#implementation-record)
tracks test changes and the cross-version resume check.

In a [two-project comparison](../bench/results/2026-12-21/local-comparison/README.md)
both approaches fixed four seeded defects with matching patches. The script
took 28.19 seconds in total and Swarmspace took 34.90 seconds. These tasks
used separate files and needed no retries. The 16-worker replay landed all
16 changes with and without module routing. Older results below describe
the revision used by each study.

The [five-project rehearsal](../bench/results/2026-12-21/campaign/README.md)
used 20 historical fixes with overlapping edits, dependencies and a forced
retry. Solo, scripted parallel and Swarmspace each reproduced the five
reference Git trees and passed the independent checks.

In [three live rounds](../bench/results/2026-12-21/campaign-live/README.md)
on those same 20 issues, solo Codex passed 60/60 in 527.50 seconds, the
parallel script 56/60 in 516.35 seconds and Swarmspace 58/60 in 672.75
seconds. Solo had the lowest estimated cost per correct fix. Both queue
misses were on the same Windows path case. The Codex sandbox blocked
worker attempts to run the local acceptance script in all 62 queue calls.
The coordinator still ran every check. These timings include the blocked
attempts. Human review time remains unmeasured.

In the [rerun with local acceptance](../bench/results/2026-12-21/campaign-recheck/README.md),
Swarmspace passed 59/60 in 519.29 seconds. All 60 workers ran acceptance
successfully, including four that corrected an initial failure locally.
Solo passed 60/60 in 800.23 seconds and the script 58/60 in 841.97 seconds.
Solo remained cheapest. A shared prompt change coincided with more ad hoc
checks and sandbox denials for both baselines. The same report covers an
offline replay that grouped 20 issues into 13 tasks and reproduced all five
reference trees. Its timings exclude model work.

## Release preparation

The corrected local candidates are `70c0ee7` for 0.3.0 and `49ced48`
for 0.4.0. Each needs its own CI and hosted packaging rehearsal before
publication. An earlier private CI run on the rewritten branch
covered the prior 0.3.0 candidate at `a73f7bf`.

The original private 0.3.0 candidate
at `7349269` passed all four CI jobs in pre-publication history.
The pinned macOS and Ubuntu jobs passed 1,478 and 1,465 Rust tests respectively
and 211 offline Python tests each. Its packaging rehearsal
installed all three archives and rejected incorrect checksums. The downloaded
Apple Silicon binary completed a two-task retry. The preview formula's source
matched the candidate tree. Publication and the stable formula update were skipped.

The 0.4.0-dev checkout targets a single machine. [CI](https://github.com/derens99/swarmspace/actions/workflows/ci.yml)
runs the full verification script on macOS and Linux. The separate stable
Rust job is advisory. The [release checklist](release.md) explains how to
test the packages without publishing them. See the latest workflow results
for the outcome on a specific commit.

## Full local verification

Both local candidates passed `sh scripts/verify.sh` on Apple Silicon and in
a Debian arm64 container with unprivileged namespaces enabled. These runs
used Rust 1.87.0, Seatbelt on macOS and bubblewrap on Linux. Each platform
ran the worker and gate credential fixtures, oversized MCP request tests
and the compatibility tests for its release line.

| Build before history cleanup | macOS Rust | macOS Python | Linux Rust | Linux Python |
| --- | ---: | ---: | ---: | ---: |
| 0.3.0 `f3afc1b86ebd` | 1,481 | 211 | 1,468 | 210 + 1 skipped |
| 0.4.0 `8dde13413611` | 1,459 | 268 | 1,446 | 268 |

Counts are passes. No Rust tests were ignored. The one Linux skip required
Node.js. After installing Node 18, all seven tests in that module passed
on 0.3.0. Both Linux builds also passed a live overlay create, modify,
inspect and destroy check in a private mount namespace. Hosted CI remains
pending. See the [local installation rehearsal](release.md#local-installation-rehearsal)
for the archive and migration checks.

At `01e3a46`, `sh scripts/verify.sh` passed 1,456 Rust and 261 offline
Python tests on macOS arm64 with no skips or ignores. This verified the
fresh-worker build before the native isolation and MCP changes.

With session reuse and dynamic concurrency, `sh scripts/verify.sh`
passed 1,461 Rust tests and 254 offline Python tests on macOS arm64.
A direct two-task Codex run confirmed the resumed thread moved to the
new checkout and per-turn usage reconciled with its thread total.

With shared context and adaptive batching, `sh scripts/verify.sh` passed
1,452 Rust tests and 238 offline Python tests on macOS arm64. Formatting,
Clippy and plugin consistency passed. The [post-run audit](../bench/campaign/scale_audit.py)
also ran 135 additional tests on each Funcy candidate and the reference.
After promoting both probes to independent checks, all 23 campaign tests
passed and all three Funcy replay arms recovered the reference tree.

Earlier on December 22, `sh scripts/verify.sh` passed 1,447 Rust tests and 234
offline Python tests on macOS arm64, with no skips or ignores. The 18
campaign tests cover task selection, grouping, qualification, matched
worker requests, macOS isolation, retry diagnostics, independent evidence,
grading, cost accounting and incomplete reports. The saved grouped
comparison reproduces the report from the private trial directory.

On December 21, the compatibility build passed 1,478 Rust tests and
211 offline Python tests. The simplified build passed 1,443 Rust tests
and 216 offline Python tests. Both ran on macOS arm64 with isolated
state, plugin consistency checks, formatting and Clippy. The two latest
tests load the archived run manifests and check recovery guidance when
saved settings are retired or malformed.

In the [local exercise](../scripts/try-local.sh), retrying just the two
unfinished tasks verified four outcomes on the combined branch. A control
run with incorrect guide content passed all three task checks and failed
the independent final check. Neither run merged into the original branch.

On December 20, three consecutive warm runs of `sh scripts/verify.sh` on
macOS arm64 finished in **141.33, 139.79 and 139.00 seconds**. The median
was 10.21 seconds below the 150-second target. Each run checked plugin
consistency, formatting and Clippy, and passed 201 offline Python tests
and 1,475 Rust tests with no skips, ignores or failures.

Comparing the Rust test names within each binary against the baseline at
`5193426` found all 1,471 original tests. A repair timeout now runs
independently. Three new tests cover Python line tracing, detached gate
checkouts and submission transfers. The Python suites were unchanged.

The baseline took 203.22 seconds with Git 2.53.0 and some recompilation.
The [updated script](standalone-guide.md#develop) used Apple Git 2.54.0
and 14 test threads on the same 10-core Mac with Rust 1.87. Two runs
that included incremental compilation took 151.39 and 157.71 seconds.
The target was met with an up-to-date build. These measurements do not
establish a cold-build time or a Linux result.

After the discovery recovery and Terra pricing changes, full verification
took 160.43 seconds with recompilation and **139.35 seconds warm**. Both
runs passed 1,476 Rust tests and 203 offline Python tests. All 1,475 Rust
tests from the previous measurement were present.

With investigation and ranking checkpoints, verification took 154.90
seconds with recompilation and **144.44 seconds warm**. Both runs kept all
1,476 Rust tests and passed 211 offline Python tests with no skips.

## Repository discovery

The [follow-up campaign](../bench/results/2026-12-20/repository-discovery-reliability/README.md)
completed 24 of 24 cycles in 102 minutes 18 seconds without intervention.
All cycles advanced repairs on a private review branch. One malformed report
was rejected and one screen result was quarantined without blocking the other
reports. The tracker estimated $11.61 for investigators, triage and repairs.
Full verification passed at the private tip with 1,470 Rust tests and 201
offline Python tests. Two separate final replays passed all 66 selected
examples and their controls. A [source review](../bench/results/2026-12-20/repository-discovery-reliability/review.md)
accepted the 66 repairs after correcting repeated parked-attempt accounting.
The reviewed result is integrated into `main`.

The driver now saves a frozen shell copy and can resume at the first incomplete
cycle. Missing source paths and invalid screen reports are isolated per finding.
A blocked cycle no longer ends the remaining rotation. Offline tests kill
the driver with a simulated stage running and exercise recovery after an
archive rename.

New campaigns [checkpoint investigation and ranking](repository-discovery.md#recover-an-interrupted-run).
The driver reuses their Git commits and repeats report validation and
screening. A crash before the checkpoint or during repair can still repeat
paid work. In a two-worker Terra 6.1 trial at `xhigh`, the tracker estimated
$0.0615 for the driver and test drafts. The first combined check failed
because the sandbox denied access to `ps`. After the coordinator revised
the fixture to use an inherited pipe and explicit stage signals, all ten
offline recovery tests passed with sandboxing required.

Two `gpt-6.1-terra` workers at `xhigh` drafted the driver and tests. The
test submission hit a sandbox restriction on uv's cache. The coordinator
revised both drafts and verified them locally. The original tracker missed
the model during budget checks and used generic Codex rates at completion.
Replaying both usage records offline with the corrected tracker estimated
$0.0742 in worker costs. The first record alone passed a $0.04 cap and
tripped a $0.02 cap. This trial did not measure provider charges or compare
work quality across models.

The [December 20 campaign](../bench/results/2026-12-20/repository-discovery/README.md)
covered all 24 areas twice. It stopped at the third blocked cycle after
17 of 24 planned cycles, 65 minutes 57 seconds and an estimated $7.22 in
tracked worker costs. Fourteen cycles advanced 38 repairs in a private
mirror. Review recovered the other 13 reports, including four repeats.
The blocks involved conflict markers in test fixtures and malformed JSON.
The [repository guide](repository-discovery.md) describes the sandbox,
the local review branch and the limits of this evidence.

Independent replay confirmed 47 distinct reported cases. One control
depended on a fix from an earlier cycle. After review, all 51 campaign
examples, three pilot examples and their controls passed twice at
`eda729b`. See the [per-case replay](../bench/results/2026-12-20/repository-discovery/replay.tsv).

Full verification passed on macOS arm64 at `eda729b` in 198 seconds,
48 seconds over the local target. Plugin checks, formatting, Clippy,
1,406 Rust tests and 201 offline Python tests passed with no skips or
ignores. Separate Python doctests passed 35 examples. The full suite
caught a benchmark reporting regression missed by the campaign gates.
The corrected renderer reports missing scores as unavailable.

## Autonomous CLI discovery

Two [live campaigns](experiments/2026-12-19.md#live-discovery-without-operator-written-cases)
generated 12 reports from three areas of the CLI. Investigators wrote
the expectations and controls. Reviewers accepted ten reports. Swarmspace
fixed all ten in two rounds per campaign. One reviewer declined a claim
about duplicate switches that the next reviewer accepted with more evidence.

The [discovery script](discovery.md) ran the second campaign from start to
finish without operator intervention. It works within a limited set of
read-only CLI commands and repair paths. Integration still requires a
reviewed diff and full tests. These results do not measure missed bugs,
general repository coverage or unattended release readiness.

On macOS arm64, `sh scripts/verify.sh` passed 1,356 Rust tests and 201
offline Python tests with no failures, skips or ignored tests. Formatting,
Clippy and plugin checks passed. This run includes the archived discovery
examples from both campaigns.

## Astra Low context experiment

On the [20-issue Boltons backlog](../bench/results/2026-12-19/astra-context/README.md),
five workers using assigned excerpts and a request to batch edits averaged
23.96 seconds and solved 17 issues twice. Standard prompts averaged 35.04
seconds and solved 18 and 17 issues. The experiment uses a manually selected
symbol list for this revision and leaves normal worker prompts unchanged.

## Counterexample-guided repairs

In the [20-task Luna comparison](../bench/results/2026-12-18/luna-challenge20/README.md),
challenge solved 16 tasks and four-call self-review solved 15. Both passed
37 of 45 withheld cases and accepted 15 independently correct fixes.
Challenge accepted one incomplete patch and ordinary review accepted four.
Challenge finished 36.6% sooner and used 9.2% fewer weighted tokens.
Two wins, one loss and 17 ties in one run give little evidence of a
general correctness advantage. The [three-task pilot](../bench/results/2026-12-18/luna-challenge/README.md)
used a subset of these issues.

## Helium self-hosting and worker comparison

The [local study and interactive results](../bench/results/2026-12-18/helium-autonomy/README.md)
cover seven model families and 29 effort combinations. Five workers each
handled four issues in two rounds per combination. Helium medium solved
19/20 twice. The same empty-table regression escaped both times. In a
separate unattended Faker run, Helium medium completed 8/9 issues and
Autopilot quarantined one failed group. These are small project samples.

[Luna Lab](../bench/protocols/README.md#luna-lab) rechecked two new Luna
Medium submissions with the existing suite and public examples. Repair
alone and peer review with mail both averaged 16/20, up from 11.5/20
before repair. The separate no-mail review control averaged 15.5/20.
Peer mail took longer and used more estimated token spend than repair
alone. These two paired observations do not establish a general effect.
On B01–B05, teams of five and ten concurrent Luna Medium agents each
solved 3/5. A separate five-agent team solved B03 on its third attempt
with peer review, prior feedback and stronger visible examples. This
[assisted result](../bench/results/2026-12-18/helium-autonomy/README.md#b03-only-five-concurrent-luna-medium-agents)
does not isolate the contribution of communication alone.
In a fresh B03 run with agent-written tests, three team repairs improved
the script count from 0/4 to 2/4. All four drafts missed the withheld
check. All four scripts also rejected the benchmark reference when
replayed after the run.

Five Helium medium workers delivered changes in two batches. Local review
refined the Git and Linux workspace changes and replaced timing assumptions
in three tests with explicit dependencies or signals. In 16 paired local
measurements the median detached checkout took 44.94 ms, down from 77.79 ms
at `99ca626`. The worker study used the earlier binary throughout.

On macOS arm64, `sh scripts/verify.sh` passed 1,322 Rust tests and 176
offline Python tests with no ignored or skipped tests, plus formatting,
Clippy and plugin checks. The run took 193.68 seconds with ten Rust test
threads while provider jobs were active, 43.68 seconds over the target.
On local Debian arm64, `cargo test --locked --all` passed 1,310 tests in
107.22 seconds with the Linux fixtures and no FUSE device. That run
preceded the final macOS test synchronization edits. The three sandbox
and sidecar tests also passed without the fixture mount. The Linux scale
test created 100 workspaces of 500 files each in 240.8 ms, with zero
exclusive upper-layer file bytes at creation. This excludes metadata.
All verification was local.

## Autonomous correctness on the local review branch

At `d998dbb`, the full verification script passed with no skips, ignores or
failures on both arm64 hosts. Both used Rust 1.87, an existing build tree,
temporary Swarm homes, plugin consistency checks, formatting and Clippy.

| Local environment | Rust | Offline Python | Wall time |
| --- | ---: | ---: | ---: |
| macOS, 12 test threads | 1,313 | 167 | 195.30 s |
| Debian 13 in Colima, 4 test threads | 1,301 | 167 | 109.79 s |

Linux met the 150-second target. macOS remained 45.30 seconds over it.
The environments differ in hardware access, enabled tests and build flags.
Linux used one Cargo build job and disabled debug information. These times
cannot isolate the effect of a single code change. The Linux run used
bubblewrap, FUSE and the [test fixture setup](standalone-guide.md#develop).
All three sandbox and sidecar tests also passed without the fixture mount.
No hosted run was requested or used.

Six Swarmspace workers delivered six accepted changes. The [provider
comparison and recovery study](../bench/results/2026-12-18/autonomous-correctness/README.md)
found 19/20 correct issues for Helium medium and 18/20 for Astra medium.
An unattended replay quarantined one bad group. A subsequent live challenge
recovered that issue and passed all 20 in a separate copy. The recovery
used targeted checks after grading. Longer independent runs on other
projects are still needed to estimate how reliably this generalizes.

## Earlier local consolidation checks

The December 18 macOS arm64 run of `sh scripts/verify.sh` at `6d60182`
passed 1,283 Rust tests and 167 offline Python tests with no failures,
skips or ignored tests. Formatting, Clippy and plugin consistency passed.
It took 215.39 seconds including compilation, above the 150-second target.
Two existing JSON tests gained a prefix. Both passed. After the Codex
self-host script switched to the CLI model default at `a4631a1`, all 15
script tests passed again along with formatting and Clippy. Clippy also
passed for x86-64 and arm64 Linux by cross-compilation. Runtime tests ran
on macOS only. The optional Go probe used a wrapper fixture because Go
was unavailable. Cargo and Python probes ran their native tools.

Two Swarmspace batches produced 20 submissions. Ten passed directly.
The remaining changes needed local integration, including separating
deliberately invalid assertion examples, fixing a test directory collision,
and combining overlapping affected-test edits. See the [crate map](crates.md)
for the new library boundaries and shared scanner limitations.

## Earlier local hardening checks

On December 18, the local P1 branch at `6be82d0` completed
`sh scripts/verify.sh` on macOS arm64 in 196.35 seconds with an existing
build directory. Plugin copies matched and formatting and Clippy passed.
The script ran 151 offline Python tests and 1,226 Rust tests with no
failures, skips or ignored tests. The previous P0 run had 1,158 Rust tests.
All prior Rust test names were present after removing group prefixes except
the semantic interaction loop, now five independent tests. Cargo launched
10 integration test binaries, down from 64.

This single run took about 43% less time than the review's 344-second
baseline. It remained 46 seconds above the 150-second target. Build cache
state and machine load were uncontrolled. No live benchmark or release was
part of this check. Clippy checked all targets for x86-64 and arm64 Linux
by cross-compilation. Runtime tests ran only on macOS.

Two local Swarmspace batches accepted 13 of 16 submissions directly.
The broker and MCP socket regressions passed after their fixtures used
sandbox-writable paths. The manifest task initially triggered assertion
protection on its sample of an invalid assertion. With the sample in a
separate diff fixture, a local replay passed identity protection and all
17 manifest tests, up from 12 on its base.

The shared test service records socket presence at shutdown and request counts in
`test-service.json`. Requests include rejected work. File traces are advisory.
macOS SIP can strip the interposer from shell commands, and detecting Linux
`strace` does not establish that a trace was captured. Interaction checks remain
experimental heuristics. Use independent checks for cross-module requirements.

The CI workflow targets Linux x86-64 and macOS arm64 (with an advisory
current-stable Rust job on Linux). Check GitHub Actions on the published
repository for live workflow results on a given commit.

## Self-improvement trials on December 19

[`swarm improve`](improvement.md) audits a supplied policy and works on a
local review branch. Two unattended Codex campaigns took five worker
submissions across three rounds to clear six findings on Swarmspace itself.
The operator wrote the probes and reviewed the changes. Bootstrapping the
command required one manual replay. The [experiment record](experiments/2026-12-19.md)
covers the separate replay, 20 scripted repetitions and sandbox limitations.

On macOS arm64, standalone verification at `8b76427` passed 1,349 Rust tests
and 201 offline Python tests including 25 from uncommitted benchmark work.
The Linux suite passed 1,335 cases in a regular container. Two cases needed
separate reruns with Bubblewrap or overlay mounts. These checks cover
specific failure modes. They do not establish long-running reliability
or automatic recovery after an interruption.

## Security limits

Trust the repository, runner and check commands. Treat workers as
semi-trusted and sandbox the runner. Agent messages and spawned tasks can
carry prompt injections even when marked as agent text.

Gates and acceptance checks execute worker code separately from the runner.
An unsandboxed test can write anywhere you can, including coordinator
directories. Native isolation in `auto` mode is best effort. Use
`--sandbox=on` to require Seatbelt or bubblewrap. A custom `--gate-wrapper`
takes precedence over the native gate sandbox.

Coordinator-owned Git directories and no-follow file access limit what a
worker can redirect. Kill and rescue use anchored directory handles, as
do directory listings for `--affected-tests` on supported platforms.
Trust the parent of the run directory. Warm copies preserve symlinks. See the [security model](../SECURITY.md) for platform
limits and the [earlier isolation tests](experiments/2026-12-11-13.md#trust-boundary-on-main-after-v020)
for historical coverage.

## What the experiments show

- The [local scripted benchmarks](../bench/results/2026-12-18/p2-local/README.md)
  passed all nine Python/JavaScript trials. Three model labels used the same
  scripted solution. No live model comparison was run.
- All three invoice pipelines with messaging passed all eight checks. With
  messaging off, all three passed the syntax gate but failed six hidden checks.
  This measures a specific dependency between scripted workers.

- On one fixed Boltons backlog, ten workers had the highest throughput
  and three the lowest estimated token cost per fix. The [two-round
  comparison](experiments/2026-12-18.md#2026-12-18-parallel-luna-scaling)
  used fixed assignments with the governor off and no messages.
- In the [matched Luna study](experiments/2026-12-18.md#2026-12-18-luna-peer-challenge),
  peer challenge solved 2/24 cases and self-review solved 6/24. The study
  reused partial fixes for three previously missed issues.
- In one scripted collaboration run, independent checks caught eight
  failures across 42 successful queue results. Live arbitration and
  resource costs on held-out work remain unmeasured.

## Experiment archive

The [December 2026 index](experiments/README.md) links every historical
entry, including [solo comparisons](experiments/2026-12-16.md),
[goal trials](experiments/2026-12-15.md) and
[early benchmarks](experiments/early-benchmarks.md).

- <a name="collaboration-rollout-evidence"></a>[Collaboration rollout evidence](experiments/2026-12-18.md#collaboration-rollout-evidence)
- <a name="self-hosting-2026-12-14-after-v020"></a>[Self-hosting batches](experiments/2026-12-14.md#self-hosting-2026-12-14-after-v020)
- <a name="next-local-sessions-after-v020"></a>[Next local sessions](experiments/2026-12-11-13.md#next-local-sessions-after-v020)
- <a name="assist-mechanisms-2026-12-11-after-v020"></a>[Assist mechanisms](experiments/2026-12-11-13.md#assist-mechanisms-2026-12-11-after-v020)
- <a name="private-homebrew-install"></a>[Private Homebrew install](experiments/release-notes.md#private-homebrew-install)
