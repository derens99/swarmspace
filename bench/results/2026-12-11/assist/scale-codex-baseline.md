# Live scale acceptance preflight on the pinned Swarm baseline

Both arms landed all 12 tasks, passed the published test suite, and passed all 14 independent cases. Each arm ran once with GPT-6.2 Sol at high effort. The fixed denominator covered 12 task cases, base behavior, and combined pricing and invoice behavior. [Structured results](scale-codex-baseline.json)

| Arm | Landed | Private cases passed | Failed / missing | Gates | Queue land calls | Wall |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Gate-only acceptance | 12/12 | 14/14 | 0 / 0 | 14 | 23 | 420.8 s |
| Acceptance preflight | 12/12 | 14/14 | 0 / 0 | 10 | 18 | 318.5 s |

All 12 control workers used direct feedback successfully, for 28 successful calls. All 12 treatment workers used the wrapper successfully, for 27 successful calls. Both arms completed all model sessions. Git printed nonfatal warnings about reading the user-level ignore file in both arms.

Both arms recorded zero gate-side acceptance failures and zero acceptance preflight rejections. The wall time and gate counts describe one sequential pair with independent model samples, overlapping pricing edits, and other host activity. This pair verifies that both feedback routes were usable. It provides no causal estimate of preflight's effect on time or gate count.

| Arm | Input tokens | Cached input tokens | Output tokens | Reasoning output tokens | USD |
| --- | ---: | ---: | ---: | ---: | --- |
| Gate-only acceptance | 4,891,729 | 4,530,432 | 31,351 | 3,627 | Unreported |
| Acceptance preflight | 4,215,047 | 3,805,056 | 27,865 | 3,287 | Unreported |

Cached input and reasoning output are included in their respective totals. Worker usage, command counts, and agent log digests are in the [structured results](scale-codex-baseline.json).

## Reproduce

The pair used a release build of Swarm commit `3b90d8099eb9c3c3d96da186f27c27b0d90fbcbc` with SHA-256 `5c6804ab3d08607492c80889da5b91cdacae5472e8bd30758a18ae0677465f8f`. The host used arm64 macOS 27.2, uv 0.13.9, Python 3.14.3 for the workers and gate, and Python 3.14.10 for the driver and independent grader. Bundled Codex CLI `0.174.0-alpha.17` requested `gpt-6.2-sol` at `high` reasoning. It verified existing ChatGPT authentication with API key and endpoint overrides unset. An account usage snapshot during the pair reported no extra credits. The CLI reported token usage and left USD unavailable. [Run setup, task hashes, and score details](scale-codex-baseline.json)

```sh
baseline=$(mktemp -d)
git archive 3b90d8099eb9c3c3d96da186f27c27b0d90fbcbc | tar -x -C "$baseline"
(cd "$baseline" && cargo build --release -p swarm-cli)
trial=$(mktemp -d)
uv run bench/protocols/assist_live.py scale "$trial/work" "$trial/results" \
  --codex --reps 1 --swarm-bin "$baseline/target/release/swarm"
```

Both arms used the same 12 tasks, six worker slots and a 20-second gate delay. The control ran first, with `--no-accept-preflight`. Workers in both arms could run the same `python3` feedback command, and treatment workers also got `sh .swarm/accept` and automatic preflight before queuing. A no-model sandbox probe read and ran both command forms with the same profile. It confirmed Git and landing-state access while denying direct reads of the scorer, the mock implementation, and the source and peer checkout files. The grader ran on clean exports of the final tips after both arms finished. [Protocol and runner](../../../protocols/README.md#scale-acceptance-preflight)
