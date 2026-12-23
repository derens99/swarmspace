# Disagreement between results that passed the public example

| | Fails the hidden check | Passes it |
|---|---|---|
| Disagrees on at least one probe | 0 | 1 |
| Agrees on every probe | 2 | 9 |

Goals with a failing candidate: 1. Of those, goals where some probe split: 1.
Goals where every candidate passes but a probe still split: 0.

## K1

3 candidates, 2 failing the hidden check (one-1, team-1). 1 of 50 probes split.

| Candidate | Hidden check | Probes where it disagrees |
|---|---|---|
| one-1 | FAIL | 0 |
| solo-1 | pass | 1 |
| team-1 | FAIL | 0 |

- `closest -9223372036854775808`
  - `<crashed>` from one-1, team-1
  - `runFocused` from solo-1

## K4

3 candidates, 0 failing the hidden check. 0 of 135 probes split.

## W1

3 candidates, 0 failing the hidden check. 0 of 59 probes split.

## W4

3 candidates, 0 failing the hidden check. 0 of 75 probes split.
