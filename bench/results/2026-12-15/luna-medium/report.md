# Three-arm ablation

Each goal ran once per arm. A block covers one goal run once in every arm.

| Arm | Solved | Raw correct | False claims | Median seconds | Median units | Total units | Calls |
|---|---|---|---|---|---|---|---|
| solo | 4/4 | 4/4 | 0 | 36.5 | 282866 | 1239309 | 5 |
| one | 4/4 | 4/4 | 0 | 30.3 | 297237 | 1348923 | 5 |
| team | 4/4 | 4/4 | 0 | 33.9 | 487708 | 2019674 | 10 |

## Compared with solo Codex

Only goals both arms solved count here. Ratios divide the arm's total by solo's total on those goals. Values below 1 favor the queue. Units measure weighted tokens.

| Arm | Both solved | Faster | Fewer units | Both advantages | Time ratio | Units ratio |
|---|---|---|---|---|---|---|
| one | 4/4 | 2 | 2 | 2 | 0.843 | 1.088 |
| team | 4/4 | 2 | 0 | 0 | 0.991 | 1.630 |

## Solved within a share of the allowance

| Arm | 10% | 25% | 50% | 100% |
|---|---|---|---|---|
| solo | 2 | 4 | 4 | 4 |
| one | 0 | 4 | 4 | 4 |
| team | 0 | 3 | 4 | 4 |

## Block by block

| Comparison | First alone | Second alone | Ties | One-sided sign test |
|---|---|---|---|---|
| one against solo | 0 | 0 | 4 | 1.000 |
| team against one | 0 | 0 | 4 | 1.000 |
| team against solo | 0 | 0 | 4 | 1.000 |

## Decision

At the one-worker arm's upper-quartile spend (490582 units) two workers solved 2 blocks and one worker 4.
**Two workers did not beat one at comparable spend.** Keep one worker as the default.
