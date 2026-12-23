Swarm: planted (2/3 tasks landed)

## Summary

**Published to refs/heads/planted at 8f09232. No confirmed merge into local main.**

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

## Verification

What the run records prove about `8f0923206d87d30a1f307169e344b0c6fbe1647a`:

| Claim | Result | Record |
| --- | --- | --- |
| Test gate | passed | `results.tsv` |
| agent-1 (report.md) acceptance check | task did not land | `results.tsv` |
| agent-2 (count.md) acceptance check | passed on the final commit | `results.tsv` |
| agent-3 (oneline.md) acceptance check | passed when the task landed; not run on the final commit | `results.tsv` |
| Final check | not configured | - |

**Unresolved:**

- agent-1 (report.md) did not land
- agent-3 (oneline.md) was not checked on the final commit

## Landed Blocks

| Agent | Commit | Intent | Resolution | Cost (USD) |
| --- | --- | --- | --- | --- |
| agent-3 | 40fe1f53 | PLANTED_TASK: oneline | - | cost unknown |
| agent-2 | 8f092320 | PLANTED_TASK: count | - | cost unknown |

### agent-3 (40fe1f53)

- **Subject:** swarm(agent-3): PLANTED_TASK: oneline
- **Intent:** PLANTED_TASK: oneline
- **Changes:** files=list.sh,test.sh
- **Resolution:** -
- **Time:** agent 0.1s, test 0.2s, repair 0.0s
- **Files touched:** 2
  - `list.sh`
  - `test.sh`

### agent-2 (8f092320)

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
git revert 027445568288519df26aff28c0db277723b06869..8f0923206d87d30a1f307169e344b0c6fbe1647a
```

