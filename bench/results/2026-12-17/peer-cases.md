# What should a second Luna worker see?

Two workers caught 17 of 20 planted pricing faults on average whether or
not the second saw the first worker's inputs. In an exploratory follow-up,
sending only the untested conditions raised the mean to 19. A static
checklist alone brought the pair to 18.25. The three extra detections over
four rounds are too few to establish a reliable advantage for coordination.

## Four rounds on the same storefront specification

Each of 20 scored GPT-6 Luna Medium sessions proposed three orders.
The [driver](../../protocols/peer_cases.py) ran Codex CLI 0.178.0-alpha.5
directly in read-only temporary directories with the pricing section of
[the spec](../../protocols/fixture-scale/repo/SPEC.md). The driver accepted
only bounded data and compared final totals from a reference calculation
with 20 variants, each containing one fault. It never ran generated code.
The first unscored setup round failed JSON parsing and was discarded before
switching all arms to a fixed output schema.

Each pair reuses the first worker from that round. The two primary
follow-ups ran concurrently. The blind one saw the same prompt as the first
worker. The other saw the first three orders and a request to target gaps.
Later follow-ups used a hand-written checklist of 18 conditions derived
from the spec after inspecting the initial misses. One saw only conditions
missing from the first worker's orders. The other saw all 18 with no peer
information. Neither received fault scores or expected totals.

| Inputs available to second worker | Round 1 | Round 2 | Round 3 | Round 4 | Mean detected by pair | Mean added |
|---|---:|---:|---:|---:|---:|---:|
| First worker alone | 15 | 16 | 15 | 12 | 14.50 | — |
| Spec only | 19 | 18 | 15 | 16 | 17.00 | 2.50 |
| Spec and peer orders | 17 | 18 | 17 | 16 | 17.00 | 2.50 |
| Spec and full checklist | 19 | 18 | 19 | 17 | 18.25 | 3.75 |
| Spec and remaining checklist entries | 19 | 20 | 19 | 18 | 19.00 | 4.50 |

All 12 initial sessions missed the faulty per-line cold-chain charge.
All eight checklist sessions caught it. That gain can be explained by an
explicit prompt about multiple cold lines. The worker targeting gaps caught
only 7.25 faults by itself on average, yet added 4.5 to its partner's score.
The independent second worker caught 15 alone and added 2.5.

In a separate exploratory replay, six more inputs combined the blind
pair's carts and checkout settings by position. Swapping across workers
averaged 17.25 detections. Rotating within each worker averaged 17.75.

This measures test input selection with a trusted reference, on one
synthetic task. The follow-ups were designed after seeing misses. The
same faults recur across rounds. Real patch quality, times to merge,
and savings from coordinating workers remain open questions. The raw
session durations and usage include different cache hit rates. Independent
workers could start together, while targeted workers need a handoff.

## Reproduction

Rescore [the archived orders](peer-cases.jsonl) and test the scorer offline.

```sh
uv run --offline --no-project python -B bench/protocols/peer_cases.py bench/results/2026-12-17/peer-cases.jsonl
uv run --offline --no-project python -B -m unittest discover -s bench/protocols -p test_peer_cases.py
```

To sample 20 new live sessions, supply an unused output path and a Codex CLI
that supports Luna.

```sh
uv run --offline --no-project python -B bench/protocols/peer_cases.py new-orders.jsonl --live /Applications/ChatGPT.app/Contents/Resources/codex-cli/bin/codex
```
