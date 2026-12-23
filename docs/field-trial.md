# Comparing developer time on real backlogs

Recruit developers who already run several agents on one machine. Ask each
to bring two pairs of comparable, unseen backlogs. Match the number of
requested fixes, languages, test costs, dependencies and expected difficulty
within a pair before starting. Use a different backlog for each attempt.

1. Copy the [blank observation sheet](../bench/campaign/field-trial.csv)
   to a private directory. Assign random participant, pair and backlog
   codes. Keep names, prompts, repositories and private patches out of the
   sheet. Obtain permission before sharing any records.
2. Alternate the starting workflow between participants. Reverse that order
   on each developer's second pair. Use their usual parallel setup for
   `usual` and fresh workers with explicit concurrency on a review branch
   for `swarm`. Match model, effort, slots, time limits and retry budget.
   Freeze acceptance criteria and final checks before dispatch.
3. Time one developer per attempt, in minutes. Record initial tool learning
   and installation under `onboarding`. Start `elapsed` after onboarding,
   before backlog preparation. Stop after review and any required rework.
   Count waiting in elapsed time alone. Give each active minute to exactly
   one category. Pause unrelated work or exclude it from both clocks.
4. Randomize diff labels and hide workflow, duration and model from the
   reviewer. Use the same reviewer and check correctness, scope, tests,
   regressions and maintainability for both diffs. Run the frozen checks
   on the final commit. Revisit both branches after the same observation
   period and record any escaped regressions before closing the pair.
5. Ask which workflow the participant would use again and why. Record
   `usual`, `swarm`, `tie` or `neither` and a de-identified reason. Record
   the response once per pair. Keep it separate from the timing comparison.

## Record one row per attempt

| Columns | What to enter |
| --- | --- |
| `participant`, `pair`, `backlog` | Anonymous codes using letters, digits, underscores or hyphens. Repeat the pair code for both attempts. |
| `workflow`, `order` | `usual` or `swarm`, and 1 or 2 within this pair. |
| `requested`, `verified` | Fixes requested and individually verified on the final in-scope branch with a passing suite. |
| `regressions`, `rejected`, `interventions` | Distinct escaped defects, proposed fixes rejected in review, and times a person had to intervene. |
| `setup`, `checks`, `supervision`, `intervention` | Active minutes planning and configuring, writing checks, monitoring, and redirecting or rescuing workers. |
| `conflicts`, `review`, `rework` | Active minutes resolving integration conflicts, reviewing, and revising after review. |
| `onboarding`, `elapsed` | Separate learning time and total wall time after learning, in minutes. |
| `model_usd` | All attempts, including retries. Use the same billing source or frozen price table in a pair. Document the source separately. |
| `preference`, `reason` | Optional interview responses. |

Use zero for a measured zero and leave unknowns blank. From the repository
root, summarize a private copy with

```sh
uv run --offline --no-project python -B bench/campaign/field_trial.py "$records"
```

Compare the individual rows before pooling. A positive time saving means
the usual workflow required more active minutes. The break-even rate divides
extra model USD by hours saved only when both costs are known, Swarmspace
saves time and delivers at least as many verified fixes for the same number
requested with no increase in regressions or rejections. Check review notes
and onboarding cost before recommending adoption. Report mixed findings
by backlog type and keep incomplete pairs visible.
