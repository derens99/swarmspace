"""Audit a complete upstream campaign and compare verified repairs per minute and credit."""

import argparse
import hashlib
import json
import math
import re
from pathlib import Path

from effort import POLICIES
from report import correct, usage_cost
from run import save
from session_report import inspect_call, read
from trials import TOKENS
from upstream import ARMS, schedule
from upstream_cases import PROJECTS


def expected(plan):
    names = plan["issues"]
    rounds = max((r for r, _, _ in plan["plan"]), default=0)
    if rounds not in (1, 2, 3):
        raise ValueError("invalid upstream round count")
    keys = list(schedule(names, rounds, fixed=not plan.get("dynamic_jobs", True)))
    if list(map(tuple, plan["plan"])) != keys:
        raise ValueError("incomplete upstream schedule")
    for name, issues in names.items():
        if name not in PROJECTS or issues != [case[0] for case in PROJECTS[name][-1]]:
            raise ValueError(f"unexpected issues for {name}")
    return keys


def archive(folder):
    plan = json.loads(read(folder / "plan.json"))
    keys = expected(plan)
    for name, issues in plan["issues"].items():
        q = json.loads(read(folder.parent / "qualification" / name / "result.json"))
        if q["fingerprint"] != plan["qualification"][name] or q["reference"] != plan["references"][name]:
            raise ValueError(f"changed qualification for {name}")
        for issue in issues:
            key = f"{name}/{issue}.md"
            if hashlib.sha256(read(folder / "checks" / key)).hexdigest() != plan["independent_sha256"][key]:
                raise ValueError(f"changed check for {key}")
    rows = []
    for r, name, label in keys:
        work = folder / f"{r}-{name}-{label}"
        row = json.loads(read(work / "result.json"))
        if hashlib.sha256(read(work / "review.diff")).hexdigest() != row["diff_sha256"]:
            raise ValueError(f"changed review at {work}")
        for call in row["calls"]:
            worker = call["worker"]
            if not re.fullmatch(r"[a-zA-Z0-9_-]+", worker) or call["attempt"] not in (1, 2):
                raise ValueError(f"invalid worker at {work}")
            log = read(work / f"{call['attempt']}-{worker}.log")
            inspect_call(log, call)
        if row["scope"]:
            summary = read(work / "final.log").splitlines()[-1]
            row["upstream_tests"] = {
                k.decode(): int(n) for n, k in re.findall(rb"(\d+) (passed|skipped|failed|errors?)\b", summary)
            }
        rows.append(row)
    return {"plan": plan, "trials": rows}


def validate(plan, key, row):
    _, name, label = key
    paired = label == "paired"
    issues = plan["issues"][name]
    groups = [issues[i:i+2] for i in range(0, len(issues), 2)] if paired else None
    if (key != (row["round"], row["project"], row["label"]) or row["mode"] != "live"
            or row["base"] != PROJECTS[name][1] or row["groups"] != groups
            or row["arm"] != ("swarm" if paired else "solo")):
        raise ValueError(f"mismatched trial for {key}")
    if not math.isfinite(row["total_s"]) or row["total_s"] <= 0 or type(row["scope"]) is not bool:
        raise ValueError(f"invalid time or scope for {key}")
    if row["scope"]:
        if type(row["score"]["controls"]) is not bool:
            raise ValueError(f"invalid controls for {key}")
        for stage in ("public", "hidden", "independent"):
            checks = row["score"][stage]
            if set(checks) != set(issues) or any(type(v) is not bool for v in checks.values()):
                raise ValueError(f"invalid {stage} checks for {key}")
        lanes = row["verification"]["intervals_s"]
        if len(lanes) != 4 or max(a for a, b in lanes) >= min(b for a, b in lanes):
            raise ValueError(f"missing parallel evidence for {key}")
    policy = POLICIES["hybrid" if label != "solo-terra" else "terra-medium"]
    calls = row["calls"]
    if (len({(c["attempt"], c["worker"]) for c in calls}) != len(calls)
            or sum(c["attempt"] == 1 for c in calls) != (len(groups) if paired else 1)):
        raise ValueError(f"missing or duplicate calls for {key}")
    for call in calls:
        attempt = call["attempt"]
        if (attempt not in (1, 2) or (call["model"], call["effort"]) != policy[attempt-1]
                or tuple(plan["policies"][label][attempt-1]) != policy[attempt-1]):
            raise ValueError(f"wrong routing for {key}")
        usage = call["usage"]
        if (not usage or any(type(usage.get(k)) is not int or usage[k] < 0 for k in TOKENS)
                or usage["cached_input_tokens"] > usage["input_tokens"]):
            raise ValueError(f"invalid usage for {key}")


