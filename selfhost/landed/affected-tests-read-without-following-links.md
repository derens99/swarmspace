---
name: affected-tests-read-without-following-links
accept: cargo test --locked -p swarm-queue --lib affected::tests::symlinked 2>&1 | grep -q 'test result: ok. [1-9]' && test "$(grep -c 'fs::read_to_string' crates/swarm-queue/src/affected.rs)" -eq 0
---
With `--affected-tests`, the coordinator reads Cargo manifests and probes for files inside a gate checkout to choose which tests to run. A gate checkout holds worker-written files, and a worker can plant a symbolic link or a FIFO there. crates/swarm-queue/src/affected.rs reads through whatever it finds: `fs::read_to_string(repo.join("Cargo.toml"))` follows a link out of the checkout and would wait forever on a FIFO. The repository's rule is that files in a worker or gate checkout are read only through the no-follow helpers. docs/status.md lists this under "Not closed". Close it for this file.

Where the code is:

- crates/swarm-queue/src/affected.rs: `select_affected_test_cmd(repo, changed_files, cmd)` is the entry point and `repo` is the gate checkout. `load_workspace` reads the root `Cargo.toml` and each member's `Cargo.toml` with `fs::read_to_string`. `expand_member` lists a directory with `fs::read_dir` and probes `Cargo.toml` with `is_file()`. `load_workspace`, `select_cargo`, `retarget`, `select_python` and `select_js` probe paths with `repo.join(..).is_file()` or `.exists()`.
- crates/swarm-queue/src/worker_git.rs: `read_tree_file(tree, relative, max)` returns the bytes of a regular file inside the checkout, reaching it one path component at a time and never through a symbolic link; a link, a FIFO or a device is an error. crates/swarm-queue/src/hedge.rs has a caller to copy.

What to do:

1. Read both kinds of manifest with `crate::worker_git::read_tree_file` and a named size limit (a constant in affected.rs, 4 MiB), then convert to text with `String::from_utf8`. Keep the existing error strings (`no root Cargo.toml`, `cannot read manifest of member '<dir>'`): a manifest that is a link, is not UTF-8 or is too large is treated like a missing one, and the caller falls back to the full test command as it does today.
2. Add two private helpers in affected.rs, `is_tree_file(repo, relative) -> bool` and `is_tree_dir(repo, relative) -> bool`. Each walks `relative` one component at a time from `repo` with `fs::symlink_metadata` and is true only when every component on the way is a real directory and the last one is a regular file (or a real directory). A `..` component or an absolute path gives false. Replace every `repo.join(..).is_file()` and `repo.join(..).exists()` probe in the non-test code with them; where the code used `exists()`, accept a regular file or a real directory.
3. In `expand_member`, list the directory only when `is_tree_dir` says it is real, and use `is_tree_file` for the `Cargo.toml` probe of each entry.
4. Add unit tests to the `tests` module of affected.rs whose names start with `symlinked`. Use the temporary-directory fixture already in that module and `std::os::unix::fs::symlink`. At least: (a) a workspace whose root `Cargo.toml` is a symbolic link to a valid manifest outside the checkout is not narrowed, and the selection is the full command; (b) a workspace where one member's `Cargo.toml` is a symbolic link to a valid manifest elsewhere is not narrowed; (c) the same workspace with real files is still narrowed, so the tests prove the link is the cause. Check how the existing tests in that module tell a narrowed selection from a fallback and assert the same way.
5. Documentation. Add one line directly under the `### Fixed` heading of the Unreleased section in CHANGELOG.md. Do not edit docs/status.md: its "Not closed" sentence is being updated separately.

The accept check counts `fs::read_to_string` in the whole file, tests included: in tests, write and read files with `fs::write` and `fs::read`.

Follow the conventions in the repository instructions file (zero external crates). Do not run the whole test suite yourself: the merge queue runs it. Run `cargo test --locked -p swarm-queue --lib affected::`, then `cargo fmt --all` and `cargo clippy --all-targets --locked -- -D warnings`, then `sh .swarm/accept`. Keep the change small and focused on this task; other agents are changing CHANGELOG.md at the same time, so do not reformat or reorder text you are not changing.
