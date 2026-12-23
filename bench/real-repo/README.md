# Real-repository replay

This benchmark compares Swarm's plain serial landing queue with bounded gate
trains on pinned Boltons and Faker source. Each trial submits the same
20 historical source changes at the same repository base. The job cap changes
between 5, 12, and 20, and the worker trace records the observed peak. Each
scripted worker applies only the source portion of one public upstream change
after a fixed 0.5-second delay. [Boltons upstream](https://github.com/mahmoud/boltons)
and [Faker upstream](https://github.com/joke2k/faker).

| Arm | Flags in addition to the common job and timeout options |
| --- | --- |
| Simple | Default serial landing queue |
| Optimized | `--train --max-train-size 4 --warm-workers` |

The profiles list the repository bases, replay revisions, existing integration
gates, and independently authored upstream regression cases. The gate excludes
the named regression nodes when they already exist in the baseline suite.
Some upstream commits intentionally change what an existing test expects.
The same integration command runs for both arms of a repository.

- Boltons gates on the existing `tests` directory and independently verifies
  the published tree with those tests plus the upstream test changes. The
  upstream `test_xfrange_wrong_direction` regression can allocate unbounded
  memory if its fix failed to land. The scorer uses the other `xfrange` cases.
- Faker gates on the existing proxy, generator, uniqueness, and currency test
  modules. Its external verification covers the selected upstream regressions.

Each trial uses a shallow scratch clone at the pinned base, new Git and Swarm
state, private temporary and cache directories, and an independent fresh
checkout of the published branch. Within each repository, the harness reverses
the arm order on alternating repetitions. Its qualification run checks the
baseline gate and the same gate after applying all reference source patches.
The combined test oracles must pass against that reference, and each task's
oracle must detect the missing change on the untouched base. An absent new
provider can fail its own case during import.

The output records run and verification time, queue-reported runner time,
actual worker overlap, gates, conflicts, and the verified task count. End-to-end
throughput includes independent verification. Clone setup and qualification
are outside the timed trial. API spend is zero for this scripted workload.
Runner seconds reflect a fixed-delay local replay. Model spend and task-solving
ability require separate live measurement. The measured effects apply to the
selected workloads and gate commands with all of the optimized flags enabled
together.

## Results

The 24 planned trials verified all 480 submitted outcomes. Across the three
job caps, the train delivered 2.52–2.53× the verified throughput on Boltons
and 1.98–2.12× on Faker in matched pairs. Boltons used 6 gates per train trial and
Faker used 7. Simple used 21 on both. Median runner time ranged from 0.59 to
0.67 seconds per verified task across the arms, with zero API spend.
[Timing table](../results/2026-12-11/real-repo-replay/summary.md) ·
[Trial data and qualification](../results/2026-12-11/real-repo-replay/results.json)

Twenty-three trials reached their configured worker peak during the recorded
replay intervals. One Faker simple trial at a cap of 20 reached 17 in those
intervals and independently verified all 20 tasks. The planned trial remains
in the aggregates. A supplemental matched Faker pair reached 20 in both arms
and verified all 40 outcomes. Sustained validation and model runs had finished
before the timing window. One approximately one-second Python validation
process overlapped the early measurements.
[Supplemental pair](../results/2026-12-11/real-repo-replay/faker-cap20-confirmation.json)

Keep the simple queue as the starting configuration for an uncharacterized
repository. Try `--train --max-train-size 4 --warm-workers` when independent
submissions arrive close together and repeated gates dominate wall time. Five
jobs was enough to keep the train busy on these workloads. Measure verified
throughput on the target repository before increasing its concurrency cap.

## Reproduce

Acquire the public upstream Git histories and test dependencies once.

```sh
git clone https://github.com/mahmoud/boltons.git /tmp/pilot-boltons
git clone https://github.com/joke2k/faker.git /tmp/pilot-faker
cargo build --release -p swarm-cli --locked
uv run --no-project --with pytest==9.2.0 --with tzdata==2026.6 \
  --with freezegun==1.5.5 --with validators==0.36.0 \
  --with ukpostcodeparser==1.1.2 python -c 'import pytest, tzdata, freezegun, validators'
```

Run both profiles with the cached dependencies. Use a new output directory for
each invocation and an idle machine for throughput comparisons. Record the
actual Swarm source fingerprint if known. The harness records the binary SHA-256.
For the candidate build, the source SHA-256 covers the exact
`Cargo.toml`, `Cargo.lock`, `rust-toolchain.toml`, and every file under
`crates/` in the frozen source tree. The digest input for each file is
its relative path bytes, one NUL byte, its contents, and one NUL byte.
The file records are sorted by relative path.

```sh
uv run --offline --no-project --with pytest==9.2.0 --with tzdata==2026.6 \
  --with freezegun==1.5.5 --with validators==0.36.0 \
  --with ukpostcodeparser==1.1.2 python -B bench/real-repo/pilot.py \
  --source boltons=/tmp/pilot-boltons --source faker=/tmp/pilot-faker \
  --swarm target/release/swarm \
  --work /tmp --out /tmp/swarm-pilot-results --jobs 5 12 20 --reps 2
```

Use `--qualify-only` to run the reference and baseline controls without Swarm
and `--limit 5 --jobs 5 --reps 1` to execute a small smoke run. The first five
Boltons specs are also usable as live agent tasks.
For a reserved timing window, pass `--start-file <path>` and create the marker
when the machine is idle. The harness qualifies both repositories first.
