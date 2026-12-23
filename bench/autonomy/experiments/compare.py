"""Compare the old and scoped goal queues using Luna 6 High on the pilot failures."""
import argparse
import json
import os
from pathlib import Path
import shutil
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from cases import CASES, LIMIT, MODEL, SWIFT_APP, REVS, SWARM, UNITS
from run import HERE, attempt, digest
from worker import save, records


# Four pairs including a previously successful single-file control.
ORDER = [(key, arm) for i, key in enumerate(("S3","P3","S2","P4"))
         for arm in (("scoped","legacy") if i%2==0 else ("legacy","scoped"))]


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("swift_app", type=Path)
    p.add_argument("workspace", type=Path)
    p.add_argument("--legacy", required=True, type=Path)
    p.add_argument("--scoped", type=Path, default=HERE.parents[1]/"target/debug/swarm")
    p.add_argument("--codex", default=os.environ.get("CODEX_APP_RUNTIME_CLI_PATH") or shutil.which("codex"))
    args = p.parse_args()
    if not args.codex:
        p.error("specify --codex")
    root = args.workspace.resolve()
    if not root.is_relative_to("/private/tmp"):
        p.error("use a fresh private /private/tmp directory")
    os.umask(0o077)
    root.mkdir()
    bins = {"legacy":args.legacy.resolve(),"scoped":args.scoped.resolve()}
    sources = {SWARM:HERE.parents[1], SWIFT_APP:args.swift_app.resolve()}
    hashes = {name:digest(path) for name,path in bins.items()}
    hashes.update({f.name:digest(f) for f in [Path(__file__),*HERE.glob("*.py")]})
    save(root/"plan.json",dict(model=MODEL,effort="high",limit_s=LIMIT,limit_units=UNITS,
                               bases=REVS,order=ORDER,hashes=hashes))
    rows = []
    for key, arm in ORDER:
        case = CASES[key]
        row = attempt(root,key,arm,sources[case.repo],bins[arm],args.codex)
        trial = root/(key+"-"+arm)
        handoff = {}
        inspect = trial/"inspect0.json"
        if inspect.is_file():
            handoff = json.loads(inspect.read_text())["runs"][0].get("handoff") or {}
        resumed = trial/"resume.err"
        replay = resumed.is_file() and "without redispatch" in resumed.read_text(errors="replace")
        completed = (row["correct"] and row["seconds"]<=LIMIT and row["known"]
                     and row["units"]<=UNITS and not row["rescued"] and not row["safe_stop"])
        rows.append(dict(row, replay=replay, completed=completed, usage=records(trial),
                         assignments=handoff.get("task_paths",[])))
        save(root/"comparison.json",rows)


if __name__ == "__main__":
    main()
