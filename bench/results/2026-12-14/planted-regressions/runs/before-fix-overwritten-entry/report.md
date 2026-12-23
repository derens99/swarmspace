Swarm: planted (2/2 tasks landed)

## Summary

**Merged into local main at c90f075**

| Metric | Value |
| --- | --- |
| Landed / Submitted | 2 / 2 |
| Wall Time | 3.1s |
| Gate Runs | 3 |
| Repairs | 0 |
| Total Cost (USD) | cost unknown |
| Branch | `planted` |
| Publication | published `refs/heads/planted` |
| Publication details | created new branch |

## Landed Blocks

| Agent | Commit | Intent | Resolution | Cost (USD) |
| --- | --- | --- | --- | --- |
| agent-1 | a5cfd89a | PLANTED_TASK: csv | - | cost unknown |
| agent-2 | c90f0753 | PLANTED_TASK: tsv | - | cost unknown |

### agent-1 (a5cfd89a)

- **Subject:** swarm(agent-1): PLANTED_TASK: csv
- **Intent:** PLANTED_TASK: csv
- **Changes:** files=formats
- **Resolution:** -
- **Time:** agent 0.1s, test 0.2s, repair 0.0s
- **Files touched:** 1
  - `formats`

### agent-2 (c90f0753)

- **Subject:** swarm(agent-2): PLANTED_TASK: tsv
- **Intent:** PLANTED_TASK: tsv
- **Changes:** files=list.sh
- **Resolution:** -
- **Time:** agent 1.6s, test 0.2s, repair 0.0s
- **Files touched:** 1
  - `list.sh`

## Rollback

Restore the pre-merge state:

```sh
swarm rollback $WORK/before-fix-overwritten-entry/repo refs/swarm/pre-merge/planted
```

Revert the run's commits:

```sh
git revert c5855e5070043ccc96901d7b1cbba014593f337a..c90f0753dbc09508c98b5eb413942e84c8f7ed96
```

