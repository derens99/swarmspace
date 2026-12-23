Swarm: planted (1/2 tasks landed)

## Summary

**Published to refs/heads/planted at a11c878. No confirmed merge into local main.**

| Metric | Value |
| --- | --- |
| Landed / Submitted | 1 / 2 |
| Wall Time | 2.5s |
| Gate Runs | 3 |
| Repairs | 0 |
| Total Cost (USD) | cost unknown |
| Branch | `planted` |
| Publication | published `refs/heads/planted` |
| Publication details | created new branch |

## Landed Blocks

| Agent | Commit | Intent | Resolution | Cost (USD) |
| --- | --- | --- | --- | --- |
| agent-2 | a11c878a | PLANTED_TASK: cleanup | - | cost unknown |

### agent-2 (a11c878a)

- **Subject:** swarm(agent-2): PLANTED_TASK: cleanup
- **Intent:** PLANTED_TASK: cleanup
- **Changes:** files=lib/common.sh
- **Resolution:** -
- **Time:** agent 0.1s, test 0.2s, repair 0.0s
- **Files touched:** 1
  - `lib/common.sh`

## Quarantined / Failed Tasks

Tasks excluded from the run's published or staged commits.

| Agent | Outcome | Task | Detail |
| --- | --- | --- | --- |
| agent-1 | tests_failed | PLANTED_TASK: shout | Acceptance check failed (see agent-1/test.log) |

## Rollback

Revert the run's commits:

```sh
git revert 33ed130c734a739ef568186b6cc6c2f67c081019..a11c878ae38b23897e125d80d2197770367c0ea7
```

