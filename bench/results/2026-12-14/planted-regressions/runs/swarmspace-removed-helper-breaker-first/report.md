Swarm: planted (1/2 tasks landed)

## Summary

**Published to refs/heads/planted at 0ac0c80. No confirmed merge into local main.**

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

What the run records prove about `0ac0c805275d1c05f83b9b2f9da263215dbb54c1`:

| Claim | Result | Record |
| --- | --- | --- |
| Test gate | passed | `results.tsv` |
| agent-1 (shout.md) acceptance check | task did not land | `results.tsv` |
| agent-2 (cleanup.md) acceptance check | passed on the final commit | `results.tsv` |
| Final check | not configured | - |

**Unresolved:**

- agent-1 (shout.md) did not land

## Landed Blocks

| Agent | Commit | Intent | Resolution | Cost (USD) |
| --- | --- | --- | --- | --- |
| agent-2 | 0ac0c805 | PLANTED_TASK: cleanup | - | cost unknown |

### agent-2 (0ac0c805)

- **Subject:** swarm(agent-2): PLANTED_TASK: cleanup
- **Intent:** PLANTED_TASK: cleanup
- **Changes:** files=lib/common.sh
- **Resolution:** -
- **Time:** agent 0.1s, test 0.2s, repair 0.0s
- **Files touched:** 1
  - `lib/common.sh`

## Quarantined / Failed Tasks

Tasks excluded from the run's published or staged commits.

| Agent | Outcome | Task | Detail |
| --- | --- | --- | --- |
| agent-1 | tests_failed | PLANTED_TASK: shout | Acceptance check failed (see agent-1/test.log) |

## Rollback

Revert the run's commits:

```sh
git revert 318adb1c578294ce1f87be5bc1079d12cadf3771..0ac0c805275d1c05f83b9b2f9da263215dbb54c1
```

