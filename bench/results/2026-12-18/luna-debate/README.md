# Can Luna engineers improve each other's fixes?

**Peer challenge never beat self-review on complete fixes in 24 matched
comparisons.** It lost four times and tied 20 times. All complete fixes
were for traceback anchors. Teams of 10 and 20 with self-review fixed
both traceback seeds. Solo fixed neither. The extra criticism did not
produce a consistent improvement as teams grew.

The [parallel backlog experiment](../luna-width/README.md) left three
Boltons issues unresolved at every team size. We kept the two different
partial implementations of each issue from the 20-worker runs. Every
condition started from exactly those six patches. The solo editor
challenged the existing code itself. In larger teams, engineers either
critiqued their **own** proposals or tried to disprove a **peer's**
proposal. The editor received the same initial proposals in both arms.
We varied only who challenged which idea and allowed fresh editor calls.

| Agents | Self-review fixes / 6 | Peer challenge fixes / 6 | Self-review cases / 24 | Peer challenge cases / 24 |
| ---: | ---: | ---: | ---: | ---: |
| 1 | 0 | — | 14 | — |
| 3 | 1 | 0 | 16 | 13 |
| 5 | 1 | 1 | 13 | 13 |
| 10 | 2 | 0 | 17 | 13 |
| 20 | 2 | 1 | 17 | 14 |

The single-agent row is one shared baseline. Across the four team sizes,
peer challenge solved 2/24 and self-review solved 6/24. Both peer successes
were also self-review successes at the same size and starting point.
Peer teams passed 53/96 withheld case executions against 63/96 for
self-review. Five peer submissions broke existing tests. No collected
self-review suite regressed, though one submission failed to import.

A repair earns credit if the public example, its entire withheld group
and 340 existing tests all pass. The case count shows partial progress
and weights streams more heavily than tracebacks. The starting patches
passed 12 of the 24 withheld cases and solved 0/6. The same two seeds
per issue recur at every size. These are paired observations on three
problems with one stochastic editor per condition.

## What happened in the code

- **Traceback anchors.** In the first ten-agent peer panel, engineers 2
  and 9 described why stripping the start of a traceback before computing
  common indentation loses information. The editor still computed common
  indentation after stripping and left the anchor's own leading spaces
  stripped. It passed one of two withheld cases. The 20-agent peer editor
  stored the difference between source and marker indentation and passed
  both. A three-agent self-review editor also solved that seed.
- **Table formatting.** All 18 submissions missed the same test for
  padding short headers. Some fixed empty tables, but none passed
  all four withheld cases. An executable check for that specific behavior
  would test a gap shared by all nine configurations.
- **Spooled streams.** No team solved either seed. On the first seed,
  five-agent self-review got closest with five of six cases. On the
  second seed all four peer submissions passed the public example but
  broke existing tests. The 20-agent repair broke 20 and passed one
  withheld case, down from four before editing.

The 114 peer critiques recommended 98 amendments and 16 rejections.
Self-review yielded 104 amendments and 10 rejections. No reviewer used
the defense label. These counts cover each review once, even when
several editors read it. More disagreement alone did not establish that
the final code was more correct.

## Limits and reliability

One agent edits and the rest review. Each reviewer uses one proposal call and one review call,
with explicit messages carrying context. Smaller teams share inputs
with larger teams. The workflow tests the value of criticism on the
same proposals. It does not measure live parallel speed or fix the number
of tokens per team.

The study scheduled 396 Luna calls. One proposal for the second streams
seed was rejected by the provider. The missing slot affected both arms
at 5, 10 and 20. Excluding those three pairs leaves zero wins, four
losses and 17 ties for peer challenge.
All 54 editor calls returned. Two produced no patch, one in each arm.
A separate five-agent self-review edit broke Python indentation and
earned zero credit. Usage is uncertain for 60 calls including the failed
proposal and successful responses after connection errors. We make no
billing comparison.

[Protocol and rerun commands](protocol.md) · [Seed diffs](seeds.json)
· [Review text, submitted diffs and outcomes](results.json)
· [Audit](audit.py) · [Driver](../../../protocols/luna_debate.py)
