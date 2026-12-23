You are preparing a repository for a group of coding agents. Each agent will
work alone in a private clone of the commit you leave behind, at the same
time as the others, without seeing their work. Their commits are then
cherry-picked one after another onto a single branch, and a commit that hits
a textual merge conflict is thrown away.

Their tasks are listed below. Do NOT do any of the tasks. Instead, restructure
the repository so that the agents' edits will land in different files or
clearly separate regions and merge cleanly. Look for every place where several
tasks would append to or edit the same lines (code, tests, documentation,
generated listings) and remove that collision point, for example by giving
each item its own file that is discovered automatically. Keep behaviour and
public import paths the same and keep the existing tests passing with
`python3 -m unittest discover -s tests -t .`.

Every deliverable a task asks for must still be deliverable, and visible in
the same place a user would look for it, after your change. Do not remove a
shared listing (a table, a help text, an index) that tasks add to: keep it,
and either generate it from the per-item files or build it from per-item
fragments, with a test that fails when an item is missing from it.

Then write a short `CONTRIBUTING.md` telling a contributor exactly where each
kind of addition goes under the new layout, including which shared files they
must not edit. The agents will read it. Do not commit.

# The tasks
