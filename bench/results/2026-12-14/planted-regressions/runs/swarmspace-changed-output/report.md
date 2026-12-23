Swarm: planted (3/3 tasks landed)

## Summary

**A landed task's acceptance check failed on the combined commit before merge. Check local main and refs/heads/planted. Review the merge-accept logs.**

| Metric | Value |
| --- | --- |
| Landed / Submitted | 3 / 3 |
| Wall Time | 4.0s |
| Gate Runs | 4 |
| Repairs | 0 |
| Total Cost (USD) | cost unknown |
| Branch | `planted` |
| Publication | published `refs/heads/planted` |
| Publication details | created new branch |

## Verification

What the run records prove about `c3b0ba063df3ad5b81316516da4a61132dc14981`:

| Claim | Result | Record |
| --- | --- | --- |
| Test gate | passed | `results.tsv` |
| agent-1 (report.md) acceptance check | **failed** on the final commit | `merge-accept-1.log` |
| agent-2 (count.md) acceptance check | passed on the final commit | `merge-accept-2.log` |
| agent-3 (oneline.md) acceptance check | passed on the final commit | `merge-accept-3.log` |
| Final check | not run: an acceptance check failed | - |

**Unresolved:**

- agent-1 (report.md) fails its acceptance check on the final commit

## Landed Blocks

| Agent | Commit | Intent | Resolution | Cost (USD) |
| --- | --- | --- | --- | --- |
| agent-1 | 26d8c87f | PLANTED_TASK: report | - | cost unknown |
| agent-2 | 2bf9b721 | PLANTED_TASK: count | - | cost unknown |
| agent-3 | c3b0ba06 | PLANTED_TASK: oneline | - | cost unknown |

### agent-1 (26d8c87f)

- **Subject:** swarm(agent-1): PLANTED_TASK: report
- **Intent:** PLANTED_TASK: report
- **Changes:** files=report.sh
- **Resolution:** -
- **Time:** agent 0.1s, test 0.2s, repair 0.0s
- **Files touched:** 1
  - `report.sh`

### agent-2 (2bf9b721)

- **Subject:** swarm(agent-2): PLANTED_TASK: count
- **Intent:** PLANTED_TASK: count
- **Changes:** files=count.sh
- **Resolution:** -
- **Time:** agent 1.6s, test 0.2s, repair 0.0s
- **Files touched:** 1
  - `count.sh`

### agent-3 (c3b0ba06)

- **Subject:** swarm(agent-3): PLANTED_TASK: oneline
- **Intent:** PLANTED_TASK: oneline
- **Changes:** files=list.sh,test.sh
- **Resolution:** -
- **Time:** agent 3.1s, test 0.2s, repair 0.0s
- **Files touched:** 2
  - `list.sh`
  - `test.sh`

## Rollback

Revert the run's commits:

```sh
git revert 0ed9b313381bfcc24e2d23e2ac665817c6bcc033..c3b0ba063df3ad5b81316516da4a61132dc14981
```

