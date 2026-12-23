# Repository discovery on December 19–20, 2026

The [repository campaign](../../../../docs/repository-discovery.md) began at
`6667223` on macOS arm64. It completed two rotations through 24 areas and
started a third. It stopped on the third blocked cycle, 17 of the requested
24. The loop ran for **65 minutes 57 seconds** from session log creation
through the last cycle record. Seven cycles never started.

```sh
sh scripts/discover-repo.sh --execute --cycles 24 --minutes 150 --start 2
```

| Campaign outcome | Cycles | Reports | Disposition |
| --- | ---: | ---: | --- |
| Advanced in the private mirror | 14 | 38 | Reviewed through `0009b2e` |
| Rejected by the original probe validator in those cycles | — | 4 | Replayed after fixing Rust fixture handling |
| Repair checks passed but Git blocked the diff | 2 | 6 | Recovered after reviewing the fixtures and duplicate |
| Malformed JSON stopped collection | 1 | 3 | Reviewed separately after the run |
| Total | 17 | 51 | Includes repeated reports |

The tracker estimated **$7.215861** across investigators ($4.461709),
triage ($0.804444) and repair ($1.949708). These figures exclude the earlier
pilot, subsequent local review and verification. They depend on usage
reported by the runners and do not establish the provider's final bill.

## Review and recovery

- In cycles 1, 4, 9 and 12, the validator treated Rust attributes inside
  fixture strings as executable attributes. Review found two underlying
  defects. A test-only import hid production code from mutation checks,
  and deleting a test could go unnoticed if another module used the same
  function name. The validator now checks masked Rust code.
- In cycles 5 and 13, all six examples and controls passed after repairs.
  Git flagged literal conflict markers in Rust fixtures. Review retained
  the inputs using escaped newlines, combined the complementary JSON merge
  changes and kept one implementation of the duplicate live mutation totals
  fix. The other changes clear stale calibration settings and preserve
  fractional runner budgets.
- In cycle 17, the syntax report lacked JSON escaping around Rust source.
  The archived probe restores that escaping. Its assertion repeats the
  import defect. The other reports cover sibling Node TAP suites and Intel
  macOS Codex runner recognition. The latter checks name recognition only.
  Replaying collection on the original scout commit `930fc72` with the
  revised driver retained both valid reports and rejected the malformed one.
- Editing the running driver disrupted its final shell commands after the
  stop condition fired. The review branch was imported directly from the
  mirror and checked against the last advanced commit. Keep the driver
  unchanged during a live run.

The 51 reports include four repeats. Cycles 9 and 17 repeat cycle 1's
syntax finding, cycle 12 repeats cycle 4's protected-test finding and cycle
13 repeats cycle 5's live dashboard finding. This gives **47 distinct
reported cases** when counting different flags and different shell quoting
forms separately. Several cases share implementation code.

## Independent replay

The [per-case results](replay.tsv) cover all 51 campaign reports. At the
initial revision `6667223`, 50 examples failed with passing controls. The
remaining example, `c15-scripts`, failed along with its control. Its control
requires the quoted-path repair from cycle 7. On the actual cycle 15 base
`7437bb5`, the escaped-path example failed while its control passed.

At `eda729b`, all 51 examples and their controls passed twice, as did
the three pilot pairs. The sandboxed audit reported **108 passing checks**.
Review found no false positives among the 47 distinct cases under these
conditions. A repeatable failure only demonstrates a difference against
the stated expectation. Review of the expectation and the implementation
was a separate step.

## Project verification

The first full run exposed a regression in the benchmark renderer. Older
summary records could lack per-branch results. The renderer now labels
missing evidence as unavailable, and a regression assertion covers that
input. The final replay includes this correction.

At `eda729b`, `sh scripts/verify.sh` passed on macOS arm64 with Rust 1.87,
ten test threads and temporary Swarm homes. Plugin consistency, formatting
and Clippy passed. All 1,406 Rust tests and 201 offline Python tests passed
with no skips or ignores in 198 seconds. Separate doctest runs passed 35
examples across the seven changed benchmark modules. No Linux or Intel
hardware run was performed for this campaign.

## Evidence

[Cycle records](cycles.json) contain starting revisions, outcomes, timings,
triage decisions and tracker estimates. [Campaign probes](probes.json)
use keys of the form `c<cycle>-<area>`. [Pilot probes](pilot.json) cover
three earlier repairs already present in the starting revision. The pilot
does not contribute to the campaign counts.

The probe bodies are executable, untrusted test inputs. Inspect them before
replay. The offline Rust suite checks their schemas without running them.
For independent replay, use a reviewed external policy with one required
check per example and a preserved control. Run the discovery driver's
`source-probe` through a sandboxed `swarm improve` audit on each pinned
checkout. Each pair must give identical results twice. A control failure,
compile failure or missing test result invalidates the comparison.

These observations cover the submitted examples. They cannot measure missed
defects, general reliability, or behavior on other operating systems.
