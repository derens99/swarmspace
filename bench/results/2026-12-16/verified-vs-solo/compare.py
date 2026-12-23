"""Run the previous seven pairs in their original order plus the manual split."""
import hashlib
import json
import os
from pathlib import Path
import sys

HERE = Path(__file__).resolve().parent
FIRST = HERE.parent / "solo-vs-auto"
sys.path.insert(0, str(FIRST))
from replay import BASE, make_goal, parse_cell, run, split_runner


def main(dest, binary):
    os.umask(0o077)
    folder = Path(dest).resolve()
    folder.mkdir(mode=0o700, parents=True)
    binary = Path(binary).resolve(strict=True)
    original = json.loads((FIRST / "plan.json").read_text())
    cell = parse_cell(original["cells"][0]["spec"])
    order = [(k, arm) for k, _, arm, _ in original["order"]]
    order.extend(("R1", arm) for arm in original["replay"]["order"])
    sources = {
        "swarm": binary, "compare.py": Path(__file__), "replay.py": FIRST / "replay.py",
        "goals.py": run.BENCH_ROOT / "autonomy/goals.py", "run.py": run.HERE / "run.py",
        "gate-sandbox.sh": run.WRAPPER,
    }
    hashes = {k: hashlib.sha256(v.read_bytes()).hexdigest() for k, v in sources.items()}
    assert hashes["goals.py"] == original["hashes"]["autonomy/goals.py"]
    assert hashes["replay.py"] == original["replay"]["sha256"]
    assert hashes["gate-sandbox.sh"] == original["hashes"]["gate-sandbox.sh"]
    plan = dict(order=order, hashes=hashes, model=cell.spec, base=original["bases"]["swarmspace"],
                replay_base=BASE, independent_review=True, public_check_feedback=True,
                limit_s=run.AUTONOMY_LIMIT, limit_units=run.AUTONOMY_UNITS)
    run.check_frozen_plan(folder, plan)
    harness, wrapper = run.snapshot_harness(folder)
    rows = []
    for key, label in order:
        manual = label == "manual"
        arm = "team" if manual else label
        work = folder / label
        work.mkdir(exist_ok=True)
        goal = make_goal(work) if key == "R1" else run.LIVE_GOALS[key]
        runner = split_runner(harness) if manual else harness / "model_matrix/run.py"
        row = run.run_autonomy_trial(
            work, cell, key, 1, arm, goal, run.REPO_ROOT, BASE if key == "R1" else plan["base"],
            binary, runner, wrapper, os.environ["CODEX_APP_RUNTIME_CLI_PATH"], {},
            recommended_tier="medium", dry_run=False, rehearse=None, mutation_budget=8,
            mutation_min_kill=80, skip_mutation=True, independent_review=arm == "team",
            auto_route=label == "team")
        rows.append(dict(row, arm=label))
        run.save_json(folder / "rows.json", rows)
        print(label, row["roles"], "claimed", row["claimed"], flush=True)


if __name__ == "__main__":
    main(*sys.argv[1:])
