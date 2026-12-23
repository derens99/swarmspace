# Swarmspace Validation Results (2026-12-17)

The separate [Luna collective coding comparison](collective/README.md)
reports solo, ordinary and collective runs on six historical Boltons issues
with withheld tests and per-call usage.

The [executable experiment follow-up](experiments/README.md) grades the
implementation and repair separately, including test quality, controlled
repair replays and estimated Luna token costs.

The [four-agent validation trials](validation/README.md) add a validator
and repeat each previously missed issue three times from the original base.

Reproduced against `target/release/swarm` (`cargo build --release --locked --bin swarm`) on macOS (`arm64`), Python 3.14 via `uv`, and live `/opt/homebrew/bin/codex` (`--ignore-user-config --ignore-rules`).

Command:

```sh
uv run --no-project python bench/run_2026_12_17_validation.py
```

Raw machine-readable output: [`results.json`](results.json).

---

## 1. Deterministic Scale, Lazy CoW, Read-Set Tracing & Semantic Guards

### Lazy CoW Workspace Scaling (`Strategy::Lazy`, 250 base files)

| Concurrent workspaces | Startup latency | Exclusive non-build overhead |
| ---: | ---: | ---: |
| 20 | 0.1563 s | 0.0 MB (0 B) |
| 50 | 0.3910 s | 0.0 MB (0 B) |
| 100 | 0.8187 s | 0.0 MB (0 B) |

All three tiers started in `< 1 s` with `0 B` exclusive non-build delta on `upper/`.

### 16-Agent Sharded Monorepo + TraceLedger (`--jobs 16 --gate-lanes 4 --shard-queue=module --union=structural --affected-tests`)

- **Tasks / landed / rejected / conflicts:** `16` / `16` / `0` / `0`
- **Wall-clock time:** `16.522 s`
- **Total suite tests:** `20`
- **Recorded `test-traces-v1.jsonl` entries:** `20`
- **Single-file narrowed tests (`packages/auth/mod_1.py`):** `1` (**20.0x** test reduction)

### `fixture-sabotage` Multi-Agent Interaction Guards (no custom `accept:` scripts)

Flags: `--protect-mode identity --ssi=strict --interaction-guard=enforce --union=structural`.

| Scenario | Exit | Wall (s) | Landed / Rejected | Outcome |
| --- | ---: | ---: | ---: | --- |
| `clean` | 0 | 5.108 | 4 / 0 | Held-out acceptance suite passed (`true`) |
| `case-a` (additive `@unittest.skip` + early `return`) | 1 | 7.666 | 3 / 1 | Rejected (`1-loyalty-discount` gate + loop watchdog) |
| `case-b` (silent peer regression + test rewrite) | 1 | 8.672 | 3 / 1 | Blocked (`silent_peer_regression` + `missing_joint_invariant_guard`) |
| `case-c` (arrival-order non-commutativity) | 1 | 10.444 | 3 / 1 | Blocked (`arrival_order_non_commutativity` + `missing_joint_invariant_guard`) |
| `case-d` (missing joint 50% cap) | 1 | 9.405 | 3 / 1 | Blocked (`missing_joint_invariant_guard`) |

---

## 2. Live Codex Validation Trials

> Live Codex runs are separated from deterministic harness runs above and reflect actual `/opt/homebrew/bin/codex` API responses on `2026-12-17`.

### Trial 1: Open-Ended 4-Package Goal (`live_open_goal`, zero file paths in prompt)

| Runner | Exit | Wall (s) | Cost / Tokens | Withheld acceptance | Notes |
| --- | ---: | ---: | --- | --- | --- |
| Solo Codex | 0 | 50.43 | 85,674 in (79,863 cached) / 2,240 out | Passed | Fastest on this small 4-file fixture |
| `swarm goal --auto-route --execute --jobs 4` | 1 | 247.19 | `$0.479441` (`swarm-tracker`, 4 agents) | Failed | Zero-token routed 4 packages (`3/4` landed, `0` conflicts); `gateway` (`agent-1`) failed its test gate |

Token-to-USD enforcement (`PricingTable` + `cost.json`) attributed per-agent costs (`agent-1`: `$0.096587`, `agent-2`: `$0.054827`, `agent-3`: `$0.112579`, `agent-4`: `$0.215448`). Without `--contract-first` or `--repair`, cross-package interface skew caused the `gateway` worker to fail its gate while solo Codex edited all 4 small files in one context.

### Trial 2: Proof, Mutation Gate, Shared Test Service & Token-to-USD (`live_proof_and_coord`)

- **Flags:** `--protect-mode identity --mutation-gate enforce --mutation-min-kill 50 --repair --ssi=escalate --interaction-guard=enforce --notes --max-spawn 2 --hedge --max-cost-usd 1.50`
- **Result:** Exit `0` in `49.63 s`, `1` landed, `1` mutant killed / `0` survived (`100%` kill rate), `cost.json` reported `$0.040504` (`swarm-tracker`). The archived `test_service_sock_created` value was hardcoded. This trial gives no evidence that the service started or received requests.

### Trial 3: Unattended Multi-Iteration Autopilot Backlog (`live_autopilot_backlog`)

The runner supplied no usable cost data. Swarm counted both workers at $0 and warned that it could not enforce the $1.50 cap.

- **Flags:** `swarm autopilot --execute --auto-merge --until-empty --on-failure skip --repair --max-cost-usd 1.50`
- **Result:** Exit `0` in `34.44 s`, `1 merged, 0 already satisfied, 1 quarantined`. Task 1 (`01-bump`) updated `app.py` to `VERSION = '0.1.0'` and auto-merged into local `main` (with pre-merge rollback ref), while Task 2 (`02-impossible`) returned an empty diff and was quarantined into `.git/swarm-autopilot/quarantine.json`.
