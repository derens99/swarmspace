"""Serial, paired Codex benchmark. Each trial is independently graded."""
import csv
from dataclasses import replace
import os
from pathlib import Path
import sys

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "solo-vs-auto"))
from replay import BASE, make_goal, parse_cell, run

MODEL = "codex:gpt-6-luna@medium"
ORDER = ["W3", "W4", "W5", "W6", "W1", "W2", "R1", "H2", "H3", "H4"]
PILOT = ["W3", "W4", "W5", "R1"]


def export(folder, rows):
    data = []
    for r in rows:
        assert r["known"] and len(r["usage"]) == r["calls"]
        assert all(u["model"] == "gpt-6-luna" and u["effort"] == "medium" for u in r["usage"])
        assert r["units"] == 10*r["input"] - 9*r["cached"] + 50*r["output"]
        d = {k: r[k] for k in ("pair", "rep", "arm", "seconds", "units", "input", "cached", "output",
                              "calls", "scope", "claimed", "passed", "base", "tip")}
        d.update(anchored=sum(u["role"]=="worker" and not u["files"] for u in r["usage"]),
                 roles=" ".join(r["roles"]), accepted=bool(r["passed"] and r["claimed"]),
                 **{k: r["checks"].get(k, False) for k in ("gate", "example", "hidden")})
        data.append(d)
    temp = folder / "export.tmp"
    with temp.open("w", newline="") as f:
        writer = csv.DictWriter(f, fieldnames=data[0], lineterminator="\n")
        writer.writeheader()
        writer.writerows(data)
    temp.replace(folder / "trials.csv")


def main(dest, binary, mode="paired", reps="1"):
    os.umask(0o077)
    folder = Path(dest).resolve()
    folder.mkdir(mode=0o700, parents=True)
    binary = Path(binary).resolve(strict=True)
    assert mode in ("pilot", "paired")
    order = []
    for rep in range(1, int(reps) + 1):
        for i, key in enumerate(PILOT if mode == "pilot" else ORDER):
            arms = ["one"] if mode == "pilot" else ["solo", "one"][::1 if (i + rep) % 2 else -1]
            order.extend((key, rep, arm) for arm in arms)
    sources = [Path(__file__), run.HERE / "run.py", run.HERE / "hard_goals.py",
               run.BENCH_ROOT / "autonomy/goals.py", run.WRAPPER, HERE.parent / "solo-vs-auto/replay.py"]
    hashes = {p.name: run.digest(p) for p in sources}
    hashes["swarm"] = run.digest(binary)
    plan = dict(model=MODEL, order=order, hashes=hashes, base=run.LIVE_BASES["swarmspace"],
                historical_base=BASE, limit_s=run.AUTONOMY_LIMIT, limit_units=run.AUTONOMY_UNITS,
                anchored_edits=True, public_check_feedback=True)
    run.check_frozen_plan(folder, plan)
    harness, wrapper = run.snapshot_harness(folder)
    rows = []
    for key, rep, arm in order:
        assert run.digest(binary) == hashes["swarm"]
        work = folder / f"r{rep}-{arm}"
        work.mkdir(exist_ok=True)
        source, base = run.REPO_ROOT, plan["base"]
        if key == "R1":
            goal, base = make_goal(work), BASE
        elif key in run.HARD_GOALS:
            goal = run.HARD_GOALS[key]
            if run.HARD_META[key]["base_files"]:
                source, base = run.fixture(folder, key)
                goal = replace(goal, checks={k: v.replace("python3 -B", "uv run --offline --no-project python -B")
                                              for k, v in goal.checks.items()})
        else:
            goal = run.LIVE_GOALS[key]
        row = run.run_autonomy_trial(
            work, parse_cell(MODEL), key, rep, arm, goal, source, base, binary,
            harness / "model_matrix/run.py", wrapper, os.environ["CODEX_APP_RUNTIME_CLI_PATH"], {},
            recommended_tier="medium", dry_run=False, rehearse=None, mutation_budget=8,
            mutation_min_kill=80, skip_mutation=True, anchored_edits=arm=="one")
        rows.append(row)
        run.save_json(folder / "rows.json", rows)
        export(folder, rows)


if __name__ == "__main__":
    main(*sys.argv[1:])
