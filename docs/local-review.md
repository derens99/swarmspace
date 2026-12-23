# Local decision review

The first goal, `run-clarity`, asks whether a run's outcome is clear and
whether any original tasks still need attention. Run these commands in the
same checkout that launched the work. `swarm inspect .` and `swarm next .`
use the latest run registered for this checkout and print its directory on
stderr. Repeat `--run` to compare runs. An observation, policy or Autopilot
review uses its own inputs. Feedback on a proposal follows the same selection
rules as `next`. Choose either `--autopilot` or `--policy <file>`. Supplying
both fails before Swarmspace reads a policy.

```sh
swarm inspect . --run "$run"
swarm next . --goal run-clarity --run "$run" --json
```

For a run saved with a retired mode, both commands explain which binary
can continue the work. If the saved settings cannot be parsed, resume stops
before dispatch. Preserve the original records and follow the [migration
guide](migration.md).

## How to read the answer

Automatic merging requires an independent `--final-check` even if task
acceptance alone would verify a branch. Inspect `final-check.log` after a
failed auto-merge. The candidate branch stays available for review.

Inspect collaborative runs to see why tasks are blocked, what the plan
changed and which contracts or questions are outstanding. Run
`swarm inspect . --run "$run" --private-messages` for local question and reply
detail. The flag requires one explicit run and works with `--json`.

- `goal_verdict` describes the requested behavior on the candidate. A green
  queue with no outcome checks remains `unverified`. A passing combined
  check or complete task acceptance coverage can verify the goal.
  `swarm inspect` and `swarm pr` also report `outcome_checks_passed`, the
  number of outcome checks behind a verified verdict, and warn when it is
  below two. The separate `run-clarity` decision only describes how clear the
  records are.
- When the verdict is not `verified`, the text output lists each reason on a
  `Why` line (JSON: `goal_verdict_reasons`), the number of outcome checks that
  passed on the final commit, and a `To verify` line: give every task an
  `accept:` command, or check a finished branch with
  `swarm resume <run-dir> --final-check '<cmd>'`.
- A task that counts as complete but submitted no changes and has no
  `accept:` command is counted and named (JSON: `no_change_tasks`). `next`
  then says the run does not show its work was done, where it would otherwise
  end with "Run finished".
- Both commands end with `Next step` lines (JSON: `next_steps`): the
  `git diff` to review, `swarm merge` or `swarm pr` for a branch that is not
  merged, and `swarm rollback <repo> <ref>` for work on the target branch.
  That ref is the merge's `refs/swarm/pre-merge/...`, or the
  `refs/swarm/pre-publish/...` ref of a run that published straight to an
  existing branch (JSON: `destination.pre_publish_ref`). No command is
  offered while the records need a review.
- After `swarm rollback`, the destination state is `rolled_back` and names
  the `refs/swarm/pre-rollback/...` ref that holds the run's work (JSON:
  `destination.pre_rollback_ref`). `swarm pr` says the same in its Rollback
  section. For a branch that was never merged, that section offers no revert.
- A run directory with no `run-manifest.tsv` is refused by name. If the run
  stopped at a failing baseline, the error says so and points at `base.log`.
- For a [local goal session](goal-sessions.md), use its short ID with
  `--run`. Look at `handoff.next_action` before resuming. A protection
  rejection needs review. `next` shows the missing test identity and
  blocked dependents when the train recorded them.
- `inspect` shows the original publication separately from the local merge.
  A deleted branch can still have a confirmed merge. The reader checks the
  recorded tips against the target's current Git history. A moved rollback
  ref, an incomplete hook, a conflicting summary or an unverified commit
  calls for manual review. Never infer failure just from a missing branch.
- `next` gives one recommendation and up to two alternatives. A conflict
  blocks other work until resolved. Unfinished tasks come before new ideas.
  Follow a recovery suggestion only after checking the saved runner and
  tests. A separate `swarm resume` can execute those commands.
