Swarm: planted (2/2 tasks landed)

## Summary

**Merged into local main at 592a526**

| Metric | Value |
| --- | --- |
| Landed / Submitted | 2 / 2 |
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
| agent-1 | 6eb035bd | PLANTED_TASK: shout | - | cost unknown |
| agent-2 | 592a5265 | PLANTED_TASK: tidy | - | cost unknown |

### agent-1 (6eb035bd)

- **Subject:** swarm(agent-1): PLANTED_TASK: shout
- **Intent:** PLANTED_TASK: shout
- **Changes:** files=shout.sh
- **Resolution:** -
- **Time:** agent 0.1s, test 0.2s, repair 0.0s
- **Files touched:** 1
  - `shout.sh`

### agent-2 (592a5265)

- **Subject:** swarm(agent-2): PLANTED_TASK: tidy
- **Intent:** PLANTED_TASK: tidy
- **Changes:** files=tidy.sh
- **Resolution:** -
- **Time:** agent 1.6s, test 0.2s, repair 0.0s
- **Files touched:** 1
  - `tidy.sh`

## Rollback

Restore the pre-merge state:

```sh
swarm rollback $WORK/before-fix-independent/repo refs/swarm/pre-merge/planted
```

Revert the run's commits:

```sh
git revert a6061d44f6522cb0aa198b1352ba2016fd59cb4f..592a5265230bc845be9ec69e42c7bb84156b6aa3
```

