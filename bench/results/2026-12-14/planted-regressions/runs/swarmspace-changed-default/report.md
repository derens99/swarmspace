Swarm: planted (2/2 tasks landed)

## Summary

**A landed task's acceptance check failed on the combined commit before merge. Check local main and refs/heads/planted. Review the merge-accept logs.**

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

## Verification

What the run records prove about `6fa6accce86eec9ef31be01e06b7a4b3bce7f01b`:

| Claim | Result | Record |
| --- | --- | --- |
| Test gate | passed | `results.tsv` |
| agent-1 (export.md) acceptance check | **failed** on the final commit | `merge-accept-1.log` |
| agent-2 (semicolon.md) acceptance check | passed on the final commit | `merge-accept-2.log` |
| Final check | not run: an acceptance check failed | - |

**Unresolved:**

- agent-1 (export.md) fails its acceptance check on the final commit

## Landed Blocks

| Agent | Commit | Intent | Resolution | Cost (USD) |
| --- | --- | --- | --- | --- |
| agent-1 | 74e3a7c3 | PLANTED_TASK: export | - | cost unknown |
| agent-2 | 6fa6accc | PLANTED_TASK: semicolon | - | cost unknown |

### agent-1 (74e3a7c3)

- **Subject:** swarm(agent-1): PLANTED_TASK: export
- **Intent:** PLANTED_TASK: export
- **Changes:** files=export.sh
- **Resolution:** -
- **Time:** agent 0.1s, test 0.2s, repair 0.0s
- **Files touched:** 1
  - `export.sh`

### agent-2 (6fa6accc)

- **Subject:** swarm(agent-2): PLANTED_TASK: semicolon
- **Intent:** PLANTED_TASK: semicolon
- **Changes:** files=config/sep,test.sh
- **Resolution:** -
- **Time:** agent 1.6s, test 0.2s, repair 0.0s
- **Files touched:** 2
  - `config/sep`
  - `test.sh`

## Rollback

Revert the run's commits:

```sh
git revert 94489c763edc764ef9c25caec45c7d99a9a95c79..6fa6accce86eec9ef31be01e06b7a4b3bce7f01b
```

