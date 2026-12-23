Swarm: planted (2/3 tasks landed)

## Summary

**Published to refs/heads/planted at 1ab40c2. No confirmed merge into local main.**

| Metric | Value |
| --- | --- |
| Landed / Submitted | 2 / 3 |
| Wall Time | 4.0s |
| Gate Runs | 4 |
| Repairs | 0 |
| Total Cost (USD) | cost unknown |
| Branch | `planted` |
| Publication | published `refs/heads/planted` |
| Publication details | created new branch |

## Landed Blocks

| Agent | Commit | Intent | Resolution | Cost (USD) |
| --- | --- | --- | --- | --- |
| agent-3 | b082b835 | PLANTED_TASK: oneline | - | cost unknown |
| agent-2 | 1ab40c2e | PLANTED_TASK: count | - | cost unknown |

### agent-3 (b082b835)

- **Subject:** swarm(agent-3): PLANTED_TASK: oneline
- **Intent:** PLANTED_TASK: oneline
- **Changes:** files=list.sh,test.sh
- **Resolution:** -
- **Time:** agent 0.1s, test 0.2s, repair 0.0s
- **Files touched:** 2
  - `list.sh`
  - `test.sh`

### agent-2 (1ab40c2e)

- **Subject:** swarm(agent-2): PLANTED_TASK: count
- **Intent:** PLANTED_TASK: count
- **Changes:** files=count.sh
- **Resolution:** -
- **Time:** agent 3.1s, test 0.2s, repair 0.0s
- **Files touched:** 1
  - `count.sh`

## Quarantined / Failed Tasks

Tasks excluded from the run's published or staged commits.

| Agent | Outcome | Task | Detail |
| --- | --- | --- | --- |
| agent-1 | tests_failed | PLANTED_TASK: report | Acceptance check failed (see agent-1/test.log) |

## Rollback

Revert the run's commits:

```sh
git revert 843b55a0898c8d10054a64a1c50c9a97a7dab0b9..1ab40c2e42a932dac81a24c38f177fe318e130e6
```

