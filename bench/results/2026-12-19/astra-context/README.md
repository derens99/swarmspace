# Five Astra Low workers finished in 24 seconds with batched edits

Five workers averaged **23.96 seconds** with assigned source excerpts and an
instruction to start with one patch. The standard prompts averaged **35.04
seconds**. That saves 11.09 seconds per run, or 31.6%. Both batched runs
solved 17 of 20 issues. Standard prompts solved 18 and 17.

[Trial data and worker usage](results.json) · [Run the experiment](../../../protocols/README.md#astra-low-context-experiment)

## What changed

The five groups already had disjoint files. Across their prompts, the
original repository maps also listed 41 related files, counting repeated
mentions. The experiment replaced those maps with function and class
excerpts selected manually for the pinned Boltons revision. The coordinator
read each assigned file once from Git. Workers could read more locally.

| Prompt | Correct out of 20 | Seconds per trial | Mean seconds | Mean input tokens | Mean uncached input | Mean output |
|---|---|---|---:|---:|---:|---:|
| Standard | 18, 17 | 35.01, 35.07 | 35.04 | 374,626 | 83,870 | 4,492 |
| Excerpts with optional batching | 18, 18 | 36.51, 42.28 | 39.40 | 268,070 | 75,916 | 4,074 |
| Excerpts with one patch requested first | 17, 17 | 23.54, 24.37 | 23.96 | 166,635 | 72,753 | 2,836 |
| Earlier single session | 18 | 90.14 | 90.14 | 228,527 | 23,056 | 3,351 |

The optional batching prompt encouraged one patch when practical and
a mental check of each public example. It cut input by 28%, but one
worker took 34.49 seconds in the first run and another took 40.43 in
the second. Both runs finished later than the standard runs.

The final prompt led with a request to edit all four issues together,
skip exploratory searches and read extra lines only as needed. All ten
sessions reported one file-change event each. Nine reported no shell
commands and one reported two. We collected these counts only for the
final variant. Summed worker time fell from 145.89 to 91.93 seconds on
average. Codex reported 55.5% fewer input tokens, including cached inputs,
13.3% fewer uncached inputs and 36.9% fewer output tokens. Reported reasoning
tokens averaged 27 versus 112.5. These counts cannot identify which
reasoning was duplicated or establish a dollar saving.

## What the grader caught

All five submissions landed in every team trial. All branches passed 340
existing tests with five deselected. Each issue also required the public
example and all withheld checks. Both final runs passed all public examples
and missed the same three withheld groups.

- B03 stored extra spaces before traceback markers.
- B06 failed empty-table and short-header rendering.
- B18 failed to raise `ValueError` for an invalid text stream seek. The second run
  also failed binary rollover and buffered writer checks.

Both standard runs missed B03 and B06. Only the second also missed B18.
This is too small a sample to estimate how often batching loses a fix.

## Scope and timing

An exploratory pilot finished in 29.39 seconds with 17 correct. It included
long docstrings and omitted module constants. It missed the B05 timezone
example and withheld checks, plus the B03 and B06 withheld checks. After
that public failure, the excerpt builder included small referenced module
assignments and dropped long docstrings. The pilot is separate from the
averages. The [data](results.json) lists all trials in run order, including
the earlier baseline and solo trials.

The team trials used the same five groups of four issues, GPT-6.3 Astra
at low effort, Codex CLI 0.179.0-alpha.5.1, Swarmspace release build
`99ca626ee46e`, and Boltons commit `1d525271754ed7aea7f2347ed16ddbcedb1097a3`.
Each worker had a 360-second deadline. All teams used private checkouts,
a syntax gate and independent grading after integration. No worker received
earlier patches, grading results or extra test cases. There were no repairs.

Times cover agent startup through integration plus excerpt generation
(0.16 and 0.17 seconds in the final runs). Initial checkout, manual
symbol selection and independent grading are excluded. Runs were sequential
and the order was fixed. Provider load, caching and sampling can affect
results. This experiment changes only the benchmark runner.
