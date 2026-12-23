Swarm: planted (2/2 tasks landed)

## Summary

**Merged into local main at dd3bd02**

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

What the run records prove about `dd3bd02b227b6add5b58928856b8453956da69a4`:

| Claim | Result | Record |
| --- | --- | --- |
| Test gate | passed | `results.tsv` |
| agent-1 (csv.md) acceptance check | passed on the final commit | `merge-accept-1.log` |
| agent-2 (tsv.md) acceptance check | passed on the final commit | `merge-accept-2.log` |
| Final check | not configured | - |

**Ready for review.**

## Landed Blocks

| Agent | Commit | Intent | Resolution | Cost (USD) |
| --- | --- | --- | --- | --- |
| agent-1 | c94457f8 | PLANTED_TASK: csv | - | cost unknown |
| agent-2 | dd3bd02b | PLANTED_TASK: tsv | - | cost unknown |

### agent-1 (c94457f8)

- **Subject:** swarm(agent-1): PLANTED_TASK: csv
- **Intent:** PLANTED_TASK: csv
- **Changes:** files=formats
- **Resolution:** -
- **Time:** agent 0.1s, test 0.2s, repair 0.0s
- **Files touched:** 1
  - `formats`

### agent-2 (dd3bd02b)

- **Subject:** swarm(agent-2): PLANTED_TASK: tsv
- **Intent:** PLANTED_TASK: tsv
- **Changes:** files=formats
- **Resolution:** -
- **Time:** agent 1.6s, test 0.2s, repair 0.0s
- **Files touched:** 1
  - `formats`

## Rollback

Restore the pre-merge state:

```sh
swarm rollback $WORK/swarmspace-dependent/repo refs/swarm/pre-merge/planted
```

Revert the run's commits:

```sh
git revert a06fbcd415eb5936ee1044a065bf540d1cfeb41f..dd3bd02b227b6add5b58928856b8453956da69a4
```

