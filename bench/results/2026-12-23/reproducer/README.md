# First historical reproducer trial

On macOS arm64, the experimental `swarm fix --audit` generated correct
reproducers for **19 of 21 historical defects (90.5%)** from four external
repositories. Each counted test failed by assertion with a passing nearby
control twice on the immediate parent, then passed unchanged with its
control twice on the pinned upstream fix. All 19 accepted and executable
reproducers agreed with the reference. No agent repaired source.

| Project | Historical defects | Correct reproducers | Other outcome |
| --- | ---: | ---: | --- |
| more-itertools | 9 | 8 | 1 incorrect abstention |
| TinyDB | 9 | 9 | 0 |
| python-dotenv | 2 | 2 | 0 |
| humantime | 1 | 0 | 1 generated test compilation error |
| Total | 21 | 19 | 2 |

The [per-case results](results.json) include exact parent and fix hashes,
upstream commit links, paraphrased requests, generated tests, model review
reasons and repeated observations. The [environment](environment.json)
records the original binary hash and fixture digest. The positive sample
took 542.55 seconds including investigation, triage, baseline execution
and reference grading. Model cost was not measured. No retries or manual
changes to generated tests were allowed.

The more-itertools miss was `replace` on an empty iterable with a window
larger than one. The investigator inferred that no full window meant no
output. It missed how `windowed` fills a short window. This exposes a limit
of reasoning from bounded excerpts without executing a candidate test.

The Rust proposal imported `subject::duration::{parse_duration, Error}`,
but `duration` is private. The library itself compiled successfully. The
prototype had retrieved implementation code without enough public export
context, and triage approved a test using an inaccessible API. The compiler
error was recorded as an error, never a demonstrated defect. This sample
provides no successful live Rust reproduction evidence. A useful next
change is including crate exports when retrieving Rust context.

The [three follow-up controls](controls.json) used already-fixed range and
regex cases, plus one unspecified rounding request. Both fixed cases
returned `not_reproduced`. The ambiguous request returned `needs_decision`.
This tiny sample cannot estimate false discovery or ambiguity detection
rates. These controls are separate from the 21 positive cases.

The investigator and reviewer used fresh tool-disabled Codex invocations
with the observed CLI default model, gpt-5.6-sol, at medium effort. They
received the issue and up to three bounded excerpts from committed buggy
source. They received no fix hashes, patches, future history or reference
results. The withheld fix was used only by deterministic replay after the
response was frozen. Probes ran through native Seatbelt gates. The user's
Codex configuration was bypassed because it failed to parse with the
installed CLI. Existing authentication was used without changing settings.

Requests were manually paraphrased from upstream fix descriptions. They
are precise and include API names. The sample is concentrated in Python,
with no third-party runtime dependencies and only one Rust case. These
projects were outside Swarmspace's existing campaign workloads, but model
training familiarity is unknown. Reference agreement is evidence for these
examples. It does not measure unseen edge cases, autonomous defect
selection, broad repository support, developer time saved or repair quality.

See the [protocol](../../../reproduce/README.md) and [case manifest](../../../reproduce/cases.json).
Summarize the frozen archive without credentials with

```sh
uv run --offline --no-project python -B bench/reproduce/report.py bench/results/2026-12-23/reproducer/results.json
```

[Full local verification](verification.md) passed with 1,466 Rust tests
and 277 offline Python tests, without failures or skips. Linux runtime
validation was not performed for this prototype.
