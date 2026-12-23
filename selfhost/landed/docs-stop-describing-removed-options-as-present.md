---
name: docs-stop-describing-removed-options-as-present
accept: test "$(grep -cE 'witness, cross-audit|tournament workers are killed|writes frozen witnesses|extracts from an auditor|\.swarm/audit-dispute., witnesses' CHANGELOG.md)" -eq 0 && test "$(grep -c 'baton., .--gate-lanes. and .--commutativity-check. need' docs/status.md)" -eq 0 && grep -q 'below the 2.40 that .--gate-lanes. needs' docs/status.md
---
Documentation only; change no Rust code and no script.

`swarm run` no longer has `--tournament`, `--baton`, `--radar`, `--witnesses`, `--commutativity-check`, `--commutativity-probe` or `--cross-audit`. The Unreleased section of CHANGELOG.md has a "Removed" entry that says so, and docs/status.md has a section about it. But a few sentences elsewhere still describe those options as things the current program has. Fix those sentences and nothing else.

Rules for this task:

- Text that reports history stays: the "Removed" entry in CHANGELOG.md, everything under a released version heading (`## [0.2.0]`, `## [0.1.0]`), the section "Options removed" in docs/status.md, sections of docs/status.md that report a dated measurement, the list "Implemented mechanisms" (it already marks the removed ones), and the "Maturity" section of README.md.
- Change only the sentences listed below. Do not reflow paragraphs: keep every line you do not change byte for byte, because other agents are adding lines to CHANGELOG.md at the same time.

In CHANGELOG.md, inside `## [Unreleased]` only:

1. Under "Added", the `--gate-wrapper` entry says "every gate, check, `accept:`, final-check, witness, cross-audit, coverage and commutativity command the queue runs". Make it "every gate, check, `accept:`, final-check and coverage command the queue runs".
2. Under "Changed", the entry that starts "Documentation states the maturity of each feature" lists the removed options as experimental. Rewrite its list so it names only options that still exist: `--batch`, `--gate-lanes`, `--hedge`, `--notes` and `.swarm/spawn` are experimental.
3. Under "Fixed", the entry "`--protect`, `--witnesses`, `--commutativity-check` and `--cross-audit` are now enforced under `--train` and `--batch`" becomes "`--protect` is now enforced under `--train` and `--batch`".
4. Under "Fixed", delete these three entries whole, because they fix options that no release will have: the one that starts "`--tournament` fusion checkouts get a coordinator-owned Git directory", the one that starts "`--cross-audit` no longer writes the test it extracts from an auditor's output", and the one that starts "`--witnesses` no longer writes frozen witnesses".
5. Under "Fixed", the entry that starts "Files the coordinator reads, writes or removes inside a worker or gate checkout" lists "`.swarm/audit-dispute`, witnesses," among the files. Remove those two items from the list and keep the rest of the entry.

In docs/status.md:

6. The paragraph under "Current test count" says "On Debian 12 the stock Git 2.39 is below the 2.40 that `--radar`, `--baton`, `--gate-lanes` and `--commutativity-check` need, so the tests for those options fail there". Make it "On Debian 12 the stock Git 2.39 is below the 2.40 that `--gate-lanes` needs, so the tests for that option fail there". That paragraph is one very long line: change only those words.

Then search README.md, docs/autopilot.md, docs/local-review.md, docs/self-hosting.md, CONTRIBUTING.md, SECURITY.md and plugins/ for the seven option names. If a sentence there presents one as usable, fix it in the same spirit and list it in your final message. If you find none, say so. After editing plugins/claude-code/skills/swarmspace/SKILL.md, run `sh scripts/sync-plugin-skills.sh`.

Do not add a CHANGELOG.md entry for this task.

Do not run the test suite: the merge queue runs it. Run `sh .swarm/accept`, then read your diff with `git diff` and check that every changed line is one this task names.
