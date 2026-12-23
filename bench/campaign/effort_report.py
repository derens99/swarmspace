"""Summarize a complete effort matrix, pricing each call by its dispatched model."""

import argparse
import json
from pathlib import Path

from effort import schedule
from report import correct, usage_cost


def archive(folder):
    plan = json.loads((folder / "plan.json").read_text())
    trials = []
    for r, name, policy, arm in plan["plan"]:
        path = folder / f"{r}-{name}-{policy}-{arm}" / "result.json"
        trials.append(json.loads(path.read_text()))
    return {"plan": plan, "trials": trials}


def summarize(data):
    plan, trials = data["plan"], data["trials"]
    rounds = max(r for r, *_ in plan["plan"])
    expected = list(schedule(plan["issues"], rounds))
    if list(map(tuple, plan["plan"])) != expected or len(trials) != len(expected):
        raise ValueError("incomplete or inconsistent effort matrix")
    totals = {}
    for key, row in zip(expected, trials):
        r, project, policy, arm = key
        if key != tuple(row[k] for k in ("round", "project", "policy", "arm")):
            raise ValueError(f"unexpected trial for {key}")
        names = set(plan["issues"][project])
        if row["scope"]:
            for stage in ("public", "hidden", "independent"):
                checks = row["score"][stage]
                if set(checks) != names or any(type(x) is not bool for x in checks.values()):
                    raise ValueError(f"invalid {stage} results for {key}")
        total = totals.setdefault((policy, arm), dict(
            fixes=0, possible=0, seconds=0, grading=0, calls=0, retries=0, credits=0, complete=0,
        ))
        fixes = correct(row)
        total["fixes"] += fixes
        total["possible"] += len(names)
        total["complete"] += fixes == len(names)
        total["seconds"] += row["total_s"]
        total["grading"] += row["grading_s"]
        if not row["calls"]:
            raise ValueError(f"no calls for {key}")
        for call in row["calls"]:
            attempt = call["attempt"]
            pair = (call["model"], call["effort"])
            if attempt not in (1, 2) or pair != tuple(plan["policies"][policy][attempt - 1]):
                raise ValueError(f"wrong worker for {key}")
            _, credits = usage_cost([call], plan["credits_per_million"][call["model"]])
            if credits is None:
                raise ValueError(f"missing usage for {key}")
            total["calls"] += 1
            total["retries"] += attempt == 2
            total["credits"] += credits
    for t in totals.values():
        t["rate"] = 60 * t["fixes"] / t["seconds"]
        t["unit"] = t["credits"] / t["fixes"] if t["fixes"] else None
    return totals


def render(data):
    totals = summarize(data)
    lines = [
        "| Policy | Workflow | Verified | Seconds | Calls | Retries | Credits | Credits/fix | Fixes/min | vs matched solo |",
        "|---|---|---:|---:|---:|---:|---:|---:|---:|---:|",
    ]
    for policy in data["plan"]["policies"]:
        solo = totals[policy, "solo"]["rate"]
        for arm in ("solo", "swarm"):
            t = totals[policy, arm]
            speed = f"{t['rate'] / solo:.3f}×" if solo else "—"
            cost = f"{t['unit']:.4f}" if t["unit"] is not None else "—"
            lines.append(
                f"| {policy} | {arm} | {t['fixes']}/{t['possible']} | {t['seconds']:.2f} | "
                f"{t['calls']} | {t['retries']} | {t['credits']:.3f} | {cost} | {t['rate']:.2f} | {speed} |"
            )
    return "\n".join(lines)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    args = parser.parse_args()
    print(render(archive(args.source) if args.source.is_dir() else json.loads(args.source.read_text())))
