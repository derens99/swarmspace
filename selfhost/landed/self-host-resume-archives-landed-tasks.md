---
name: self-host-resume-archives-landed-tasks
accept: sh -n scripts/self-host.sh && test "$(SWARM_BIN=true sh scripts/self-host.sh --resume /nonexistent-run-dir 2>&1 | grep -c '/nonexistent-run-dir')" -ge 1 && grep -q -- '--resume' docs/self-hosting.md
---
`scripts/self-host.sh` moves task files from `selfhost/backlog/` to `selfhost/landed/` only when the first `swarm run` lands everything. Both self-hosted batches so far needed `swarm resume` to finish, and after each one the task files were moved and committed by hand. Give the script a `--resume` mode that does the retry and the archiving.

Where the code is:

- scripts/self-host.sh: POSIX `sh`. `--plan` is handled near the top; the disk preflight, the `main` and clean-checkout checks and the archive loop come later. On a failed run it prints the `swarm resume <run-dir>` command for the person to run.
- A run directory has `run-manifest.tsv`: tab-separated lines, one `task<TAB><absolute path of a task file>` line per task the run was started with.
- docs/self-hosting.md: "Commands" and "After a run" describe the script.

What to do:

1. Accept `sh scripts/self-host.sh --resume <run-dir>`. Check the argument first, before the disk preflight and before anything else that can fail: with no `<run-dir>`, stop with exit status 2 and a message that names `--resume` and says a run directory is needed; when `<run-dir>` is not a directory or has no `run-manifest.tsv`, stop with exit status 2 and a message that names the path given. Use the script's `die` for both.
2. `--resume` then needs what a real run needs: the `swarm` executable, `swarm.toml`, the disk preflight, a checkout on `main` and a clean checkout. It does not need the Claude Code executable check, the gate-sandbox setting or any task file argument: `swarm resume` restores the saved run options.
3. Run `"$SWARM" resume "<run-dir>"`. When it exits nonzero, print one line to standard error that gives the status and says nothing was archived, then exit with that status.
4. When it exits 0, archive: for every `task` line in `<run-dir>/run-manifest.tsv` whose path is a file directly in `$ROOT/selfhost/backlog/` and still exists, `git mv` it to `selfhost/landed/`, then make one commit with the message `Archive N landed self-host task(s) from run <basename of run-dir>`. If no file was moved, make no commit. Finish with the same kind of "done" line the normal path prints.
5. Put the archive step in a shell function and use it from both the normal path and `--resume`, so there is one copy. The normal path must keep archiving exactly the files it archives today, with the same commit message.
6. When a normal run fails, the script prints how to retry. Change that hint to the new command, `sh scripts/self-host.sh --resume <run-dir>`.
7. Update the usage comment at the top of the script and docs/self-hosting.md: add `--resume` to "Commands", and in "After a run" replace the advice to run `swarm resume` by hand with the new command, saying that it archives the task files when the retry lands everything and that the directory to pass is the original run directory.

Add one line directly under the `### Changed` heading of the Unreleased section in CHANGELOG.md.

Do not run a real resume to try this out: it would start workers. Check your work with `sh -n scripts/self-host.sh`, the two error cases from step 1, and `sh .swarm/accept`. Another task is adding Rust tests for the script's existing behaviour, so do not change what the script does without `--resume` beyond the hint in step 6. Keep the script POSIX `sh` (no arrays, no `[[`, no `local`). Follow the conventions in the repository instructions file (every error names what was wrong). Do not run the whole test suite yourself: the merge queue runs it. Other agents are changing CHANGELOG.md and docs/self-hosting.md at the same time, so do not reformat or reorder text you are not changing.
