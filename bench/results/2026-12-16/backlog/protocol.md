# Whole-backlog comparison

Freeze before the live sessions. Evaluate whether scheduling from executable
checks can improve the quality and speed of one combined branch. Neither
workflow has an editing retry. Both use the same model, reasoning effort,
base, issue text, allowed file union, examples, gate and private grader.

- Use all 20 issues in the [Boltons replay](../../../real-repo/boltons.json).
  Batch A reuses issues 1–5 from the individual trials. Batch B groups
  issues 6–10, 14 and 15, including overlaps in two files. Batch C covers
  11–13 and 16–20, including one issue that touches two files and shares
  one with another change. These are historical tasks bundled for this
  experiment. They were never a single upstream release request.
- A project owner provides the file sets, public examples and desired
  behavior. Here we used historical paths and informed the new briefs
  with the upstream changes. Coding sessions get no patches, new tests or
  grader results. These conditions favor projects with well-defined work.
- Qualify the public examples and private regression commands on the base
  and the combined reference. Require each one to fail on the base and pass
  on the reference. Run the affected modules' existing tests, excluding
  replacement cases in the private grader. Both controls must pass this
  gate. Keep the original exclusion of the unbounded wrong-direction case.
- Run one Codex session on the full backlog in one checkout. Run a separate
  Swarmspace goal with three concurrent workers and a single review branch.
  Use ordinary editing, with no planner, special edit syntax, reviewer,
  resume or repair. Each session can use tools. The harness runs tests.
  Count all overhead through freezing the branch, including each workflow's
  public verification. Exclude initial setup, qualification and post-hoc
  grading. Use the existing 360 second and 2,500,000 unit caps per workflow
  per backlog. Count 10 per uncached input, 1 per cached and 50 per output.
- Score each issue on the same frozen final tree. Require valid scope,
  passing gate, passing public example and passing upstream tests inside the
  budget. Failed gates or an exceeded limit score zero for the entire batch.
  Report self-reported completion separately. Include unsuccessful runs.
  Compare total wall time and correct issues, plus complete backlogs and
  usage. A speed win at equal correctness is insufficient for a quality win.
- Run two rounds, alternating initial workflow by batch and reversing
  every pair in round two. Run one workflow at a time. Count both rounds
  and report the fresh batches separately. Repeated tasks are correlated.
  This comparison cannot isolate the scheduler from additional concurrency.
