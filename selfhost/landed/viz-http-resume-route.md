---
name: viz-http-resume-route
accept: cargo test --locked -p swarm-queue api_resume 2>&1 | grep -q 'test result: ok. [1-9]' && grep -q 'POST /api/resume' README.md
---
`swarm viz <run-dir> --serve` (crates/swarm-queue/src/viz.rs) has HTTP routes for diff, worker, merge, rollback, kill and rescue, but none to resume a run; README.md says "There is no HTTP resume route, so use `swarm resume` for that." Add `POST /api/resume`.

Behaviour:
- It is routed in `handle_http_client` next to `/api/merge`, with the same token, origin and content-type requirements as the other POST routes, and it is added to the list of known paths that answer 405 for the wrong method.
- It takes no required body fields. It loads the run manifest and the pending tasks the same way the MCP `swarm_resume` tool does (crates/swarm-queue/src/mcp.rs, the `"swarm_resume"` arm: `load_run_manifest`, `pending_tasks_for_resume`). If the manifest cannot be loaded or nothing is pending, it answers `409 Conflict` with a JSON error that names the run directory and says why (for example "nothing to resume").
- Otherwise it starts `swarm resume <run-dir>` as a detached child, exactly as the MCP tool does (same way of finding the executable, same stdio handling, same trailing-slash handling of the run directory), and answers `200 OK` with JSON `{"resumed":true,"run_dir":"<run-dir>-resume","branch":"<branch>-resume","pending":<n>}`.
- Put the decision (manifest and pending tasks in, either an error or the resume directory, branch and count out) in a small function that does not spawn anything, so it can be unit-tested, and keep the spawn in a thin caller. Share code with mcp.rs where that is a small change; do not restructure mcp.rs.

Tests, in the existing test module of viz.rs, with names that contain `api_resume`: the route refuses a request without the token like the other POST routes; a finished run with nothing pending answers 409 and names the run directory; the decision function returns `<run-dir>-resume` and `<branch>-resume` and the right count for a manifest with pending tasks; `GET /api/resume` answers 405. No test may start a real `swarm resume` process.

Documentation: add a `POST /api/resume` row to the HTTP route table in README.md and replace the sentence that says there is no HTTP resume route; remove "Add an HTTP resume route to `swarm viz --serve`" from the Control plane row of docs/status.md (write "None recorded." if the cell would be empty); mention the route wherever plugins/*/README.md list the viz HTTP routes, if they do.

Follow the conventions in the repository instructions file (zero external crates, errors name what was wrong). Do not run the whole test suite yourself: the merge queue runs it. Run only the tests you touch (`cargo test --locked -p swarm-queue api_resume`), then `cargo fmt --all` and `cargo clippy --all-targets --locked -- -D warnings`, then `sh .swarm/accept`. Add one line under "Unreleased / Added" in CHANGELOG.md. Keep the change small and focused on this task; other agents are changing nearby files (README.md, CHANGELOG.md, docs/status.md) at the same time, so do not reformat or reorder text you are not changing.
