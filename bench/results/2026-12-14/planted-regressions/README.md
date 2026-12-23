# Planted regressions: Swarmspace against a worktree script

**December 14, 2026.** Swarmspace stopped all seven planted regressions
before they reached `main` and merged all three compatible controls. The
build from before the final-commit acceptance check and a scripted Git
worktree routine each shipped four of the seven: every case where the
breaking task landed after the task it broke.

The cases were written to exercise this failure and the workers are shell
scripts, so this shows the check works. It does not show how often real
agents cause the failure. See [the method](../../../planted/README.md).

| Arm | Stopped, breaker last | Stopped, breaker first | Shipped broken | Controls merged | False stops |
| --- | ---: | ---: | ---: | ---: | ---: |
| Swarmspace (`7f61002`) | 4/4 | 3/3 | 0 | 3/3 | 0 |
| Swarmspace before the fix (`7201af4`) | 0/4 | 3/3 | 4 | 3/3 | 0 |
| Git worktrees, checked at landing | 0/4 | 3/3 | 4 | 3/3 | 0 |

| Case | Landing order | Swarmspace | Before the fix | Worktrees |
| --- | --- | --- | --- | --- |
| overwritten-entry | csv, tsv | stopped | **shipped broken** (csv) | **shipped broken** (csv) |
| changed-default | export, semicolon | stopped | **shipped broken** (export) | **shipped broken** (export) |
| changed-default | semicolon, export | stopped | stopped | stopped |
| removed-helper | shout, cleanup | stopped | **shipped broken** (shout) | **shipped broken** (shout) |
| removed-helper | cleanup, shout | stopped | stopped | stopped |
| changed-output | report, count, oneline | stopped | **shipped broken** (report) | **shipped broken** (report) |
| changed-output | oneline, report, count | stopped | stopped | stopped |
| independent | control | merged | merged | merged |
| dependent | control | merged | merged | merged |
| three-independent | control | merged | merged | merged |

The name in brackets is the task whose `accept:` command fails on `main`.
The project's test suite passed on `main` in every run.

## Reading

- **Landing order decides it.** When the breaking task lands first, the task
  it breaks fails its own check at landing and every arm stops. When the
  breaking task lands last, the earlier task has already passed, and only a
  recheck on the final commit sees the damage.
- **The report names the task.** In all four runs that Swarmspace stopped at
  the merge, `swarm pr` listed the broken task as failed on the final commit
  with its log. For `removed-helper`:

  ```text
  | agent-1 (shout.md) acceptance check | **failed** on the final commit | `merge-accept-1.log` |
  | agent-2 (cleanup.md) acceptance check | passed on the final commit | `merge-accept-2.log` |
  ```

- **No control was stopped.** The recheck did not block a compatible run in
  these three cases.

## Limits

- One run per cell. The outcomes are deterministic once the landing order is
  fixed, and one earlier scratch run gave the same table.
- Before the order was fixed, the pre-fix build stopped one or three of the
  four independent cases by chance, depending on which worker finished first.
- The worktree arm is a script written for this benchmark. Adding a final
  recheck to it would stop these cases too.
- Each `accept:` command here checks the behaviour precisely. A task with a
  weak check or none is not protected.

## Files

- `results.json`: platform, cases, tasks and one row per run.
- `summary.md`: the tables as the script printed them.
- `runs/<arm>-<case>/`: `swarm.log` and the `swarm pr` report for each
  `swarm` run. Scratch paths are replaced with `$WORK`.

Platform: macOS 27.2 on arm64, Git 2.53.0. Both `swarm` builds report
version 0.2.0; the commits are given in the first table.
