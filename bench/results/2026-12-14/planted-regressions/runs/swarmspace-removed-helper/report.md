Swarm: planted (2/2 tasks landed)

## Summary

**A landed task's acceptance check failed on the combined commit before merge. Check local main and refs/heads/planted. Review the merge-accept logs.**

| Metric | Value |
| --- | --- |
| Landed / Submitted | 2 / 2 |
| Wall Time | 2.6s |
| Gate Runs | 3 |
| Repairs | 0 |
| Total Cost (USD) | cost unknown |
| Branch | `planted` |
| Publication | published `refs/heads/planted` |
| Publication details | created new branch |

## Verification

What the run records prove about `9e1cb3d751000f1e7f1957b38ccb04182ec73173`:

| Claim | Result | Record |
| --- | --- | --- |
| Test gate | passed | `results.tsv` |
| agent-1 (shout.md) acceptance check | **failed** on the final commit | `merge-accept-1.log` |
| agent-2 (cleanup.md) acceptance check | passed on the final commit | `merge-accept-2.log` |
| Final check | not run: an acceptance check failed | - |

**Unresolved:**

- agent-1 (shout.md) fails its acceptance check on the final commit

## Landed Blocks

| Agent | Commit | Intent | Resolution | Cost (USD) |
| --- | --- | --- | --- | --- |
| agent-1 | 18f27acf | PLANTED_TASK: shout | - | cost unknown |
| agent-2 | 9e1cb3d7 | PLANTED_TASK: cleanup | - | cost unknown |

### agent-1 (18f27acf)

- **Subject:** swarm(agent-1): PLANTED_TASK: shout
- **Intent:** PLANTED_TASK: shout
- **Changes:** files=shout.sh
- **Resolution:** -
- **Time:** agent 0.1s, test 0.2s, repair 0.0s
- **Files touched:** 1
  - `shout.sh`

### agent-2 (9e1cb3d7)

- **Subject:** swarm(agent-2): PLANTED_TASK: cleanup
- **Intent:** PLANTED_TASK: cleanup
- **Changes:** files=lib/common.sh
- **Resolution:** -
- **Time:** agent 1.6s, test 0.2s, repair 0.0s
- **Files touched:** 1
  - `lib/common.sh`

## Rollback

Revert the run's commits:

```sh
git revert ee09ca8462a72961a96b8fcfe8e96af348c89d0e..9e1cb3d751000f1e7f1957b38ccb04182ec73173
```

