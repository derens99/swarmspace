Swarm: planted (2/2 tasks landed)

## Summary

**A landed task's acceptance check failed on the combined commit before merge. Check local main and refs/heads/planted. Review the merge-accept logs.**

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

## Verification

What the run records prove about `9d32a7a14537b13a7e41ea105d6d0b7f232bb45d`:

| Claim | Result | Record |
| --- | --- | --- |
| Test gate | passed | `results.tsv` |
| agent-1 (csv.md) acceptance check | **failed** on the final commit | `merge-accept-1.log` |
| agent-2 (tsv.md) acceptance check | passed on the final commit | `merge-accept-2.log` |
| Final check | not run: an acceptance check failed | - |

**Unresolved:**

- agent-1 (csv.md) fails its acceptance check on the final commit

## Landed Blocks

| Agent | Commit | Intent | Resolution | Cost (USD) |
| --- | --- | --- | --- | --- |
| agent-1 | 937d4ec1 | PLANTED_TASK: csv | - | cost unknown |
| agent-2 | 9d32a7a1 | PLANTED_TASK: tsv | - | cost unknown |

### agent-1 (937d4ec1)

- **Subject:** swarm(agent-1): PLANTED_TASK: csv
- **Intent:** PLANTED_TASK: csv
- **Changes:** files=formats
- **Resolution:** -
- **Time:** agent 0.1s, test 0.2s, repair 0.0s
- **Files touched:** 1
  - `formats`

### agent-2 (9d32a7a1)

- **Subject:** swarm(agent-2): PLANTED_TASK: tsv
- **Intent:** PLANTED_TASK: tsv
- **Changes:** files=list.sh
- **Resolution:** -
- **Time:** agent 1.6s, test 0.2s, repair 0.0s
- **Files touched:** 1
  - `list.sh`

## Rollback

Revert the run's commits:

```sh
git revert 35f8f2f44633d5a60b0f070d8495d9441831ea2f..9d32a7a14537b13a7e41ea105d6d0b7f232bb45d
```

