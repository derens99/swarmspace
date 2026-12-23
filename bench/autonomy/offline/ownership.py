"""Replay S3 unfiltered, with manual selection and with native queue enforcement."""
import argparse
import json
import os
from pathlib import Path
import shlex
import sys
import tempfile
import time

sys.path.insert(0,str(Path(__file__).resolve().parents[1]))
from cases import CASES, REVS, SWARM, DAG, RUN
from run import HERE, checkout, freeze, grade, probe, run_process, save

FIXTURE = HERE.parent / "results/2026-12-14/autonomy/ownership"

# Substitute fixed patches for the two model calls in the final dispatch.
# Wait for task one to reach the queue first, without making task two depend on it.
RUNNER = """set -eu
case "$(cat)" in
  *'You are the planner for a swarm'*)
    printf '%s\\n' '=== TASK: completed-slots ===' 'Apply slot patch.' \
        'Target files:' '- crates/swarm-queue/src/run_results.rs' \
        '=== TASK: remaining-waves ===' 'Apply wave patch.' \
        'Target files:' '- crates/swarm-queue/src/dag.rs' ;;
  *'Apply slot patch.'*)
    git -c core.hooksPath=/dev/null apply "$1/first.patch" ;;
  *'Apply wave patch.'*)
    if [ "$2" = scoped ]; then
      git -c core.hooksPath=/dev/null apply --include=crates/swarm-queue/src/dag.rs "$1/second.patch"
    else
      git -c core.hooksPath=/dev/null apply "$1/second.patch"
    fi ;;
  *) exit 1 ;;
esac
"""


def replay(root, binary, mode):
    root.mkdir()
    os.environ["SWARM_HOME"] = str(root/"home")
    base = REVS[SWARM]
    checkout(HERE.parents[1], root/"repo", base)
    (root/"fixture.sh").write_text(RUNNER)
    case = CASES["S3"]
    assert set(case.files)=={DAG, RUN}
    policy = dict(repository=str(root/"repo"), timeout_s=120,
                  checks=[dict(name="public example", command=shlex.join(probe(root,"S3","example")),
                               example=" ".join(case.visible.splitlines()), preserve=False)],
                  repair_paths=case.files)
    if mode == "queue":
        policy["work_paths"] = case.files
    save(root/"policy.json",policy)
    rc = run_process(root,[binary,"goal",case.goal(),".","--execute","--json","--policy",root/"policy.json",
                           "--test",shlex.join(probe(root,"S3","gate")),"--max-tasks","2","--jobs","1",
                           "--","sh",root/"fixture.sh",FIXTURE,mode],"goal",time.monotonic()+120)
    tip, valid, changed = freeze(root,case,"swarm",base)
    outcomes = [line.split("\t")[1] for line in (root/"goal.err").read_text().splitlines()
                if line.startswith(("agent-1\t","agent-2\t"))]
    return dict(mode=mode, exit_code=rc, outcomes=outcomes, changed=changed,
                checks=grade(root,"S3",tip,valid,changed))


def main():
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument("--swarm", type=Path, default=HERE.parents[1]/"target/debug/swarm")
    args=p.parse_args()
    with tempfile.TemporaryDirectory(dir="/private/tmp") as root:
        rows = [replay(Path(root)/mode,args.swarm.resolve(),mode)
                for mode in ("original","scoped","queue")]
        print(json.dumps(rows,indent=2))
        if (rows[0]["outcomes"]!=["accepted","conflict"] or rows[0]["checks"].get("example") is not False
                or rows[1]["outcomes"]!=["accepted","accepted"] or rows[1]["exit_code"]
                or not rows[1]["checks"] or not all(rows[1]["checks"].values())
                or rows[2] != dict(rows[1],mode="queue")):
            sys.exit("S3 ownership replay did not reproduce the expected difference")


if __name__=="__main__":
    main()
