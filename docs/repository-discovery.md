# Autonomous discovery across Swarmspace

Use repository discovery to look for functional defects that have no
operator-written acceptance test. Each cycle investigates three areas of
committed source. A full rotation covers all eight Rust crates, benchmark
and reporting tools, web assets, scripts and plugins. This is a sampling
strategy. It does not exercise every file or certify a release.
See the [December 20 campaign and replay](../bench/results/2026-12-20/repository-discovery/README.md)
for observed results and limitations.

## Run a campaign

From the root of a trusted Swarmspace checkout, choose one command.

```sh
# Investigate, rank and reproduce three areas. Do not start repairs.
sh scripts/discover-repo.sh --audit

# Rotate through all 24 areas and carry verified repairs forward.
sh scripts/discover-repo.sh --execute --cycles 8 --minutes 150

# Continue an interrupted run using its printed repository.* directory.
sh scripts/discover-repo.sh --resume /absolute/path/to/repository.run --minutes 150
```

**Both modes spend Codex credits.** Set `CODEX_BIN` to an absolute executable
path if needed. Use the pinned Rust toolchain, Git, uv with a local Python,
and Node for JavaScript probes. Source probes require sandboxed gates on
macOS or Linux. Keep `SWARM_HOME` outside the checkout and outside private
Linux `/tmp`. Avoid concurrent test suites on the same machine. For a
model-free audit of known CLI behavior use `sh scripts/improve-self.sh`.
For CLI discovery with a restricted argument grammar and no worker-supplied
test code use [CLI discovery](discovery.md).

- `--start` selects the first group of three rows in the
  [rotation](../selfhost/repository/areas.tsv), numbered 1 through 8.
- `--cycles` defaults to 1 and accepts 1 through 32. The list wraps after
  group 8. Each new cycle sees the last verified source revision.
- `--minutes` defaults to 180 and accepts 1 through 480. This limits when
  cycles can start. A running cycle may finish after the deadline. On resume,
  it sets a fresh start deadline without changing the planned cycle count.
  A concurrent resume is refused without changing the saved deadline.
- Investigation uses three workers with a 950-second worker timeout and
  a $3 tracker limit. Independent triage uses one worker with the same
  timeout and a $1 limit. Repair uses up to three workers at a time for
  up to three rounds, with a $3 limit. Each policy has a 30-minute limit.
  The estimates reset each cycle and depend on runner cost reports. Set
  provider limits if a hard spending ceiling is important.

## Recover an interrupted run

New campaigns hold a file lock across the driver and its foreground stages.
If the driver dies and a stage is still active, wait for it to exit before
retrying `--resume`. Leave `config/driver.lock` in place. The operating system
releases the lock when the last holder exits. Older runs keep the behavior
of their frozen `driver.sh`.

Resume skips cycles with a saved `result`. For an incomplete cycle it saves
the old directory as `cycle-N-attempt-K` and starts a fresh attempt, even if
the previous driver stopped just after renaming the directory.

New runs save `cycle-N-scouts.checkpoint` and `cycle-N-rank.checkpoint` in
the run directory after each successful dispatch. Each records the starting
commit, original attempt number and stage commit. Ranking also records the
investigation commit it reviewed. A retry checks these against the private
mirror before reusing a stage. It rebuilds the findings and decisions from
the committed reports, then runs the usual screens and verification again.
A damaged checkpoint or a changed stage branch blocks the cycle.

If investigation finished but ranking was interrupted, only ranking needs a
new dispatch before screening. Check the original attempt for logs and costs.
A branch without a completed checkpoint is insufficient. A crash before
the checkpoint is saved can repeat a paid call. Repairs can also run again
until the cycle has a saved result.

## How a change advances

1. The script copies its shell driver into the private run directory, then
   builds the coordinator and probe runner once from local
   source. It initializes a private Git mirror of committed HEAD. All
   investigator and reviewer output arrives through separate Swarmspace
   branches. The coordinator checks the exact diff and reads only bounded
   regular Git blobs.
2. Each [investigator](../selfhost/repository/investigate.txt) proposes zero
   or one defect, a supporting contract, one or two production files, a
   failing example and a nearby control. The coordinator checks the report
   format and paths. It records malformed JSON and invalid probe bodies
   in `rejected.json` and continues with the other investigators. A missing
   tracked source path rejects only its report. Unexpected
   Git changes or non-regular report files still block the cycle. A [reviewer](../selfhost/repository/triage.txt) can
   reject or reorder reports but cannot rewrite their tests.
3. Each approved proposal gets its own sandboxed gate checkout. For Rust,
   the runner temporarily adds a child test module next to the code under
   test so it can call private functions, then restores the original file.
   Python uses offline uv. JavaScript uses Node. Only a repeatable failure
   with a passing control qualifies. Missing Rust test rows, compile errors
   and unexpected script exits cannot establish a defect. Unreadable or
   incomplete screen reports go into `quarantined.json`, with reasons in
   `screen-errors.json`. Other reports continue through selection.
4. The external repair policy freezes the selected cases, controls and edit
   paths. `swarm improve` checks the baseline again, dispatches repairs in
   priority order and repeats the original checks on the combined result.
   The project gate includes formatting, Clippy, four library suites and
   CLI binary tests. Run the complete suite separately before integration.
5. Only a verified report with all required checks and a matching file diff
   advances the private branch. A blocked cycle keeps its evidence and the
   next group starts from the previous verified commit. Blocked cycles do not
   stop later cycles. A blocked cycle or an expired deadline makes the script
   exit unsuccessfully, preserving the completed cycles for resumption.

Worker-written cases and candidate code are executable. Model review and
token checks are fallible. Use a trusted checkout on an isolated development
machine, inspect proposed changes, and keep credentials outside gate access.
The workflow excludes infrastructure such as CI configuration, the active
discovery driver, build manifests, archived results and generated assets.
It cannot exercise every runtime or external service. See the
[security model](../SECURITY.md).

## Inspect the result

The script prints a private `repository.*` directory. Read `cycles.tsv`
for cycle numbers, starting commits and results. For each `cycle-N/`,
inspect `areas.json`, `findings.json`, `rejected.json`, `rank.json`, the
`audit-*.json` reports, `quarantined.json`, `screen-errors.json`, `selected.json` and
`repair-report.json` as applicable. A failed control disqualifies a case
even when its example failed. A screen pass means the case did not qualify.
Read the corresponding goal suite log for the two outcomes.

If any changes advanced, the script imports a local `codex/repository.*`
review branch and prints the original and final commit IDs. It does not
change the caller's branch, push commits, install binaries or publish a
release. Inspect `git diff <base> <tip>`, review any excluded proposals,
and run `sh scripts/verify.sh` on the reviewed result. Retain run evidence
until review is complete.
