Swarm: planted (1/2 tasks landed)

## Summary

**Published to refs/heads/planted at e2bc4f3. No confirmed merge into local main.**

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

## Verification

What the run records prove about `e2bc4f32fea44eb049096bb925b012502f5e5ea0`:

| Claim | Result | Record |
| --- | --- | --- |
| Test gate | passed | `results.tsv` |
| agent-1 (export.md) acceptance check | task did not land | `results.tsv` |
| agent-2 (semicolon.md) acceptance check | passed on the final commit | `results.tsv` |
| Final check | not configured | - |

**Unresolved:**

- agent-1 (export.md) did not land

## Landed Blocks

| Agent | Commit | Intent | Resolution | Cost (USD) |
| --- | --- | --- | --- | --- |
| agent-2 | e2bc4f32 | PLANTED_TASK: semicolon | - | cost unknown |

### agent-2 (e2bc4f32)

- **Subject:** swarm(agent-2): PLANTED_TASK: semicolon
- **Intent:** PLANTED_TASK: semicolon
- **Changes:** files=config/sep,test.sh
- **Resolution:** -
- **Time:** agent 0.1s, test 0.2s, repair 0.0s
- **Files touched:** 2
  - `config/sep`
  - `test.sh`

## Quarantined / Failed Tasks

Tasks excluded from the run's published or staged commits.

| Agent | Outcome | Task | Detail |
| --- | --- | --- | --- |
| agent-1 | tests_failed | PLANTED_TASK: export | Acceptance check failed (see agent-1/test.log) |

## Rollback

Revert the run's commits:

```sh
git revert 75c2b0b183665730d183a13f7795d20cd39d4fda..e2bc4f32fea44eb049096bb925b012502f5e5ea0
```

