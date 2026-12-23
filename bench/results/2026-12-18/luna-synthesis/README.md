# Can Luna combine partial traceback fixes?

**No complete fix in nine attempts with the original public example.**
We gave Luna two earlier patches that failed different upstream cases.
A single session saw both patches. Two other configurations split parsing
and rendering across a pair of workers, with task mail off or adaptive.
All nine submissions passed the public example and 154 existing tests.
Every submission missed one of the two withheld cases.

| Configuration | Complete | Withheld cases | Queue seconds, total | Calls | Estimated USD |
| --- | ---: | ---: | ---: | ---: | ---: |
| Solo with both patches | 0/3 | 3/6 | 84.868 | 3 | $0.00751838 |
| Parser then renderer, off | 0/3 | 3/6 | 144.600 | 6 | $0.01593766 |
| Parser then renderer, adaptive | 0/3 | 3/6 | 161.256 | 6 | $0.01759310 |

The 15 calls cost an estimated **$0.04104914**. Producing the three
[earlier patches](../../2026-12-17/validation/README.md) cost $0.02203399
once. With zero complete fixes, cost per fix is undefined. The serial pair
took longer and cost more than solo. All three configurations
started with the benefit of earlier work.

## What the second worker did

The parser selected the frame representation. The renderer inherited its
committed code and could fix either half. In five of six pairs, the second
worker turned a failed public example into a pass. Four also gained one
withheld case. In the other pair the first worker implemented both halves
and the second submitted no changes.

All three adaptive parsers sent a question. One renderer replied. The
other two tried the sender's task ID and then its attempt ID. The reply
helper requires a numeric message ID. The inbox now shows a command using the
actual question number. The benchmark binary predates that change.

The workers' optional local acceptance helper hit a sandbox denial in
all nine trials. The coordinator independently ran acceptance and the
grader checked each frozen commit. Future trials grant read access to
the two public scripts. The private tests remain outside the worker
profile.

## Why the example missed it

The original example puts the marker under the first character. Six
submissions removed every leading space from the marker. They lost its
offset within the source line. The other three removed four spaces even
when the entire traceback was indented. Calling `lstrip()` on the whole
traceback before `dedent()` leaves the first line at column zero, so
`dedent()` sees no common margin. Either mistake can pass the example.

The indented upstream case compares two parsed frames. Even the base
passes it because both frames omit markers. Two different failures on
the previous submissions therefore gave weaker evidence of complementary
solutions than the raw pass counts suggested.

## A stronger check caught the mistake

We repeated the first round with a public example that checks an offset
within a source line, both with and without an extra left margin.
The acceptance helper now ran in all three trials. The queue rejected
both renderers and the solo patch. Each pair retained only its parser.
Solo retained the base. No worker sent mail in this diagnostic, so it
cannot tell us whether the new reply hint improves live response rates.

| Configuration | Complete | Queue seconds | Estimated USD |
| --- | ---: | ---: | ---: |
| Solo with both patches | 0/1 | 47.345 | $0.00348061 |
| Parser then renderer, off | 0/1 | 73.888 | $0.00610378 |
| Parser then renderer, adaptive | 0/1 | 62.265 | $0.00559858 |

This separate follow-up cost $0.01518297. Together the 20 new calls
cost an estimated **$0.05623211**, excluding the earlier work. All
three diagnostic attempts stopped after the initial assignments with
automatic repair disabled.

We also applied a **manual correction** to prior submission 203. Moving
`lstrip()` after `dedent()` preserved the common margin until Python
could measure it. The corrected version passed both public examples,
both upstream cases and all 154 existing tests. This is a positive
control designed with knowledge of the failures. It earns no Luna credit.

## Decision

Keep collaboration opt-in. For this one-file repair the handoff added
cost and elapsed time without a complete fix. A test that distinguished
source alignment from block indentation caught the error before the
combined patch landed. These serial runs cannot estimate parallel
speedup or the value of changing a plan during execution.

See the [protocol and rerun commands](protocol.md), [original results](results.json),
[diagnostic and control results](offset.json), [input diffs](inputs.json)
and [offline audit](audit.py).
