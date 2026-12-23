---
name: verdict-names-its-outcome-check-count
accept: cargo test --locked -p swarm-queue --lib outcome_checks 2>&1 | grep -q 'test result: ok. [1-9]' && grep -q 'outcome_checks_passed' crates/swarm-queue/src/inspection.rs && grep -q 'outcome_checks_passed' README.md
---
`swarm inspect` and `swarm pr` report a `goal_verdict` of `verified`, `failed` or `unverified`. `verified` means the checks the run was given passed on the final commit. It does not say how many checks that was. In a benchmark, a goal was reported `verified` on the strength of one example that did not cover the case the change broke. Make the reports say how many outcome checks stand behind a `verified` verdict, and warn when it is fewer than two.

An outcome check is a check of the requested behaviour. The test gate is not one.

Where the code is:

- crates/swarm-queue/src/pr.rs: `verification` builds a `Verification` (candidate, verdict, evidence, unresolved). It has two paths. For a run with a goal handoff it lists the handoff's `checks`; each has a `name`, a `status` (`passed`, `failed` or `pending`) and may have `preserve: true`. For any other run it counts `covered`, the tasks whose acceptance command passed on the final commit, and it computes `merge_passed` and `branch_passed` for the final check. `verdict_for` returns only the verdict text; with a handoff it returns early through `crate::goal_session::verdict`. `PrReport` carries `goal_verdict`, and the report body prints the line `**Goal verdict** · <verdict>`.
- crates/swarm-queue/src/inspection.rs: each inspected run has `goal_verdict`, set from `crate::pr::verdict_for(dir, handoff.as_ref())`. The text output prints `Goal verdict · <verdict>` and `json()` writes the key `goal_verdict`.

The number to report, `outcome_checks_passed`:

- For a run with a goal handoff: the number of entries in the handoff's `checks` whose `status` is `passed` and whose `preserve` is not `true`.
- For any other run: `covered`, plus one if `merge_passed` or `branch_passed` is true.

What to do:

1. In pr.rs, add `outcome_checks: usize` to `Verification` and fill it on both paths as defined above.
2. In pr.rs, add `pub(crate) fn verdict_and_checks_for(run_dir: &Path, handoff: Option<&JsonVal>) -> (&'static str, usize)`. Make `verdict_for` call it and return the first value, so the other callers of `verdict_for` do not change.
3. Add `pub outcome_checks_passed: usize` to `PrReport`. In the report body, directly after the `**Goal verdict**` line and only when the verdict is `verified`, print `Verified by <n> outcome check(s) on the final commit.` When the verdict is `verified` and `<n>` is less than 2, also print this line: `Fewer than two outcome checks back this verdict. It proves those checks, not the rest of the goal.`
4. In inspection.rs, add `outcome_checks_passed: usize` to the run, set it from `verdict_and_checks_for`, write it in `json()` under the key `outcome_checks_passed`, and print the same two lines after `Goal verdict ·` in the text output under the same conditions.
5. Do not change how the verdict itself is decided.

Tests. Put `outcome_checks` in the name of every test you add:

- In the `tests` module of pr.rs, which already has fixtures that reach `verified`: a run verified by one task's acceptance command reports `outcome_checks_passed == 1` and its body contains `Fewer than two outcome checks`; a run with two such tasks reports 2 and its body does not contain that sentence; an `unverified` run's body contains neither new line.
- In inspection.rs or pr.rs, wherever the existing tests read `goal_verdict` from an inspection: the JSON of a verified run has `outcome_checks_passed`.

If a test under a `tests/` directory compares the report text exactly, update the expected text. Do not delete an assertion from a file under `tests/`: the queue rejects a change that removes more assertions from a test file than it adds.

Documentation:

- README.md, the paragraph that starts "`swarm inspect`, `swarm next`, `swarm pr` and MCP `swarm_status` report `goal_verdict`": add that `swarm inspect` and `swarm pr` also report `outcome_checks_passed`, the number of outcome checks behind a verified verdict, and warn when it is below two.
- docs/local-review.md, the list under "How to read the answer", the item about `goal_verdict`: add one sentence saying the same.
- CHANGELOG.md: one line in the "Added" list under "Unreleased".

Follow the conventions in the repository instructions file (zero external crates). Do not edit crates/swarm-queue/src/mcp.rs. Do not edit crates/swarm-queue/src/viz.rs. Do not edit crates/swarm-queue/src/dashboard.rs. Other agents are changing those files. Do not run the whole test suite yourself: the merge queue runs it. Run `cargo test --locked -p swarm-queue --lib outcome_checks` and `cargo test --locked -p swarm-queue --lib pr::`, then `cargo clippy --all-targets --locked -- -D warnings`, then `cargo fmt --all` as the last command before `sh .swarm/accept`. Keep the change small and focused on this task; other agents are changing CHANGELOG.md and README.md at the same time, so do not reformat or reorder text you are not changing.
