---
name: goal-draft-policy
accept: cargo test --locked -p swarm-queue --lib draft_policy_ 2>&1 | grep -q 'test result: ok. [1-9]'
---

Add a read-only `swarm goal "<spec>" [<repo>] --draft-policy [--json]` mode
that uses local BM25 source path ranking (`suggestions.rs`) to emit a starter
external goal policy JSON (with `repository`, `work_paths`, `repair_paths`,
and starter `checks` with `paths`, `example`, `preserve: false`, and
`feedback: true`) for the user to review and save outside the checkout.

Edit ONLY `crates/swarm-queue/src/goal/suggestions.rs`,
`crates/swarm-queue/src/goal.rs`, and `crates/swarm-cli/src/main.rs`.
Zero external crates.

Requirements:
1. In `crates/swarm-queue/src/goal/suggestions.rs`, add:
   `pub fn draft_policy(spec: &str, repo: &Path) -> io::Result<String>`
   and re-export `pub use suggestions::{draft_policy, suggest_paths};` in
   `crates/swarm-queue/src/goal.rs`.
2. Behavior of `draft_policy(spec, repo)`:
   - Strictly read-only: makes no model calls, runs no commands, and writes no
     files anywhere.
   - Resolves `spec` with `resolve_spec(spec)?` and canonicalizes `repo`.
   - Splits `spec` into bullet/numbered/line items if it has 2 or more non-empty
     lines (stripping leading `- `, `* `, `1. `, etc., ignoring blank lines and
     a trailing/leading heading line ending with `:`); otherwise treats the
     whole spec as one item.
   - Indexes tracked source files via the exact same `open_tree` +
     `read_git(repo, &["ls-files", "-z", "--deduplicate"])` + BM25 `Index`
     already in `suggestions.rs`.
   - For each item, derives a short unique slug (`check-1`, `check-2`, ... or
     sanitized slug from item text, matching `policy.rs` valid check-name
     characters) and picks the top ranked file (up to 2 paths if a second path
     scores at least 60% of the top score).
   - Deduplicates all picked paths into `work_paths` and `repair_paths`.
   - Emits valid pretty-formatted JSON containing:
     - `"repository"`: canonical absolute path of `repo`
     - `"timeout_s"`: `1200`
     - `"work_paths"`: picked paths
     - `"repair_paths"`: picked paths
     - `"checks"`: one object per item with `"name"`, `"paths"` (when non-empty),
       `"example"` (single-line trimmed item text), `"command": "TODO: replace with real check command"`,
       `"preserve": false`, `"feedback": true`.
   - Never executes any command; the placeholder command makes clear the user
     must supply real executable checks and save the policy outside the repo.
3. In `crates/swarm-cli/src/main.rs`:
   - Add `--draft-policy` to the `swarm goal` flag table (`USAGE` / help) and
     argument parser (accepting only optional `--json`; refusing `--execute`,
     `--policy`, `--suggest-paths`, or runner args with a clear error naming
     `--draft-policy`).
   - Dispatch to `swarm_queue::goal::draft_policy(&spec, &repo)` and print the
     draft policy JSON to stdout.
4. Add thorough unit tests in `crates/swarm-queue/src/goal/suggestions.rs`
   named starting with `draft_policy_` covering:
   - Multi-line backlog spec produces distinct checks mapped to matching source
     files, populates `work_paths` and `repair_paths`, parses as valid JSON,
     and leaves the repo untouched.
   - Single-line goal produces one check with valid `repository` path.
   - Repo with no matching source files still emits valid JSON with empty
     `work_paths` without panicking.

Do not modify or rename any existing tests. Do not run the full test suite;
run `cargo fmt --all`, `sh .swarm/check`, and `sh .swarm/accept` before `sh .swarm/land`.
