# Solo Codex and one queued worker

Each goal ran once per arm. A block covers one goal run once in every arm.

| Arm | Solved | Raw correct | False claims | Median seconds | Median units | Total units | Calls |
|---|---|---|---|---|---|---|---|
| solo | 2/2 | 2/2 | 0 | 26.1 | 243864 | 487729 | 2 |
| one | 2/2 | 2/2 | 0 | 32.0 | 247420 | 494841 | 2 |

## Compared with solo Codex

Only goals both arms solved count here. Ratios divide the arm's total by solo's total on those goals. Values below 1 favor the queue. Units measure weighted tokens.

| Arm | Both solved | Faster | Fewer units | Both advantages | Time ratio | Units ratio |
|---|---|---|---|---|---|---|
| one | 2/2 | 0 | 1 | 0 | 1.225 | 1.015 |

## Solved within a share of the allowance

| Arm | 10% | 25% | 50% | 100% |
|---|---|---|---|---|
| solo | 1 | 2 | 2 | 2 |
| one | 2 | 2 | 2 | 2 |

## Block by block

| Comparison | First alone | Second alone | Ties | One-sided sign test |
|---|---|---|---|---|
| one against solo | 0 | 0 | 2 | 1.000 |
