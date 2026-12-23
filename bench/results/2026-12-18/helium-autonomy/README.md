# Local Swarmspace comparison · December 18, 2026

[Open the interactive dashboard](dashboard.html) · [Trial data](results.json) · [Run the protocol](../../../protocols/README.md#live-worker-comparison)

Helium medium solved the same 19 of 20 Boltons issues in both rounds.
Its recurring miss was B06, where an empty table broke text rendering.
No trial solved B06. The next hardest issues were B03 (18 passes) and
B18 (22 passes). These totals include the six trials with no delivery.

Sonnet 5.5 high led the three Sonnet settings with 15 and 18 correct. It
landed all ten worker submissions. Three workers across Sonnet low and
medium recorded a denied shell request and returned no changes.

## Two rounds of the same 20 issues

Each score counts issues passing the public example and withheld tests
on a branch that also passes the existing project suite. “Both” counts
issues solved in *both* rounds. “Landed” counts accepted workers out of
ten. The mean includes zero delivered fixes when all workers timed out.
Time is mean elapsed seconds for Swarmspace to run and integrate five
workers, excluding independent grading.

| Model and effort | R1 | R2 | Mean /20 | Both /20 | Landed /10 | Seconds |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Helium low | 17 | 17 | 17 | 16 | 10 | 32.3 |
| Helium medium | 19 | 19 | 19 | 19 | 10 | 54.4 |
| Helium high | 18 | 18 | 18 | 18 | 10 | 166.2 |
| Helium xhigh | 18 | 18 | 18 | 18 | 10 | 186.2 |
| Neon low | 14 | 18 | 16 | 14 | 9 | 87.8 |
| Neon medium | 18 | 18 | 18 | 18 | 10 | 163.3 |
| Neon high | 14 | 14 | 14 | 10 | 8 | 353.9 |
| Neon xhigh | Timeout | Timeout | 0 | 0 | 0 | 353.7 |
| Carbon low | 18 | 18 | 18 | 18 | 10 | 89.5 |
| Carbon medium | Timeout | Timeout | 0 | 0 | 0 | 353.8 |
| Carbon high | Timeout | Timeout | 0 | 0 | 0 | 354.4 |
| Sonnet 5.5 low | 12 | 13 | 12.5 | 8 | 8 | 36.1 |
| Sonnet 5.5 medium | 17 | 11 | 14 | 11 | 9 | 39.5 |
| Sonnet 5.5 high | 15 | 18 | 16.5 | 15 | 10 | 47.0 |
| 6.1 Terra low | 17 | 17 | 17 | 16 | 10 | 39.1 |
| 6.1 Terra medium | 17 | 17 | 17 | 17 | 10 | 47.8 |
| 6.1 Terra high | 19 | 17 | 18 | 17 | 10 | 53.2 |
| 6.1 Terra xhigh | 18 | 18 | 18 | 17 | 10 | 58.7 |
| 6.1 Terra max | 18 | 14 | 16 | 14 | 9 | 340.9 |
| 6.2 Sol low | 17 | 18 | 17.5 | 17 | 10 | 46.1 |
| 6.2 Sol medium | 16 | 17 | 16.5 | 16 | 10 | 92.1 |
| 6.2 Sol high | 17 | 18 | 17.5 | 17 | 10 | 137.3 |
| 6.2 Sol xhigh | 18 | 18 | 18 | 18 | 10 | 194.9 |
| 6.2 Sol max | 15 | 15 | 15 | 15 | 8 | 361.6 |
| 6 Luna low | 0 (suite) | 9 | 4.5 | 0 | 4 | 41.4 |
| 6 Luna medium | 0 (suite) | 13 | 6.5 | 0 | 10 | 41.8 |
| 6 Luna high | 18 | 17 | 17.5 | 17 | 10 | 74.1 |
| 6 Luna xhigh | 18 | 18 | 18 | 18 | 10 | 152.6 |
| 6 Luna max | 18 | 18 | 18 | 18 | 10 | 334.5 |

Across 58 trials, 245 of 290 workers landed changes, 35 timed out, nine
returned no changes and one failed the gate. Six trials had no delivery.
A timeout measures delivery within
the deadline. It gives no evidence about the correctness of an unfinished
patch. Luna low and medium both regressed `test_setdefault` in round one,
so the entire branch scored zero in those trials.

## What the comparison controls

- The same release binary (`99ca626`) ran every measured Boltons trial on
  macOS arm64. Source commit `1d525271754ed7aea7f2347ed16ddbcedb1097a3`
  and five groups of four tasks stayed fixed. Each worker used a private
  checkout. The frozen review tip had to match the run record. The grader
  checked module paths, modes and size before materializing the submission.
- The train ran syntax checks before landing. A separate grader then ran
  340 existing tests (five deselected), 20 public examples and 20 withheld
  test groups. A grading infrastructure error required rerunning checks on
  the same frozen tips with temporary uv cache storage. It did not require
  replacement submissions. All 22 frozen and 19 scored files already present
  when the matrix expanded retained their original checksums.
- Each provider used its own CLI sandbox. Gate commands ran under the OS
  wrapper. The experiment disabled Swarmspace's outer worker sandbox,
  automatic merges, extra workers, memory, governor, warm slots and build
  broker. Repair and retries were outside the measured workload. The
  worker deadline was 360 seconds with a 350-second Antigravity print limit.
  No Ultra effort was run. Luna low is the CLI effort used for “lite”.
- Antigravity ran Helium, Neon, Carbon and Sonnet. Codex ran Terra, Sol
  and Luna. The CLI accepts `gpt-6.1-terra` for Terra. Sonnet received
  absolute paths and explicit Read/Edit instructions after headless shell
  calls failed in setup. Permissions and tasks stayed fixed. Four initial
  setup attempts, two intermediate prompt trials and diagnostic probes
  are excluded. Both scored rounds used the same final Sonnet instructions.
- Two repeats on one backlog do not establish general model rankings.
  Trials sometimes overlapped and provider load varied. Times include
  startup and queue delays. Token accounting differs by CLI. The dashboard
  reports reference cost estimates only where all five reports and a price
  are available. Actual charges were not measured. Earlier debug results
  live in their own view and do not enter this table.

## How the queue affected correctness

These controls reused frozen round-one changes with scripted workers.
They did not call models. The safe profile ran a project suite before
accepting a group. The scoped variant split changes into 14 groups that
keep edits to the same files together. It also used issue checks already
known to the grader, so it cannot measure unseen-test performance.

| Original worker | Syntax baseline | Safe suite | Safe suite and scoped checks |
| --- | ---: | ---: | ---: |
| Helium medium | 19/20 | 19/20 · 5/5 landed · 14.48 s | 19/20 · 13/14 landed · 54.50 s |
| Luna medium | 0/20 | 9/20 · 4/5 landed · 14.99 s | 7/20 · 5/14 landed · 54.27 s |

The project suite kept Luna's regression out and recovered nine correct
issues. More checks rejected some good fixes that shared files with
failures. The scoped run isolated Helium's B06 without improving its
score. For unattended work, use the project gate plus independent
checks aligned with the files each worker can change.

## Luna Lab

[Open the Lab tab](dashboard.html#lab) or [run it locally](../../../protocols/README.md#luna-lab).
The Lab data is separate from the 58 comparison trials. Two new trials
used the original five groups, binary, time limit and Luna Medium settings.
In each, four workers delivered changes. The fifth could not apply its patch.

| Setup | Round 1 | Round 2 | Mean /20 | Mean seconds | Added seconds | Est. USD per run | Added USD |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Initial edits | 11 | 12 | 11.5 | 34.7 | 0 | 0.01651 | 0 |
| Repair only | 15 | 17 | 16 | 88.5 | 53.8 | 0.02899 | 0.01248 |
| Repair and review without mail | 15 | 16 | 15.5 | 102.6 | 67.9 | 0.03705 | 0.02054 |
| Repair and review with mail | 16 | 16 | 16 | 120.7 | 86.0 | 0.04242 | 0.02591 |

Each treatment started from the same frozen edits within its round.
The coordinator ran the original suite and all public examples, grouped
failures by shared files and supplied up to two passes of targeted diagnostics.
The reviewers started after the corresponding fixer finished. Mail teams
recorded 12 questions and 13 replies. Three reviewer patches landed with
mail, including a second set comparison correction in round one.
Review without mail was a follow-up on the same tips after the other
treatments had finished. The follow-up received the same public evidence.
All eight graded tips passed the 340-test suite.

Times count verification and repair work, excluding independent grading.
Per-run estimates include the shared initial work. Across the whole batch
study, 72 sessions reported usage for a combined estimate of $0.150891,
counting the shared work once. No actual charges were measured. Peer mail
matched the mean for repair alone and cost more. The one additional
success across 40 issue attempts against review without mail is weak
evidence on this small repeated backlog.

### Same issue, different team sizes

Luna Medium tackled B01–B05 one at a time. The editor was the only
designated writer. The three-agent handoff ran the editor after both
investigators. Its B06 result and interrupted B07 are excluded here.
The other teams started every runner together. Their shared runner windows
lasted 12.70–15.41 seconds with five agents and 13.00–15.93 with ten.
Overlap includes waiting for messages. Both combined branches passed the
suite and earned B01, B02 and B04. B03 passed its public example only.
B05 failed the example and its patch stayed out.

| Agents | Mode | Per-issue passes | Seconds | Est. USD | Investigators reaching editor | Received a reply |
| ---: | --- | ---: | ---: | ---: | ---: | ---: |
| 3 | Handoff | 3/5 | 234.843 | 0.027895 | 10/10 | 10/10 |
| 5 | Concurrent | 3/5 | 177.105 | 0.050958 | 16/20 | 14/16 |
| 10 | Concurrent | 3/5 | 181.118 | 0.103877 | 23/45 | 21/23 |

Each investigator counts once per issue. An editor can have three
unanswered questions at once. Several investigators reported rejected
messages. The limit can clear as replies arrive. One run per size is
insufficient to estimate a scaling effect.

### B03 only, five concurrent Luna Medium agents

Each attempt started from the unmodified base. Four investigators posted
proposals, challenged one another in a ring and replied to an editor
broadcast. All four peer exchanges received replies in every attempt.
Each new team received the preceding review notes and visible assertion
failure. Withheld checks stayed separate from this feedback.

| Attempt | Editor acknowledgments | Shared reviews | Public | Withheld | Seconds | Est. USD |
| --- | ---: | ---: | --- | --- | ---: | ---: |
| Peer review and rendering examples | 0/4 | 4 | Fail | Fail | 41.461 | 0.014101 |
| Prior feedback and explicit decision | 4/4 | 3 | Pass | Fail | 44.001 | 0.016241 |
| Also check stored field | 3/4 | 4 | Pass | Pass | 62.980 | 0.015578 |

The first editor failed an indented rendering example, so the queue graded
the unchanged base. The second preserved the offset in a separate field.
The third received a new public-derived assertion on the required
`source_line_anchor` field. It stored the relative spaces in that field
and passed the original example, 340 existing tests and the withheld
checks. All five runners overlapped for 25.527 seconds. The editor posted
a decision before all reviews were complete. Receipt does not establish
which advice changed the patch.

These three attempts used 15 sessions, 148.442 seconds of work excluding
independent grading, and an estimated $0.045920. This is an assisted
solve on a selected problem. The visible examples and protocol evolved,
so the result cannot isolate the effect of communication.

### Fresh B03 attempt with agent-written acceptance tests

Five Luna Medium agents started from the original commit. The first
round supplied the public task, example, local repository context and
generic coordination and test-format instructions. It supplied no earlier
solutions, reviews, or added B03 cases. Four test authors sent Python
scripts in response to the editor's broadcast. Their first submissions
were frozen. The editor ran acceptance twice, submitted a patch rejected
by all four scripts, and stopped.

At that point we added a coordinator loop and continued from the rejected
draft. Each repair used five new concurrent sessions in the same roles
with the last draft, the same scripts and their observed failures.
Independent grading results were excluded from repair inputs. The
initial Lab row and round one below represent the same five sessions.

| Round | Team scripts passed | Public | Suite | Withheld | Seconds | Est. USD |
| --- | ---: | --- | --- | --- | ---: | ---: |
| First draft | 0/4 | Pass | Pass | Fail | 65.146 | 0.014343 |
| Repair 1 | 2/4 | Pass | Pass | Fail | 41.923 | 0.016249 |
| Repair 2 | 2/4 | Pass | Pass | Fail | 36.410 | 0.013668 |
| Repair 3 | 2/4 | Pass | Pass | Fail | 37.672 | 0.015170 |

The table scores submitted drafts, including rejected changes. No draft
landed. Total work was 181.151 seconds across 20 sessions at an estimated
$0.059430, excluding independent grading and time spent implementing the
loop. The last draft stored the marker offset separately, losing the
required alignment within `source_line_anchor`.

After the team stopped, all four scripts also rejected the benchmark
reference on full-string comparisons for indented input. Two cases left
the header unindented. Only one script asserted the stored anchor and
that case had no offset. The four scripts shared a blind spot. Their
pass count alone was an unreliable measure of B03 correctness.

## Separate unattended Faker trial

[Helium medium on Faker](faker.json) ran eight groups serially in a
disposable repository without remotes. Autopilot used a local policy,
automatic merge, skip-on-failure and a run-until-empty loop. F03 and F13
shared a group. Seven groups merged. F06 (CLI) failed its acceptance
checks and stayed out. The final tip passed 116 existing tests (one
deselected) and 8 of 9 public and private issue pairs in 303.91 seconds
of Autopilot time. This is one live run on another project.

## Checkout measurement

The [driver](checkout.rs) compared a release build of `swarm-exec` at
`99ca626` with the implementation on this branch. After a warmup per
build, 16 pairs alternated order on the same local Boltons source. The
timer covered only creation of a fresh detached checkout. Each sample
then verified the expected HEAD, a nonempty source file and a clean Git
status before removal. Median time went from **77.79 ms to 44.94 ms**
(42.2% reduction, faster in 15/16 pairs).
[Raw paired timings](checkout.csv) are in microseconds. This measures
checkout creation only. The model comparison used the earlier binary.
