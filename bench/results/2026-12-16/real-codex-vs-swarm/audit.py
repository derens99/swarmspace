"""Offline arithmetic and invariant audit for real-codex-vs-swarm results."""
import json
from pathlib import Path
import sys


def summarize(folder: Path) -> dict:
    plan = json.loads((folder / "plan.json").read_text())
    controls = json.loads((folder / "controls.json").read_text())
    rows = json.loads((folder / "results.json").read_text())
    assert controls["L"]["gate"] == [0, 0]
    assert len(rows) == len(plan["order"])
    summary = {}
    for arm in ("solo", "team"):
        rs = [r for r in rows if r["arm"] == arm]
        assert all(r["scope"] and r["gate_ok"] for r in rs), (arm, rs)
        pub = sum(len(r["public_passed"]) for r in rs)
        sol = sum(len(r["solved"]) for r in rs)
        tot = sum(r["total"] for r in rs)
        sec = round(sum(r["seconds"] for r in rs), 2)
        units = sum(r["units"] for r in rs)
        calls = sum(r["calls"] for r in rs)
        repairs = sum(r["repair_calls"] for r in rs)
        salvages = sum(r["salvages"] for r in rs)
        summary[arm] = {
            "public": pub,
            "graded": sol,
            "total": tot,
            "seconds": sec,
            "seconds_per_fix": round(sec / sol, 2) if sol else None,
            "units": units,
            "units_per_fix": round(units / sol) if sol else None,
            "calls": calls,
            "repair_calls": repairs,
            "salvages": salvages,
            "rounds": [
                {
                    "rep": r["rep"],
                    "changed": len(r["changed"]),
                    "public": len(r["public_passed"]),
                    "graded": len(r["solved"]),
                    "seconds": r["seconds"],
                    "units": r["units"],
                    "calls": r["calls"],
                    "repair_calls": r["repair_calls"],
                    "reported": r["reported"],
                }
                for r in rs
            ],
        }
    return summary


def main() -> None:
    here = Path(__file__).resolve().parent
    targets = [here]
    if (here / "per-file-run" / "results.json").is_file():
        targets.append(here / "per-file-run")
    for folder in targets:
        print(folder.name, json.dumps(summarize(folder), indent=2))


if __name__ == "__main__":
    main()
