"""Repeat only the seven automatic runs after review protocol changes.

The seven fresh solo controls in trials.csv are unchanged. Use compare.py
for a new paired experiment including fresh controls and the manual split.
"""
import json
import os
from pathlib import Path
import sys

from compare import BASE, HERE, make_goal, parse_cell, run


def main(dest, binary):
    os.umask(0o077)
    folder = Path(dest).resolve()
    folder.mkdir(mode=0o700, parents=True)
    binary = Path(binary).resolve(strict=True)
    plan = json.loads((HERE / "plan.json").read_text())
    for key, path in {"run.py": run.HERE / "run.py", "goals.py": run.BENCH_ROOT / "autonomy/goals.py",
                      "gate-sandbox.sh": run.WRAPPER, "compare.py": HERE / "compare.py",
                      "replay.py": HERE.parent / "solo-vs-auto/replay.py"}.items():
        assert run.digest(path) == plan["hashes"][key]
    plan["hashes"].update({"swarm": run.digest(binary), "final.py": run.digest(Path(__file__))})
    plan["order"] = [pair for pair in plan["order"] if pair[1] == "team"]
    run.check_frozen_plan(folder, plan)
    harness, wrapper = run.snapshot_harness(folder)
    rows = []
    for key, arm in plan["order"]:
        goal = make_goal(folder) if key == "R1" else run.LIVE_GOALS[key]
        row = run.run_autonomy_trial(
            folder, parse_cell(plan["model"]), key, 1, arm, goal, run.REPO_ROOT,
            BASE if key == "R1" else plan["base"], binary, harness / "model_matrix/run.py",
            wrapper, os.environ["CODEX_APP_RUNTIME_CLI_PATH"], {}, recommended_tier="medium",
            dry_run=False, rehearse=None, mutation_budget=8, mutation_min_kill=80,
            skip_mutation=True, independent_review=True, auto_route=True)
        rows.append(row)
        run.save_json(folder / "rows.json", rows)
        print(row["roles"], "claimed", row["claimed"], flush=True)


if __name__ == "__main__":
    main(*sys.argv[1:])
