"""Report the four multi-module workflows and optionally regrade saved tips serially."""

import argparse
import hashlib
import json
import os
import tempfile
from pathlib import Path
from time import monotonic

from complex_cases import COMPLEX
from hybrid import ARMS, schedule
from report import correct, usage_cost
from run import check_qualification, save
from session_report import read
from trials import TOKENS
from verification import verify
from workload import HELPER, SWARM, git, grade


def serial(work, row, project):
    repo = work / "source"
    if git(repo, "rev-parse", row["revision"] + "^{tree}") != row["tree"]:
        raise ValueError(f"changed trial tip at {work}")
    with tempfile.TemporaryDirectory(dir=work) as tmp:
        os.environ["SWARM_HOME"] = str(Path(tmp) / "home")
        start = monotonic()
        score = grade(repo, row["revision"], Path(tmp) / "grade", project, final=True)
        score["independent"] = verify(repo, "main", row["revision"], project, work.parent / "checks" / row["project"])
        elapsed = monotonic() - start
    if score != row["score"]:
        raise ValueError(f"serial and parallel grading disagree for {work}")
    return elapsed


def archive(folder, recheck=False):
    plan = json.loads(read(folder / "plan.json"))
    if recheck:
        for key, binary in (("helper_sha256", HELPER), ("swarm_sha256", SWARM)):
            if hashlib.sha256(binary.read_bytes()).hexdigest() != plan[key]:
                raise ValueError(f"changed binary at {binary}")
    for name, issues in plan["issues"].items():
        project = COMPLEX[name]
        qualification = json.loads(read(folder.parent / "qualification" / name / "result.json"))
        if not check_qualification(project, qualification) or qualification["reference"] != plan["references"][name]:
            raise ValueError(f"stale qualification for {name}")
        if issues != [i.name for i in project.issues]:
            raise ValueError(f"changed issue list for {name}")
        for issue in issues:
            key = f"{name}/{issue}.md"
            if hashlib.sha256(read(folder / "checks" / key)).hexdigest() != plan["independent_sha256"][key]:
                raise ValueError(f"changed independent check for {issue}")
    rows = []
    for r, name, label in plan["plan"]:
        work = folder / f"{r}-{name}-{label}"
        row = json.loads(read(work / "result.json"))
        if row["base"] != COMPLEX[name].base:
            raise ValueError(f"unexpected base at {work}")
        if recheck and row["scope"]:
            row["serial_s"] = serial(work, row, COMPLEX[name])
            print(work.name, "serial checks matched", round(row["serial_s"], 2), flush=True)
        rows.append(row)
    return {"plan": plan, "trials": rows}


def incremental_calls(row):
    """Codex 0.179.0 reports thread totals. Only subtract a confirmed parent in this queue."""
    calls = {(c["attempt"], c["worker"]): c for c in row["calls"]}
    if len(calls) != len(row["calls"]):
        raise ValueError("duplicate worker in one attempt")
    parents = {}
    for attempt, metrics in enumerate(row.get("passes", []), 1):
        for dispatch in metrics["dispatch"]:
            if dispatch["confirmed"]:
                parents[attempt, dispatch["worker"]] = (attempt, dispatch["from"])
    for key, call in calls.items():
        if not call["usage"]:
            raise ValueError(f"missing usage for {key}")
        if key not in parents:
            yield call
            continue
        parent = calls[parents[key]]
        if parent["model"] != call["model"] or not parent["usage"]:
            raise ValueError(f"invalid parent for {key}")
        # Newer archives retain thread totals alongside the per-turn usage.
        current = call.get("cumulative_usage", call["usage"])
        previous = parent.get("cumulative_usage", parent["usage"])
        usage = {k: current[k] - previous[k] for k in TOKENS}
        if min(usage.values()) < 0 or usage["cached_input_tokens"] > usage["input_tokens"]:
            raise ValueError(f"invalid cumulative usage for {key}")
        yield {**call, "usage": usage}


