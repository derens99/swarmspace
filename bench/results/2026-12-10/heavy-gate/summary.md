# Heavy-gate benchmark

2 rep(s), 12 modules per feature crate, 500 ms fixed test cost per crate.

| Arm | Status | Wall s | Repeat wall s | Median gate s | Gate runs | Narrowed | Cache hits | Full suite | Speedup |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| cold-serial | ok | 71.66 | - | 7.212 | 18 | 0 | - | 2/2 | 1.0 |
| warm-land | ok | 57.555 | - | 5.13 | 18 | 0 | - | 2/2 | 1.25 |
| warm-lanes-affected | ok | 24.834 | - | 3.534 | 18 | 14 | - | 2/2 | 2.89 |
| warm-lanes-affected-cache | ok | 25.084 | 13.636 | 3.952 | 32 | 28 | - | 4/4 | 2.86 |
