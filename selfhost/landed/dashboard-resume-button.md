---
name: dashboard-resume-button
accept: cargo test --locked -p swarm-queue --lib resume_button 2>&1 | grep -q 'test result: ok. [1-9]' && grep -q 'id="resume-btn"' crates/swarm-queue/src/viz.rs
---
`swarm viz <run-dir> --serve` serves a page with buttons for Merge, Rollback, Kill and Rescue. The server also has `POST /api/resume`, which starts `swarm resume` for the run's pending tasks, but the page has no button for it: the only way to use the route is `curl`. Add a Resume button.

Where the code is:

- crates/swarm-queue/src/viz.rs holds the page in `VIZ_HTML_TEMPLATE`. The header has `<div id="run-actions">` with `merge-btn` and `rollback-btn`. In the script, `ACTION_LABELS` names each action, `renderRunActions` shows or hides the two run buttons from `DATA.dashboard`, and `runAction` arms a button on the first click, posts to `/api/<action>` on the second click and shows a toast. The click listener at the end of that block calls `runAction(action, "")` for a button with no `data-target`.
- In the same file, `plan_resume` decides whether a run can resume, and `api_resume` answers with JSON that has `resumed`, `run_dir` (the directory the resumed run writes into), `branch` and `pending` (a count).
- crates/swarm-queue/src/dashboard.rs builds the `dashboard` object of the page data. It already computes `running` and `can_merge` there.

What to do:

1. In dashboard.rs, add a boolean `can_resume` to the `dashboard` object, next to `can_merge`. It is true when the run is not running and at least one task is pending. Use the same two calls `plan_resume` uses, `load_run_manifest` and `pending_tasks_for_resume`. If either fails, the value is false. Do not start anything from here.
2. In `VIZ_HTML_TEMPLATE`, add `<button id="resume-btn" data-action="resume">Resume run</button>` inside `run-actions`, after the rollback button.
3. In the script: add `resume: "Resume run"` to `ACTION_LABELS`. In `renderRunActions`, compute `canResume` from `d?.can_resume` and `!d.running`, include it in the test that hides the whole `run-actions` block, and handle the resume button in the same loop as merge and rollback so it gets the same arming, disabling and `Confirm resume?` text. In `runAction`, after a successful resume show the toast `Resuming <pending> task(s) in <run_dir>` from the reply.
4. Keep the existing behaviour: the buttons appear only under `--serve` (`__LIVE_SERVE__`), and an exported file shows none.

Tests, in the `tests` module of viz.rs, using the existing helpers `http_fixture`, `finished_run`, `get` and `post`. Put `resume_button` in the name of every test you add:

- The page served at `/` contains `id="resume-btn"` and `data-action="resume"`.
- `/data.json` for a run with pending tasks contains `"can_resume":true`. The existing test `api_resume_plan_names_resume_dir_branch_and_pending_count` shows how to give a fixture pending tasks.
- `/data.json` for a run from `finished_run` contains `"can_resume":false`.

There is no JavaScript runtime in the tests, so the script change is checked by reading it. Read your edited script once more before you finish and confirm every name you use is defined.

Documentation:

- README.md, in the `swarm viz --serve` section near the table of routes: say the page has a Resume button that appears when the run has stopped with tasks still pending, and that it needs two clicks like the other buttons.
- CHANGELOG.md: one line in the "Added" list under "Unreleased".

Follow the conventions in the repository instructions file (zero external crates). Do not edit crates/swarm-queue/src/mcp.rs. Do not edit crates/swarm-queue/src/pr.rs. Do not edit crates/swarm-queue/src/inspection.rs. Other agents are changing those files. Do not run the whole test suite yourself: the merge queue runs it. Run `cargo test --locked -p swarm-queue --lib resume_button`, then `cargo clippy --all-targets --locked -- -D warnings`, then `cargo fmt --all` as the last command before `sh .swarm/accept`. Keep the change small and focused on this task; other agents are changing CHANGELOG.md and README.md at the same time, so do not reformat or reorder text you are not changing.
