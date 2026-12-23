The files in `tasks/` are tasks that several coding agents will do at the same
time, each in a private copy of the repository in `repo/`. None of them can
see the others' work, and their changes are merged afterwards.

A task that removes, renames, or changes the signature or meaning of something
that already exists breaks the other agents' work: they keep using the old
thing, and the merged result fails. Find every task like that. Replace each
one with two tasks:

1. An **expand** task, which overwrites the original file in `tasks/`. It adds
   the new thing next to the old one. The old one keeps working exactly as
   before, and existing callers and tests are left alone. It must be safe to
   merge with every other task in any order.
2. A **contract** task, written to `contract/` under the same file name. It
   runs alone, later, after every other task has landed. It moves every
   remaining use of the old thing to the new one, including uses the other
   tasks added, removes the old thing, and carries every completion
   requirement of the original task.

Keep the wording and the closing instructions of the original tasks. Leave
tasks that only add things unchanged. Do not edit anything in `repo/`.