def summarize(data):
    plan, trials = data["plan"], data["trials"]
    rounds = max(r for r, *_ in plan["plan"])
    mode = plan.get("mode", "hybrid")
    if mode not in ("hybrid", "chains", "explicit"):
        raise ValueError(f"unknown hybrid mode {mode}")
    expected = list(schedule(plan["issues"], rounds, mode))
    if list(map(tuple, plan["plan"])) != expected or len(trials) != len(expected):
        raise ValueError("incomplete hybrid comparison")
    totals = {label: dict(fixes=0, count=0, credits=0, seconds=0, calls=0, retries=0,
                          resumes=0, sources=0, full=0, parallel=0)
              for label in (ARMS if mode == "hybrid" else (mode,))}
    for key, row in zip(expected, trials):
        if key != (row["round"], row["project"], row["label"]):
            raise ValueError(f"unexpected trial for {key}")
        _, project, label = key
        names = set(plan["issues"][project])
        total = totals[label]
        if row["scope"]:
            for stage in ("public", "hidden", "independent"):
                checks = row["score"][stage]
                if set(checks) != names or any(type(v) is not bool for v in checks.values()):
                    raise ValueError(f"invalid {stage} checks for {key}")
            lanes = row["verification"]["intervals_s"]
            if len(lanes) != 4 or max(a for a, b in lanes) >= min(b for a, b in lanes):
                raise ValueError(f"missing parallel evidence for {key}")
            total["parallel"] += row["verification"]["elapsed_s"]
        fixes = correct(row)
        total["fixes"] += fixes
        total["count"] += len(names)
        total["full"] += fixes == len(names)
        total["seconds"] += row["total_s"]
        total["resumes"] += sum(d["confirmed"] for p in row.get("passes", []) for d in p["dispatch"])
        if not row["calls"]:
            raise ValueError(f"missing calls for {key}")
        for call in incremental_calls(row):
            attempt = call["attempt"]
            if attempt not in (1, 2) or [call["model"], call["effort"]] != plan["policies"][label][attempt-1]:
                raise ValueError(f"wrong routing for {key}")
            _, cost = usage_cost([call], plan["credits_per_million"][call["model"]])
            if cost is None:
                raise ValueError(f"missing usage for {key}")
            total["credits"] += cost
            total["calls"] += 1
            total["retries"] += attempt == 2
            total["sources"] += bool(call["source_bytes"])
    for total in totals.values():
        total["rate"] = total["fixes"] * 60 / total["seconds"]
        total["unit"] = total["credits"] / total["fixes"] if total["fixes"] else None
    return totals


def render(data):
    totals = summarize(data)
    lines = [
        "| Workflow | Verified | Seconds | Calls | Retries | Resumes | Source excerpts | Credits | Credits/fix | Fixes/min |",
        "|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|",
    ]
    for name in ("solo-luna", "solo-terra", "cold", "persistent", "explicit", "chains"):
        if name not in totals:
            continue
        t = totals[name]
        unit = f"{t['unit']:.4f}" if t["unit"] is not None else "—"
        lines.append(f"| {name} | {t['fixes']}/{t['count']} | {t['seconds']:.2f} | {t['calls']} | "
                     f"{t['retries']} | {t['resumes']} | {t['sources']} | {t['credits']:.3f} | "
                     f"{unit} | {t['rate']:.2f} |")
    return "\n".join(lines)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("--archive", type=Path)
    parser.add_argument("--serial", action="store_true", help="recheck the original private trial tips")
    args = parser.parse_args()
    if args.serial and not args.source.is_dir():
        parser.error("--serial requires the private campaign directory")
    if args.archive and args.archive.exists():
        parser.error(f"refusing to overwrite {args.archive}")
    data = archive(args.source, args.serial) if args.source.is_dir() else json.loads(read(args.source))
    print(render(data))
    if args.archive:
        save(args.archive, data)
