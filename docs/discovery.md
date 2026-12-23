# Find and repair CLI issues in Swarmspace

Use this workflow to look for previously unknown problems in Swarmspace's
local CLI. You choose whether to allow repairs. Investigators supply both
the expected behavior and the examples that demonstrate it. If you already
have requirements, use [a pinned improvement policy](improvement.md).
For probes of internal functions and benchmark tooling, see
[repository discovery](repository-discovery.md).

From the root of a trusted checkout, choose one command.

```sh
# Pay for discovery and triage, then stop with a ranked list.
sh scripts/discover-self.sh --audit

# Start a new discovery run and allow repairs on a local review branch.
sh scripts/discover-self.sh --execute
```

**Both commands can spend Codex credits.** The offline alternative for known
behaviors is `sh scripts/improve-self.sh`. Discovery requires a working Codex
CLI and the pinned Rust toolchain. Set `CODEX_BIN` to an absolute executable
path to override the default. The script builds the coordinator and probes
from local source, then tests committed HEAD. Run it on a clean checkout.
Keep `SWARM_HOME` outside the repository and outside private Linux `/tmp`.
The default is `~/.swarm`. Each invocation creates a private
`discovery.*` directory there and prints the location on stderr.

## Limits per invocation

| Stage | Workers | Time limit | Estimated spend limit |
| --- | ---: | ---: | ---: |
| Investigation | 3 | 950 seconds | $3 |
| Replay | 0 | 30 minutes | $0 |
| Independent triage | 1 | 950 seconds | $1 |
| Repair, only with `--execute` | up to 3 at a time for 4 rounds | 30 minutes | $3 |

The limits apply to individual stages. Reported costs may lag behind actual
spend. Set provider limits if you need a hard ceiling. Allow time for local
builds and tests. Avoid concurrent test suites on the same machine.

## How a report becomes a repair

1. Three isolated investigators read the current program, documentation
   and tests. Each can submit up to two findings in its
   [area](../selfhost/discovery/areas.tsv), including an expected outcome
   and a nearby working control. Empty submissions are valid.
2. The driver checks the committed diff and accepts only bounded regular
   JSON blobs. The [input format](../selfhost/discovery/investigate.txt)
   permits explicit CLI arguments, small text fixtures, an exit code and
   literal output assertions. The driver chooses the executable and the
   gate commands. It restricts changes to the
   [approved Rust files](../selfhost/discovery/paths.txt). Unsupported
   commands, unexpected changes or a malformed report stop the run.
3. A frozen probe runs each example and control twice in fresh repositories.
   Differences in exit code or which assertions matched stop the run.
   A screen failure means the example reproducibly missed its expectation
   while the control passed. A passing screen entry is ineligible for repair.
4. A separate [reviewer](../selfhost/discovery/rank.txt) checks each claim
   against source and documentation, rejects weak or duplicate reports
   and orders the rest. The reviewer can select IDs and explain its
   decisions. Only reproduced findings can enter the repair policy.
5. The existing `swarm improve` queue starts again at the pinned commit.
   It checks the original examples and protects their controls before
   dispatch. After each round it checks all accepted cases again.
   Repair workers cannot modify the external test policy. The project
   gate runs formatting, Clippy and CLI unit tests. A failed control,
   regression or stalled campaign stops work for inspection.

## Read the evidence

The directory contains the two queue runs (`scouts/` and `rank/`), the
collected `findings.json`, `screen-report.json`, `rank.json` and ordered
`selected.json`. If nobody submits a finding, the script prints `[]` and
skips replay and triage. When there are approved cases, `repairs.json` is
the external policy. In execution mode, read `repair-report.json` and the
per-round evidence under `state/improvements/`. The evidence branches
contain reports only. Review the repair tip with `git diff <base> <tip>`.
No branch is automatically merged, pushed or installed.

The examples exercise bounded read-only CLI behavior. An apparent
disagreement can reflect ambiguous documentation or output formatting.
The agents can miss bugs and the reviewer can be wrong. Treat reports,
candidate code and tests as untrusted. Review the diff and run
`sh scripts/verify.sh` separately on a reviewed checkout before integration.
See the [security model](../SECURITY.md) and
[local experiment results](experiments/2026-12-19.md).
