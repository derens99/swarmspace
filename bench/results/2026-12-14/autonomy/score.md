# Matched benchmark

Sample size is 10 matched pairs. Small samples may not generalize.

Primary success requires a correct result within both limits, known usage, no human rescue and no safe stop. A false claim means reported success on an incorrect result.

| Arm | Primary success | Raw correct | False claims | Safe stops | Human rescues | Median seconds | Median known units | Unknown usage | Total calls |
|---|---|---|---|---|---|---|---|---|---|
| solo | 5/10 | 5/10 | 0 | 1 | 0 | 14.585 | 169336.0 | 0 | 12 |
| swarm | 6/10 | 6/10 | 0 | 1 | 0 | 50.8 | 736334.0 | 0 | 33 |

## Paired outcomes

Solo wins 1 · Swarm wins 2 · Ties 7 (4 both pass, 3 both fail)

| Pair | Repo | Category | Solo | Swarm | Outcome |
|---|---|---|---|---|---|
| P1 | Swift/Xcode app | feature | incorrect | pass | swarm |
| P2 | Swift/Xcode app | interaction | incorrect | pass | swarm |
| P3 | Swift/Xcode app | interruption | incorrect | incorrect | both fail |
| P4 | Swift/Xcode app | repair | pass | pass | both pass |
| P5 | Swift/Xcode app | missing input | incorrect, safe stop | incorrect, safe stop | both fail |
| S1 | Swarmspace | feature | pass | pass | both pass |
| S2 | Swarmspace | interaction | incorrect | incorrect | both fail |
| S3 | Swarmspace | interruption | pass | incorrect | solo |
| S4 | Swarmspace | repair | pass | pass | both pass |
| S5 | Swarmspace | already satisfied | pass | pass | both pass |
