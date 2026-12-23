Swarm: planted (2/2 tasks landed)

## Summary

**Merged into local main at 2e1e64d**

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
| agent-1 | 6aa8c70e | PLANTED_TASK: export | - | cost unknown |
| agent-2 | 2e1e64d9 | PLANTED_TASK: semicolon | - | cost unknown |

### agent-1 (6aa8c70e)

- **Subject:** swarm(agent-1): PLANTED_TASK: export
- **Intent:** PLANTED_TASK: export
- **Changes:** files=export.sh
- **Resolution:** -
- **Time:** agent 0.1s, test 0.2s, repair 0.0s
- **Files touched:** 1
  - `export.sh`

### agent-2 (2e1e64d9)

- **Subject:** swarm(agent-2): PLANTED_TASK: semicolon
- **Intent:** PLANTED_TASK: semicolon
- **Changes:** files=config/sep,test.sh
- **Resolution:** -
- **Time:** agent 1.5s, test 0.2s, repair 0.0s
- **Files touched:** 2
  - `config/sep`
  - `test.sh`

## Rollback

Restore the pre-merge state:

```sh
swarm rollback $WORK/before-fix-changed-default/repo refs/swarm/pre-merge/planted
```

Revert the run's commits:

```sh
git revert b59fbfad2c3553404431859c336794cc8ff7ddf1..2e1e64d9888f6720627859302a18c1197c0200fe
```

