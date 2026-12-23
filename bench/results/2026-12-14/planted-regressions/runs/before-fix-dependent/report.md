Swarm: planted (2/2 tasks landed)

## Summary

**Merged into local main at 0b38f10**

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
| agent-1 | 945e869c | PLANTED_TASK: csv | - | cost unknown |
| agent-2 | 0b38f10e | PLANTED_TASK: tsv | - | cost unknown |

### agent-1 (945e869c)

- **Subject:** swarm(agent-1): PLANTED_TASK: csv
- **Intent:** PLANTED_TASK: csv
- **Changes:** files=formats
- **Resolution:** -
- **Time:** agent 0.1s, test 0.2s, repair 0.0s
- **Files touched:** 1
  - `formats`

### agent-2 (0b38f10e)

- **Subject:** swarm(agent-2): PLANTED_TASK: tsv
- **Intent:** PLANTED_TASK: tsv
- **Changes:** files=formats
- **Resolution:** -
- **Time:** agent 1.5s, test 0.2s, repair 0.0s
- **Files touched:** 1
  - `formats`

## Rollback

Restore the pre-merge state:

```sh
swarm rollback $WORK/before-fix-dependent/repo refs/swarm/pre-merge/planted
```

Revert the run's commits:

```sh
git revert 17fd10c5fd06c9bc3500e8ca3f7c7df4abbb9abb..0b38f10e5bce6c304c434af74660fafff8919193
```

