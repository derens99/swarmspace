---
name: pr-inspect-salvage-and-repair
accept: cargo test --locked -p swarm-queue --lib salvage_and_repair_visibility 2>&1 | grep -q 'test result: ok. [1-9]'
---

Surface component-level salvage (`resolution == "salvaged"` and dropped
component details) and multi-worker repair summaries in `swarm pr` and
`swarm inspect` / `swarm next`.

Edit ONLY `crates/swarm-queue/src/pr.rs` and `crates/swarm-queue/src/inspection.rs`.
Zero external crates.

Requirements:
1. In `crates/swarm-queue/src/pr.rs`:
   - In `TaskBlock` (or alongside `resolution`), preserve `pub detail: String`
     populated from `row.detail` when building task blocks from `results.tsv`.
   - In the PR report summary (next to where `repaired` / `unioned` tasks are
     summarized), report how many landed tasks used component-level salvage
     (`block.resolution == "salvaged"`), and in each salvaged task's section
     include its `detail` (e.g., `- **Salvage:** <detail>`) when non-empty so
     reviewers immediately see which components landed and which were dropped.
   - When `handoff` is present for a goal session whose `run_dir` ends in
     `repair`, include a concise note in the Verification evidence table naming
     how many repair worker tasks ran (`run.rows.len()`) and how many landed
     (`accepted` / `no_changes` / `already_applied`), e.g.
     `Mapped repair workers: 2/2 landed`.
2. In `crates/swarm-queue/src/inspection.rs`:
   - Include `"detail"` in each task row's JSON representation if not already
     present, and include `"salvaged"` count (number of rows with
     `row.resolution == "salvaged"`) in the run inspection summary JSON.
   - In the human-readable inspection / `swarm next` output, when any worker
     has `resolution == "salvaged"` and a non-empty `detail`, display that
     salvage detail line (e.g. `agent-3 salvaged: salvaged 2/3 components; dropped: b.py`)
     so operators immediately see partial component landings without opening
     `results.tsv`.
3. Add deterministic unit tests in `crates/swarm-queue/src/pr.rs` and
   `crates/swarm-queue/src/inspection.rs` whose names contain
   `salvage_and_repair_visibility`, verifying:
   - `pr::render_pr_report` (or the PR builder) surfaces `salvaged` count,
     the dropped component detail on a salvaged row, and repair-worker landing
     counts on a `repair/` goal run directory.
   - `inspection` surfaces the `salvaged` count in JSON and the dropped
     component detail in rendered text.

Do not modify or rename any existing tests. Do not run the full test suite;
run `cargo fmt --all`, `sh .swarm/check`, and `sh .swarm/accept` before `sh .swarm/land`.
