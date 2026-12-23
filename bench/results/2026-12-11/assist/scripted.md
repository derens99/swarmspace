
Gate 2.0s, median of 3 runs, scripted agents.

| Scenario | Arm | Wall s (min–max) | Gates | Landed | Other |
| --- | --- | --- | --- | --- | --- |
| check-land | off | 26.3 (26.0–26.4) | 10 | 6/6 | check_land_rejections=0 |
| check-land | on | 19.0 (19.0–19.2) | 7 | 6/6 | check_land_rejections=3 |
| check-train | off | 35.9 (34.6–43.0) | 13 | 6/6 | check_land_rejections=0 |
| check-train | on | 7.3 (7.3–7.4) | 2 | 6/6 | check_land_rejections=3 |
| flake | off | 16.4 (16.4–16.6) | 7 | 4/6 | flakes_caught=0, flake_reruns=0 |
| flake | on | 20.7 (20.7–21.0) | 9 | 6/6 | flakes_caught=2, flake_reruns=2 |
| flake-real-failures | off | 16.5 (16.5–16.6) | 7 | 4/6 | flake_reruns=0 |
| flake-real-failures | on | 18.6 (18.5–18.9) | 8 | 4/6 | flake_reruns=1 |
| accept | off | 16.7 (16.6–16.7) | 7 | 6/6 | wrong_work_landed=2, accept_failures=0 |
| accept | on | 16.8 (16.8–17.0) | 7 | 4/6 | wrong_work_landed=0, accept_failures=2 |
