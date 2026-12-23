# Evaluation plan for the revised edit format

December 16, 2026. Freeze this plan before running the revised format.
The exploratory trials used excerpts, then file-number and line-number pairs.
Keep their results separate. Failures in those trials influenced the new block
syntax and challenge prompts, particularly for ordering and Rust lifetimes.

## What would count as a win

Use the same Codex model, reasoning effort, sandboxed coding protocol, goal,
paths, examples, gate, held-out grader and ceilings in both workflows.
Allow Swarmspace to precompute context and send a read-only proposal followed
by the normal queue, or to use a normal worker when the input won't fit.
Solo edits directly. Both have up to three coding calls. Include retries,
failed trials, startup inside the trial and checks in time and usage.
Exclude fixture preparation and external grading. Require claimed completion
and independent grading within budget for a success. Report time per
successful task as well as total elapsed time. Compare model usage separately
using weights 10 per fresh input, 1 per cached input and 50 per output token.
Do not convert usage to dollars.

The primary question is whether Swarmspace solves more tasks and spends less
total time. Also count false claims, per-task time wins and cost. A faster tie
is only a speed result. A one-task margin in one pass is a reason to replicate.
Preserve every scheduled pair, report any invalid trial and report the original
seven and the aggregate without the ambiguous historical specification.

## Scheduled pairs

- W1–W6 and R1 remain the original seven Swarmspace goals. H2, H3 and H4
  stress parser handling, implementing tests and changing multiple files
  in two languages. H1 is an unscoped discovery task and does not exercise
  this policy. Findings do not cover discovery or large open-ended projects.
- B01–B05 are the five existing written [Boltons tasks](../../../real-repo/tasks/boltons).
  They have no Swarmspace-specific APIs. Run these first with no further
  changes to the coordinator before the ten other tasks. Use pinned project
  snapshots and upstream regression cases from [the profile](../../../real-repo/boltons.json).
  Require unchanged module tests to pass on base and reference.
  Following the repository's original replay protocol, deselect upstream
  regression node IDs from this gate. During qualification B03's old test
  asserted that an anchor was absent, conflicting with the specified change.
  Both arms use the upstream replacement as a hidden check. Require
  each new public example and each upstream test command to fail on base
  and pass after applying just the relevant upstream fix. A setup failure
  disqualifies a measurement until fixed for both workflows.
- One serial pair per task, alternating first workflow within each batch.
  For a replication reverse the order for every pair. Keep trial data from
  different builds apart. Do not pool exploratory runs into the result.
