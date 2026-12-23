---
name: coverage-reads-without-following-links
accept: cargo test --locked -p swarm-queue --lib protect::tests::symlinked 2>&1 | grep -q 'test result: ok. [1-9]' && test "$(grep -c 'fs::read_to_string' crates/swarm-queue/src/protect.rs)" -eq 0 && test "$(grep -cE 'fn (parse_coverage_file|mark_superseded)\(' crates/swarm-queue/src/protect.rs)" -eq 0
---
The test-protection code reads source files and coverage reports inside a gate checkout, and coverage output that test code was asked to write. A gate checkout holds worker-written files, and a worker can plant a symbolic link or a FIFO there. crates/swarm-queue/src/protect.rs reads all of these with `fs::read_to_string`, which follows a link out of the checkout and would wait forever on a FIFO. The repository's rule is that files in a worker or gate checkout are read only through the no-follow helpers. docs/status.md lists this under "Not closed". Close it for this file.

Where the code is. protect.rs has eight `fs::read_to_string` calls outside its tests:

- In a gate checkout, by a path relative to it: `check_non_erosion` reads `candidate_tree.join(rel_path)`; `parse_go_coverprofile` reads `repo.join("go.mod")`; `collect_line_coverage_with_timeout` reads pre-generated reports with `repo.join(path)` (`lcov.info`, `coverage/lcov.info` and so on).
- In a scratch directory the coordinator made, at a path it handed to the test command: `collect_python_line_coverage_with_timeout` reads `cov_out` (`hits.txt`) after an `is_file()` probe, `collect_go_coverage` reads `profile` (`coverage.out`), `collect_rust_coverage` reads `report` (`llvm-cov.json`), and the strict counterfactual check reads `log_path` (`test.log`).
- `parse_coverage_file` reads a path it is given. Nothing calls this function.

Helpers to use:

- `crate::worker_git::read_tree_file(tree, relative, max)`: the bytes of a regular file inside a checkout, reached one path component at a time and never through a symbolic link; a link, a FIFO or a device is an error. crates/swarm-queue/src/hedge.rs has a caller to copy.
- `crate::worker_git::read_text_no_follow(path)`: the text of a regular file at a path outside a checkout, refusing a symbolic link or FIFO at its end. crates/swarm-queue/src/run/report.rs has a caller to copy.

What to do:

1. Replace the three checkout reads with `read_tree_file` and named size limits (constants in protect.rs: 16 MiB for a source file and `go.mod`, 256 MiB for a coverage report), converting to text with `String::from_utf8`. Keep what each caller does on failure: `check_non_erosion` reports the file as deleted, `parse_go_coverprofile` goes on with no module name, and the report search tries the next candidate.
2. Replace the four scratch-directory reads with `read_text_no_follow`. Keep what each does on failure. For `cov_out`, drop the `is_file()` probe and treat a file that does not exist as no coverage (an empty map), as now; any other read error is returned.
3. Delete `parse_coverage_file`: it has no caller. Delete `mark_superseded` too (search the workspace for callers first; there are none). If a helper or an import is left unused by the deletions, delete that as well. If you find a caller of either, keep the function, make it use the helpers above, and say so in your final message.
4. Add unit tests to the `tests` module of protect.rs whose names start with `symlinked`. Use the temporary-directory helpers already in that module and `std::os::unix::fs::symlink`. At least: (a) `check_non_erosion` on a candidate tree where a recorded file has been replaced by a symbolic link to an identical file outside the tree reports that file as deleted; (b) `parse_go_coverprofile` with `go.mod` replaced by a symbolic link to a real `go.mod` elsewhere behaves as it does when `go.mod` is missing; (c) a pre-generated `lcov.info` that is a symbolic link to a valid report outside the checkout is not used, and the same report as a real file is. For (c), call the smallest function that does the search; if the search is only reachable through `collect_line_coverage_with_timeout`, move the search into a private function and test that.
5. Documentation. Add one line directly under the `### Fixed` heading of the Unreleased section in CHANGELOG.md. Do not edit docs/status.md: its "Not closed" sentence is being updated separately.

The accept check counts `fs::read_to_string` in the whole file, tests included: in tests, write and read files with `fs::write` and `fs::read`.

Follow the conventions in the repository instructions file (zero external crates). Do not run the whole test suite yourself: the merge queue runs it. Run `cargo test --locked -p swarm-queue --lib protect::`, then `cargo fmt --all` and `cargo clippy --all-targets --locked -- -D warnings`, then `sh .swarm/accept`. Keep the change small and focused on this task; other agents are changing CHANGELOG.md at the same time, so do not reformat or reorder text you are not changing.
