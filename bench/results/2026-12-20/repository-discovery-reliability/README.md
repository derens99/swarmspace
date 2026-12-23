# Resumable repository discovery campaign

The macOS arm64 campaign started at `7c729ba` on December 20, 2026. It
completed all 24 planned cycles in 102 minutes 18 seconds without operator
intervention. Every cycle advanced a repair after its selected examples and
controls passed. The private campaign tip was `ce0bef0` on the local
`codex/repository.TLF9DPZD` review branch. The campaign did not change `main`.

```sh
sh scripts/discover-repo.sh --execute --cycles 24 --minutes 150 --start 1
```

| Outcome | Count |
| --- | ---: |
| Cycles completed | 24/24 |
| Cycles blocked | 0 |
| Investigator reports submitted | 72 |
| Valid findings | 71 |
| Rejected malformed reports | 1 |
| Declined by independent triage | 3 |
| Approved reports | 68 |
| Screened green | 1 |
| Quarantined screen reports | 1 |
| Selected repairs | 66 |

The malformed `core` report in cycle 9 was rejected individually. The `lab`
screen in cycle 15 was quarantined individually. Both cycles continued and
advanced other repairs. The tracker estimated $11.606770 across investigators
($7.342210), triage ($1.143356) and repair ($3.121204). This excludes local
review and verification. The estimate depends on runner usage reports and
does not establish the provider's final bill.

At `ce0bef0`, the project verification script passed plugin consistency,
formatting, Clippy, 1,470 Rust tests and 201 offline Python tests with no
failures or ignored tests. The selected examples and controls were also checked
by each cycle's verified repair report. Two separate sandboxed audits of the
final tip passed all **132 checks** each time, covering 66 selected examples
and 66 controls. The source probe ran each pair twice within each audit. See
the [per-check replay](replay.tsv). Reopening the completed run with `--resume`
also succeeded without spending model credits or changing its tip. An
interruption during an active cycle was not exercised in this campaign. A
separate local smoke test resumed a deliberately unfinished cycle, archived
its partial attempt and recorded the retry's result.

The [repair review](review.md) records the disposition and a cost accounting
correction made before integration into `main`. The [cycle records](cycles.tsv),
[report dispositions](outcomes.tsv),
[costs](costs.tsv) and [valid probe bodies](probes.json) preserve the local
evidence. Probe bodies are executable, untrusted test inputs. Inspect them
before replay. The full run directory stays on the campaign machine.

These counts are reports and repairs, not distinct defect counts. The
submitted examples cannot measure missed defects or establish correctness
outside their stated expectations. The campaign did not test Linux or an
external repository.