- Final task decisions override early results. A pending run can lead to its
  sibling `<run>-resume` automatically. Swarm checks the parent link,
  checkout, branch, starting tip, task list and carried slots. It keeps the
  attempts separate in JSON and uses the latest linked attempt for decisions.
- `swarm pr`, `inspect` and `next` use the same destination and cost data.
  A numeric total in `cost.json` takes precedence. Otherwise every worker
  and repair must report a price. Token counts alone give “cost unknown”
  (`null` in JSON). An explicit zero stays zero. A clear report can satisfy
  this goal even if the runner supplied no pricing. These numbers cannot
  enforce a hard spending limit.

There is no implicit scan of the checkout, archived runs, benchmarks or
worker prompts. The reader uses task names, outcome records and structured
price fields in worker logs. It never sends this information outside the
machine. A different checkout is rejected even if the branches match.

## Supply a concrete observation

For friction the run records cannot capture, put one observation per JSON
file outside the checkout. For example, if you keep opening the test log to
find a check's duration, write a note like this.

```json
{
  "goal": "run-clarity",
  "id": "check-duration",
  "impact": "friction",
  "problem": "Show the duration alongside each failed check",
  "evidence": "On the docs run I opened the test log to find the slow check.",
  "paths": ["crates/swarm-queue/src/pr.rs"],
  "improvement": "Identify a slow check from the report alone.",
  "check": "Replay a failed check with known timing and compare it with the report."
}
```

Use `swarm next . --observation note.json` and repeat `--observation` for
additional examples. Optional `repository` and `commit` fields bind a note
to an absolute checkout path and full HEAD hash. Checks are plain text.
The reviewer supplies the goal, relevance, impact, paths and success
criteria. Remove resolved notes from the inputs.

If supplied, `repository` must be an absolute path. For `impact`, use the
string `blocker` or `friction`. Omission defaults to friction. Invalid
types stop review before ranking. Review groups equivalent relative paths
such as `src/./lib.rs` and `src/lib.rs` together.

Related notes share an ID, problem, impact, paths, improvement and check.
Vary only the evidence. A duplicate adds no weight. A `blocker` outranks
repeated friction, which outranks an isolated observation. Ties favor
more distinct evidence, then fewer paths, then a stable identifier.

## Record feedback

Run `next` again after a change of commit or evidence. Copy the ID shown
in brackets, then use one decision per command with the same input flags.

```sh
swarm feedback . --observation note.json --reject "$id" --reason "Already visible in the log"
swarm feedback . --observation note.json --reopen "$id" --reason "Reconsider for long runs"
swarm feedback . --observation note.json --defer "$id" --until 2030-01-01 --reason "Revisit later"
swarm feedback . --history --json
```

`--accept` and `--reject` suppress the same idea until its evidence or
criteria change, or you use `--reopen` with the current held ID. A deferral
lasts until midnight UTC at the start of the supplied date. Only explicit
feedback writes a record. The append-only history lives under
`$SWARM_HOME/decisions/<checkout>/run-clarity.jsonl`, defaulting to
`~/.swarm/decisions`, outside the checkout and separate from run memory.
It includes the proposal, paths, evidence, reason, outcome, commit and time.
Keep sensitive material out of observation and feedback text.

## Five-decision trial

Before revealing each recommendation, write down your own next action and
why. Afterward, record the decision time, any extra lookups and a rating of
**as written**, **after edits** or **wrong**. Include a case with no useful
work left. A justified stop can count as useful.

| Run | Your choice and reason | Swarm's first choice | Rating | Seconds | Extra lookups |
| --- | --- | --- | --- | ---: | --- |
| 1 | | | | | |
| 2 | | | | | |
| 3 | | | | | |
| 4 | | | | | |
| 5 | | | | | |

Consider a separate supervised trial if at least four choices were useful
as written, the replay tests passed, and no completed work was proposed
again or checkout changed during review. This small sample cannot prove
unattended reliability. [Local autopilot](autopilot.md) requires a separate opt-in to take action.