def totals(rows, prices):
    calls = [c for row in rows for c in row["calls"]]
    credits = sum(usage_cost([c], prices[c["model"]])[1] for c in calls)
    fixes = sum(map(correct, rows))
    seconds = sum(row["total_s"] for row in rows)
    return dict(fixes=fixes, credits=credits, seconds=seconds, rate=60 * fixes / seconds,
                unit=credits / fixes if fixes else None, calls=len(calls),
                retries=sum(c["attempt"] == 2 for c in calls))


def compare(paired, solo):
    if not solo["rate"]:
        return "—", "—", False
    speed = paired["rate"] / solo["rate"]
    if not solo["unit"] or paired["unit"] is None:
        return f"{speed:.2f}×", "—", False
    cost = paired["unit"] / solo["unit"]
    return f"{speed:.2f}×", f"{cost-1:+.1%}", speed >= 2 and cost < 1


def render(data):
    plan, rows = data["plan"], data["trials"]
    keys = expected(plan)
    if len(keys) != len(rows):
        raise ValueError("incomplete upstream campaign")
    for key, row in zip(keys, rows):
        validate(plan, key, row)
    prices = plan["credits_per_million"]
    fixed = not plan.get("dynamic_jobs", True)
    lines = [
        "| Repo | Workflow | Verified | Seconds | Calls | Retries | Credits | Credits/fix | Fixes/min |",
        "|---|---|---:|---:|---:|---:|---:|---:|---:|",
    ]
    comparisons = [
        "| Repo | Baseline | Throughput | Credits/fix change | Rounds at ≥2× and cheaper | Throughput by round | Baseline time / paired time |",
        "|---|---|---:|---:|---:|---|---:|",
    ]
    for name in [*plan["issues"], "All"]:
        values = {}
        rounds = {}
        for label in (("paired",) if fixed else ARMS):
            selected = [row for row in rows if row["label"] == label and name in ("All", row["project"])]
            count = sum(len(plan["issues"][row["project"]]) for row in selected)
            t = values[label] = totals(selected, prices)
            rounds[label] = [totals([row], prices) for row in selected]
            unit = "—" if t["unit"] is None else f"{t['unit']:.4f}"
            lines.append(f"| {name} | {label} | {t['fixes']}/{count} | {t['seconds']:.2f} | "
                         f"{t['calls']} | {t['retries']} | {t['credits']:.3f} | {unit} | {t['rate']:.2f} |")
        if fixed:
            continue
        for label in ARMS[1:]:
            speed, change, _ = compare(values["paired"], values[label])
            matches = [compare(a, b) for a, b in zip(rounds["paired"], rounds[label], strict=True)]
            wins = sum(m[2] for m in matches)
            speeds = ", ".join(m[0] for m in matches) if name != "All" else ""
            raw = values[label]["seconds"] / values["paired"]["seconds"]
            comparisons.append(f"| {name} | {label} | {speed} | {change} | {wins}/{len(matches)} | "
                               f"{speeds} | {raw:.2f}× |")
    return "\n".join(lines if fixed else lines + [""] + comparisons)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("--archive", type=Path)
    args = parser.parse_args()
    if args.archive and args.archive.exists():
        parser.error(f"refusing to overwrite {args.archive}")
    data = archive(args.source) if args.source.is_dir() else json.loads(read(args.source))
    print(render(data))
    if args.archive:
        save(args.archive, data)
