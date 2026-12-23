# Five-project reference rehearsal

All 15 trials finished with the same Git tree as the corresponding combined
upstream changes. Every workflow recovered the deliberately missing first
issue on all five projects. On Marshmallow, the queue blocked the required
constant fix until its prerequisite succeeded on retry. The scripted
parallel workflow also deferred it. Solo's first combined patch could not
apply without the prerequisite, so its retry replaced the full submission.

| Workflow | Projects | Correct fixes | Final suite failures | Total seconds |
| --- | ---: | ---: | ---: | ---: |
| Solo | 5 | 20/20 | 0 | 40.81 |
| Parallel script | 5 | 20/20 | 0 | 54.19 |
| Swarmspace | 5 | 20/20 | 0 | 85.65 |

All workers applied known patches locally on macOS arm64. No model ran,
and no provider credits were spent. Solo handled a backlog in one submission
per pass. The parallel workflows created more checkouts and ran more checks.
These times measure harness and integration work with negligible editing
time. They cannot predict live productivity, spend or review time.

## What was checked

[Qualification records](qualification.json) show all 20 public examples and
all 20 withheld examples failed on their original trees and passed on the
combined reference trees. Both trees passed the selected upstream suites.
The initial selection had 957 passing tests for Click, 577 for Marshmallow,
149 for Packaging, 66 for Platformdirs and 151 for sqlparse. Two additional
sqlparse cases were expected failures. The [case definitions](../../../campaign/cases.py)
give the exact source revisions and test selections.

The [full rehearsal](replay.json) includes the binary hashes, execution
order, setup, execution and grading time, retry calls, test outcomes and
Git tree IDs. Each trial starts from a fresh export of the pinned source.
The [protocol](../../../campaign/README.md) explains filtering, matched
time allowances, independent grading and how to run live workers.

## Click follow-up

During the queue's sentinel submission, Click's
`test_echo_via_pager[test6- less]` saw partial output before a generator
raised. The retry and isolated rerun passed. Click later
[fixed this test race](https://github.com/pallets/click/commit/7eb57cff7cd292fbd526eaf861c8f945ddeb07a3).
The full rehearsal above retains that extra retry. The current configuration
excludes the two generator-error cases across six pager invocations. All
other pager tests remain. Qualification with this selection passed 945
Click controls on both trees.

The [separate Click rerun](click-replay.json) reproduced the reference tree
in all three workflows. Each workflow needed only the intended second call
for the omitted issue. Every public and withheld example passed.
Regenerate either report from the root without fetching code or calling a
provider.

```sh
dir=bench/results/2026-12-21/campaign
uv run --offline --no-project python -B bench/campaign/report.py "$dir/replay.json"
uv run --offline --no-project python -B bench/campaign/report.py "$dir/click-replay.json"
```
