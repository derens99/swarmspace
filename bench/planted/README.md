# Planted regressions

Does one task's damage to another task's work reach `main`?

[Read the December 14 result](../results/2026-12-14/planted-regressions/README.md)
or run it yourself. It uses no models and takes about two minutes.

```sh
cargo build --release
uv run --no-project python -B bench/planted/compare.py \
  --swarm swarmspace=target/release/swarm --out /path/to/new-results
```

Repeat `--swarm LABEL=PATH` to compare builds. `--work` names a scratch
directory to keep; without it the script uses a temporary one and removes it.
It needs Git, `uv` and a `swarm` binary.

## What it measures

A small shell project has a two-line test suite. Each case gives scripted
workers two or three tasks. Every task has an `accept:` command that checks
the behaviour the task adds.

- **Planted cases (4).** One task breaks behaviour another task added. The
  changes do not conflict as text and the test suite passes on the combined
  tree. Only the broken task's `accept:` command shows the damage.
  - `overwritten-entry`: a dependent task rewrites a listing and drops the
    earlier task's entry.
  - `changed-default`: one task changes a shared default that another task's
    new command relies on, and updates the suite to match.
  - `removed-helper`: a cleanup task removes a helper nothing used at the
    start, which another task begins using.
  - `changed-output`: the third of three tasks changes an output format the
    first task's new command parses.
- **Controls (3).** Compatible tasks, to count merges stopped for no reason.

Landing order decides whether an ordinary landing check sees the damage, so
the script fixes it by staggering when the workers finish. Each planted case
with independent tasks runs twice: with the breaking task landing last and
with it landing first. That gives seven planted runs and three control runs
per arm.

## Arms

- **A `swarm` binary**: `swarm run … "sh test.sh" --auto-merge` with one
  worker per task. The required `--final-check` exercises trimming and
  joining on a separate pair of inputs. Earlier archived runs predate
  this additional check.
- **worktrees**: a script in `compare.py`. Each task gets a Git worktree and
  branch. A task lands when the suite and its own `accept:` command pass on
  its branch and again after the merge into an integration branch. When every
  task has landed, `main` is fast-forwarded. This is the check-at-landing
  routine a worktree workflow commonly scripts. It is not a product.

## Scoring

After each run the script exports `main` and reruns the suite and every
task's `accept:` command on it.

- **stopped**: `main` did not move.
- **shipped broken**: `main` moved and a check fails on it.
- **merged**: a control reached `main` with every check passing.
- **false stop**: a control did not reach `main`.

`results.json` also records, for each `swarm` run, the queue outcomes and
whether the `swarm pr` report named the broken task.

## Limits

- The cases were written to exercise this one failure. The result shows the
  mechanism works. It says nothing about how often real agents cause it.
- A worktree script that reran every `accept:` command before the final
  fast-forward would also stop these cases.
- A task with no `accept:` command, or a weak one, is not protected.
- Workers are shell scripts. Times are not comparable between arms, because
  the worktree script runs its workers one after another.
