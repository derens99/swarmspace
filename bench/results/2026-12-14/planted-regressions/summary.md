| Arm | Stopped, breaker last | Stopped, breaker first | Shipped broken | Controls merged | False stops |
| --- | ---: | ---: | ---: | ---: | ---: |
| swarmspace | 4/4 | 3/3 | 0 | 3/3 | 0 |
| before-fix | 0/4 | 3/3 | 4 | 3/3 | 0 |
| worktrees | 0/4 | 3/3 | 4 | 3/3 | 0 |

| Case | Landing order | swarmspace | before-fix | worktrees |
| --- | --- | --- | --- | --- |
| overwritten-entry | csv, tsv | stopped | **shipped broken** (csv) | **shipped broken** (csv) |
| changed-default | export, semicolon | stopped | **shipped broken** (export) | **shipped broken** (export) |
| changed-default | semicolon, export | stopped | stopped | stopped |
| removed-helper | shout, cleanup | stopped | **shipped broken** (shout) | **shipped broken** (shout) |
| removed-helper | cleanup, shout | stopped | stopped | stopped |
| changed-output | report, count, oneline | stopped | **shipped broken** (report) | **shipped broken** (report) |
| changed-output | oneline, report, count | stopped | stopped | stopped |
| independent | control | merged | merged | merged |
| dependent | control | merged | merged | merged |
| three-independent | control | merged | merged | merged |
