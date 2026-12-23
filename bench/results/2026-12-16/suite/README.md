# Can project-level scheduling beat one Codex session?

Use solo for a single request or a tightly coupled change. For an existing
backlog of independent fixes with strong checks, try three workers on a
review branch. This comparison found a small aggregate speed advantage
and more independently verified fixes. Only one of eight pairs had both
advantages at once. The team used 89% more weighted tokens and neither
workflow finished a whole backlog.

Each workflow attempted the same 29 historical issues twice. Three
Swarmspace workers operated on groups derived from the failing public
checks. Each received its own examples and source excerpts. One solo
Codex session handled each entire backlog. All model calls used GPT-6
Luna at medium effort. Neither workflow had an editing retry or a model
reviewer. The controller ran tests. Every score is for the final combined
submission, with further upstream checks withheld from both workflows.

| Eight pairs | Solo | Swarmspace |
|---|---:|---:|
| Public examples passed | 30/58 | 45/58 |
| Also passed the independent grader | 23/58 | 31/58 |
| Complete backlogs | 0/8 | 0/8 |
| Total wall time | 325.68 s | 315.98 s |
| Seconds per graded fix | 14.16 | 10.19 |
| Model sessions | 8 | 24 |
| Weighted token units | 2,887,638 | 5,445,197 |
| Submissions with no changes | 1 | 0 |
| Completion signals on incomplete branches | 2 | 1 |

Each fix needs a valid submission, a passing project gate, its public
example and its private upstream tests on the same tree. A fresh input
token counts 10 units, a cached input 1 and an output 50. These are usage
proxies. The time and usage ceilings per workflow per backlog were 360
seconds and 2.5 million units. Time includes coordination, model work,
public checks, integration and freezing the submission. Preparing the
task and a qualified grader, and running the withheld grader, are excluded.

## Where the advantage came from

| Batch | Round | First | Solo passed | Team passed | Solo seconds | Team seconds |
|---|---:|---|---:|---:|---:|---:|
| A | 1 | solo | 3/5 | 3/5 | 42.58 | 32.30 |
| B | 1 | team | 4/7 | 4/7 | 26.59 | 37.72 |
| C | 1 | solo | 0/8 | 6/8 | 14.57 | 36.20 |
| F | 1 | team | 3/9 | 4/9 | 68.28 | 46.07 |
| A | 2 | team | 3/5 | 3/5 | 54.91 | 29.64 |
| B | 2 | solo | 6/7 | 2/7 | 57.94 | 37.96 |
| C | 2 | team | 2/8 | 6/8 | 22.56 | 27.89 |
| F | 2 | solo | 2/9 | 3/9 | 38.25 | 68.20 |

- **Sensitivity to stopping early.** In C round 1, solo reported a
  permission problem and made no edits. Both harnesses configured writes
  to the assigned files. This one pair accounts for six of the eight net
  extra fixes. Across the seven pairs where both changed files, the team
  solved 25/50 in 279.78 seconds and solo solved 23/50 in 311.11 seconds.
  The team used 1.77 times the weighted tokens in this subset.
- **Variation by repository.** On Boltons (A–C), the team solved 24/40
  in 201.71 seconds against 18/40 in 219.15 solo. Excluding the empty
  submission makes that 18/32 for both. On Faker (F), the team solved
  7/18 in 114.27 seconds and solo solved 5/18 in 106.53.
- **Integration cost.** In B round 2, an indentation error in a set
  method stopped collection of a project test. The queue rejected that
  worker's entire submission, which also included numeric changes.
  Grouping at the file dependency boundary can protect unrelated work
  even when one model is responsible for several changes. This experiment
  retained the original per-worker integration unit.
- **Public checks missed failures.** In F round 1 the team passed every
  public example. Only four of the nine fixes passed the private grader.
  The private grader itself checks selected cases. For instance, F04 also
  requests a type stub that runtime tests cannot fully validate.
  Solo's two DONE responses and the coordinator's verified verdict all
  referred to incomplete branches.

These were four constructed backlogs on two existing Python projects.
The issue attempts share code, graders and repetitions. They are not
independent samples. Team and solo received the same requirements and
examples. The team had supplied ownership information, extra inference
and more opportunities to make progress if one session stopped. We cannot
isolate the effect of source retrieval or infer a general wall-time win.
The earlier [three-worker trials](../backlog/README.md) solved more
Boltons issues than this team did. Fresh model samples, prompt changes
and the checkout location complicate any comparison across experiments.

## Evidence

[Design, research and reproduction](notes.md) · [Protocol](protocol.md) ·
[Plan](plan.json) · [Controls](controls.json) · [Results](results.json) ·
[Scoring audit](audit.py) · [Larger experiment](scale/protocol.md)

The [driver](compare.py) initially imported a different reporting module
after saving the first result. We retained that submission, fixed the
import and resumed from the validated prefix. The [initial plan](initial-plan.json)
and [driver changes](resume.patch) document the interruption. The order,
runner, limits, tasks, submissions and scoring were unchanged.
