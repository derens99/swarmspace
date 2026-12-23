---
name: security-and-self-hosting-docs-match-the-code
accept: grep -q 'selfhost/landed/broker-tests-ignore-ambient-lease.md' docs/self-hosting.md && ! grep -q 'selfhost/backlog/broker-tests-ignore-ambient-lease.md' docs/self-hosting.md && test "$(grep -c 'allow_test_changes' docs/self-hosting.md)" -ge 2 && ! grep -q 'follow symlinks, as the' SECURITY.md && ! grep -q 'fusion' SECURITY.md && grep -q 'O_NOFOLLOW' SECURITY.md
---
Two documents describe things the code no longer does. Correct them. This task changes documentation only: do not edit any file under `crates/` or `scripts/`.

SECURITY.md

1. One sentence in the list of what is read without following symbolic links says the opposite of the code. It reads: "reads of the project's own files in a gate checkout (manifests for `--affected-tests`, coverage reports and sources for `--protect-mode`) follow symlinks, as the project's tools do". Both readers were changed to the no-follow helpers. Confirm it before you write: `grep -c 'fs::read_to_string' crates/swarm-queue/src/affected.rs crates/swarm-queue/src/protect.rs` must print 0 for both files, and both must call `read_tree_file`. If either is not true, stop, change nothing, and say what you found in your final message.

   Replace that clause so it says what is true now: the manifests that `--affected-tests` reads, and the coverage reports and source files that `--protect-mode` reads, are opened through the same no-follow helpers, so a symbolic link or a FIFO planted there is an error and is not followed. One thing still goes by path, and the text must say so: `--affected-tests` lists a directory in the checkout by path, with `fs::read_dir`, to find out whether a file exists. Keep the rest of the sentence, about agent directories and about copying a checkout, as it is.

2. The sentence about what the gate wrapper is not applied to lists the runners as "the worker, repair, rescue, fusion, audit and planner command lines". The fusion and audit runners were removed with the options that used them. Change the list to "the worker, repair, rescue and planner command lines".

docs/self-hosting.md

3. In "Writing a task file", the example link points at `../selfhost/backlog/broker-tests-ignore-ambient-lease.md`. That task landed and its file moved. Point the link and its text at the same file name under `selfhost/landed/`, and change the words before it from "The backlog files follow this shape" to "The task files follow this shape", because the example is no longer in the backlog.

4. In the same section, the sentence that lists the frontmatter keys says they are `name`, `depends_on`, `model`, `runner`, `budget_usd` and `accept`. Add `allow_test_changes` to that list. The key is already explained further down the page; do not repeat the explanation.

Check your work: every relative link you touched must name a file that exists (`ls` it). Then run `sh .swarm/accept`.

Keep the wrapping and the wording of the lines you do not change. Do not run the test suite: the merge queue runs it. Other agents are changing other files at the same time, so change only SECURITY.md and docs/self-hosting.md.
