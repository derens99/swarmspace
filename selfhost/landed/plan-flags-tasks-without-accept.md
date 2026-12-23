---
name: plan-flags-tasks-without-accept
accept: cargo test --locked -p swarm-queue without_accept 2>&1 | grep -q 'test result: ok. [1-9]' && cargo test --locked -p swarm-cli without_accept 2>&1 | grep -q 'test result: ok. [1-9]'
---
A task that passes the test gate is not necessarily a task that was done: the only per-task proof is the `accept:` command in its frontmatter (crates/swarm-queue/src/dag.rs, `TaskMeta::accept`). `swarm plan <repo> <task-file>...` (crates/swarm-queue/src/plan.rs, wired in crates/swarm-cli/src/main.rs) previews a run but does not say which tasks have no acceptance check. Make it say so.

- In the text report, after the existing sections, print a section only when at least one task has no `accept:` command: a heading line "Tasks without an acceptance check" followed by one line per such task naming it (the same name the rest of the report uses for the task), and one closing line saying that these tasks land on the test gate alone and that `accept:` in the task's frontmatter adds a check. When every task has one, print nothing extra.
- In `swarm plan --json`, add `"tasks_without_accept"`: an array of those task names, in task order, present (and empty) when every task has a check. Do not rename or reorder existing fields.
- This is advice only: the exit status of `swarm plan` does not change, and nothing in `swarm run` changes.
- The MCP `swarm_plan` tool returns the same JSON or text as the CLI for file tasks; inline tasks (objects with `name` and `prompt`) cannot carry `accept:` and are listed as without one.

Tests, with names that contain `without_accept`: unit tests in plan.rs for a mixed set (one task with `accept:`, one without, one with an empty `accept:`), for the all-covered case (no section, empty array) and for JSON escaping of a task name with a quote; and one test in crates/swarm-cli/tests/plan_and_pr.rs that runs the `swarm` binary on two task files and checks both the text section and the JSON array. A test that starts the `swarm` binary must set SWARM_HOME to a temporary directory, as the neighbouring tests do.

Documentation: describe the section and the JSON field where README.md describes `swarm plan` (the "Planning, dependencies, and budgets" section) and in plugins/claude-code/skills/swarmspace/SKILL.md where `swarm plan` is described, then run `sh scripts/sync-plugin-skills.sh`; mention the field in plugins/*/README.md where `swarm_plan` output is described, if it is.

Follow the conventions in the repository instructions file (zero external crates, errors name what was wrong). Do not run the whole test suite yourself: the merge queue runs it. Run only the tests you touch (`cargo test --locked -p swarm-queue without_accept`, `cargo test --locked -p swarm-cli without_accept`), then `cargo fmt --all` and `cargo clippy --all-targets --locked -- -D warnings`, then `sh .swarm/accept`. Add one line under "Unreleased / Added" in CHANGELOG.md. Keep the change small and focused on this task; other agents are changing nearby files (README.md, CHANGELOG.md, the skill) at the same time, so do not reformat or reorder text you are not changing.
