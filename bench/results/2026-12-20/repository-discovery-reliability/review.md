# Repair review

The 66 selected repairs from the 24-cycle campaign were reviewed against
their reported failures and controls, the affected source, and the project
invariants in `AGENTS.md`. The review covered the changed Rust queue,
coordination, check, syntax, workspace, execution and CLI paths, plus the
Python benchmark, script and plugin changes. The per-case source inputs are
in [probes.json](probes.json), and the independent replay results are in
[replay.tsv](replay.tsv).

| Disposition | Cases |
| --- | ---: |
| Accepted after review | 66 |
| Accepted without adjustment | 64 |
| Accepted after a shared cost accounting correction | 2 |
| Rejected selected repairs | 0 |

The two accepted cost repairs in `cost.rs` and `bench/protocols/repeat.py`
counted one saved `parked-agent.log`. A task can pause more than once. The
existing archive path would overwrite an earlier attempt, so neither the
live budget nor the final Rust and Python reports could recover its charge.
The correction keeps numbered archives for later pauses and includes each
archive in all three cost readers. The archive now runs even without a
spending cap so the final report retains those attempts. Tests cover two
pauses and the final active attempt.

All 66 selected examples and their controls passed in two independent
sandboxed replays of the campaign tip before this correction. After the
correction, `sh scripts/verify.sh` passed plugin consistency, formatting,
Clippy, 201 offline Python tests and 1,471 Rust tests with no failures or
skips. A repository initialization test was also made independent of host
free disk space after it failed at 7.0 GiB available. The targeted test
passed before the full rerun.

These results establish the reported behaviors on macOS arm64. Linux,
external repositories and defects beyond the submitted cases remain untested.
