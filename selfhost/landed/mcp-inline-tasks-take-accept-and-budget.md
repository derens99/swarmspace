---
name: mcp-inline-tasks-take-accept-and-budget
accept: cargo test --locked -p swarm-queue --lib inline_task_accept 2>&1 | grep -q 'test result: ok. [1-9]' && grep -q 'budget_usd' plugins/codex/README.md && grep -q 'budget_usd' plugins/antigravity/README.md
---
The MCP tools `swarm_start` and `swarm_plan` take tasks as file paths or as inline objects. An inline object can carry `name`, `prompt`, `depends_on`, and for `swarm_start` also `allow_test_changes`, `model` and `runner`. It cannot carry an acceptance command or a per-task budget. A caller who wants either has to write YAML frontmatter by hand inside the `prompt` string. Without an acceptance command a run's `goal_verdict` stays `unverified`, so people who start runs from an editor plugin rarely get a verified result. Add `accept` and `budget_usd` as fields of an inline task.

Where the code is, all in crates/swarm-queue/src/mcp.rs:

- `render_task_file` turns one inline task into the text of a task file. It reads `depends_on`, `allow_test_changes`, `model` and `runner`, computes `has_meta`, and writes one frontmatter line per field. When the prompt already starts with frontmatter it keeps those lines and adds its own.
- `frontmatter_value` validates a one-word value. It refuses quotes, commas and brackets, so it cannot be used for a shell command.
- `write_task_files` calls `render_task_file` for each inline task.
- The tool list is a JSON string. The entries named `swarm_start` and `swarm_plan` each describe the inline task object under `inputSchema.properties.tasks`.
- The test `swarm_start_writes_frontmatter_that_dag_parses` shows how to check the result with `crate::dag::load_task_metas`.

The reader is the function `parse_task_frontmatter`. It fills `TaskMeta.accept` and `TaskMeta.budget_usd`. Read how it parses `accept:` (it drops one wrapping pair of quotes in some cases) and `budget_usd:` (a finite number that is not negative). Do not edit crates/swarm-queue/src/dag.rs.

What to do:

1. In `render_task_file`, read an optional `accept` field. It must be a string. Trim it. Treat an empty string like a missing field. Refuse a value that contains a newline or any other control character, with an error that names the task and the `accept` field. Otherwise write the line `accept: <command>` into the frontmatter. Then confirm the command survives: the text that `parse_task_frontmatter` reads back from the rendered task file must equal the trimmed command exactly. If it does not, return an error that names the task and says the command cannot be written as one frontmatter line, so the caller should pass a task file instead.
2. In `render_task_file`, read an optional `budget_usd` field. It must be a JSON number that is finite and not negative; refuse anything else with an error that names the task and the `budget_usd` field. Write the line `budget_usd: <number>`.
3. If the prompt's own frontmatter already sets `accept` and the object has an `accept` field too, return an error that names the task and the field. Do the same for `budget_usd`. Do not pick one silently.
4. Both fields count as metadata: include them in `has_meta`, so a task that has only `accept` still gets frontmatter.
5. In the tool list, add `accept` (string) and `budget_usd` (number) to the inline task object of both `swarm_start` and `swarm_plan`, and to the `description` text of `tasks` in both. The description of `accept` must say: it is one shell line, the coordinator runs it in the integration checkout after the test gate, the task lands only if it exits 0, and it is started through `gate_wrapper` when one is set, the same as `test_cmd`.

Tests, in the `tests` module of mcp.rs. Put `inline_task_accept` in the name of every test you add:

- An inline task with `accept` set to `cargo test -p api 2>&1 | grep -q 'ok. [1-9]' && test -f "a b.txt"` and `budget_usd` set to `1.5` is read back by `crate::dag::load_task_metas` with exactly that command and `Some(1.5)`.
- A task with only `accept` (no dependencies, not depended on) still gets frontmatter and reads back with the command.
- `accept` with a newline inside is refused, and the error text contains the task name and `accept`.
- A negative `budget_usd` and a `budget_usd` given as a string are refused, and the error text contains `budget_usd`.
- A prompt whose own frontmatter has `accept:` plus an `accept` field on the object is refused.
- The tool list text contains `budget_usd` in both the `swarm_start` and the `swarm_plan` entry.

Documentation. Say that inline tasks accept `accept` and `budget_usd` in each of these places, next to the existing list of inline task fields:

- README.md, in the MCP section, the sentence that starts "Inline tasks for `swarm_start` also accept".
- plugins/codex/README.md and plugins/antigravity/README.md, the sentence that starts "For `swarm_plan` and `swarm_start`".
- plugins/claude-code/skills/swarmspace/SKILL.md, the line that lists the inline task fields in braces. After editing it run `sh scripts/sync-plugin-skills.sh`, which updates the other copies of the skill.
- CHANGELOG.md: one line in the "Added" list under "Unreleased".

Follow the conventions in the repository instructions file (zero external crates; every error names the value that was wrong). Do not edit crates/swarm-queue/src/pr.rs. Do not edit crates/swarm-queue/src/inspection.rs. Do not edit crates/swarm-queue/src/viz.rs. Do not edit crates/swarm-queue/src/dashboard.rs. Other agents are changing those files. Do not run the whole test suite yourself: the merge queue runs it. Run `cargo test --locked -p swarm-queue --lib inline_task_accept`, then `cargo clippy --all-targets --locked -- -D warnings`, then `cargo fmt --all` as the last command before `sh .swarm/accept`. Keep the change small and focused on this task; other agents are changing CHANGELOG.md and README.md at the same time, so do not reformat or reorder text you are not changing.
