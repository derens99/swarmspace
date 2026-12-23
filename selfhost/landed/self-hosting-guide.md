---
name: self-hosting-guide
accept: test -f docs/self-hosting.md && grep -q 'scripts/self-host.sh' docs/self-hosting.md && grep -q 'docs/self-hosting.md' README.md && grep -q 'self-hosting.md' AGENTS.md && grep -q 'selfhost/' AGENTS.md
---
Documentation only; change no Rust code and no script.

Swarmspace is developed with Swarmspace: `scripts/self-host.sh` runs the task files in `selfhost/backlog/` as one `swarm run` on this repository, using the gate configured in `swarm.toml`, and merges into local `main` when every task lands. There is no guide for it. Write `docs/self-hosting.md` and link it.

Read `scripts/self-host.sh`, `swarm.toml`, the task files in `selfhost/backlog/` (they are examples of the format, including this one) and the "Worker assists" and "Profiles & Automated Lifecycle" sections of README.md first. State only what those files show; do not invent flags, numbers or results.

`docs/self-hosting.md` must cover, in this order and in plain short paragraphs:

1. What it is and the one command for each step: preview (`sh scripts/self-host.sh --plan`), run (`sh scripts/self-host.sh`), watch (`swarm viz <run-dir> --serve`), and what the script does on success (merge into local `main`, move the task files to `selfhost/landed/`, one commit, no push).
2. Before a run: clean checkout on `main`, task files committed, the installed `swarm` is used and why (the script's own comment says why), and how to reinstall it from the current source afterwards (`sh scripts/install.sh --from-source`).
3. Writing a task file: the frontmatter keys that exist (see README.md "Task frontmatter"), one task per independently landable change, name it after the behaviour, name the files and functions involved, say what tests to add, say which documentation to update, and tell the worker not to run the whole suite. Every task gets an `accept:` command. Explain what makes a good one, using the backlog files as examples: one line; works on files on disk before anything is committed; proves the behaviour rather than the existence of a file (for example it runs a named test and checks that at least one test ran); cheap enough to run before the gate.
4. What the run does: the options the script passes to `swarm run`, each with one sentence on why it is there, and what comes from `swarm.toml` instead. Take the list from the script.
5. After a run: review each landed commit with `git log --stat`, rerun the three commands from AGENTS.md "Verify", and fix by hand anything the gate could not see. When a run exits nonzero: `swarm next . --run <run-dir>` to see why and `swarm resume <run-dir>` to retry what did not land; `swarm rollback` and the rollback ref printed on the `# merged` line to undo a merge.
6. Limits: workers are not sandboxed by this script's runner beyond its tool allowlist; the gate runs worker-written test code with your permissions unless a gate wrapper is configured; do not run a second test suite on the machine while a run is in progress (AGENTS.md says why); environment variables the script reads, as a table.

Link it: add `docs/self-hosting.md` to the links in the "Develop" section of README.md with one sentence; in AGENTS.md add `selfhost/` (backlog and landed task files) and `scripts/self-host.sh` to "Layout" and add `docs/self-hosting.md` to the list under "Update when behaviour changes"; add one sentence with the link to CONTRIBUTING.md where it describes how changes are made.

Check your work with `sh .swarm/accept`. Do not run the test suite: the merge queue runs it. Add one line under "Unreleased / Added" in CHANGELOG.md. Keep the change small and focused on this task; other agents are changing nearby files (README.md, CHANGELOG.md, AGENTS.md) at the same time, so do not reformat or reorder text you are not changing.
