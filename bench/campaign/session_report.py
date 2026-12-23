"""Audit live multi-module trials and retain anonymous dispatch evidence."""

import argparse
import hashlib
import json
import os
import re
import stat
from pathlib import Path

from complex_cases import COMPLEX
from report import correct, render, usage_cost
from run import check_qualification, order, save
from trials import TOKENS, usage


def read(path):
    limit = 8 << 20
    with os.fdopen(os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK), "rb") as f:
        if not stat.S_ISREG(os.fstat(f.fileno()).st_mode):
            raise ValueError(f"invalid file at {path}")
        data = f.read(limit + 1)
    if len(data) > limit:
        raise ValueError(f"oversized file at {path}")
    return data


def inspect_call(data, call):
    if usage(data) != call["usage"]:
        raise ValueError(f"usage mismatch for {call['worker']}")
    threads, commands = [], []
    for line in data.splitlines():
        if not line.startswith(b"{"):
            continue
        try:
            event = json.loads(line)
        except ValueError:
            continue
        if not isinstance(event, dict):
            continue
        if event.get("type") == "turn.completed" and "swarm_cumulative_usage" in event:
            raw = event["swarm_cumulative_usage"]
            call["cumulative_usage"] = {k: raw[k] for k in TOKENS}
        if event.get("type") == "thread.started":
            threads.append(event.get("thread_id"))
        if event.get("type") == "item.completed":
            item = event.get("item", {})
            if item.get("type") == "command_execution":
                commands.append(item)
    call["commands"] = len(commands)
    call["denials"] = sum(
        "Command denied by sandbox" in (item.get("aggregated_output") or "") for item in commands
    )
    call["accept_ok"] = any(
        "ACCEPT OK" in (item.get("aggregated_output") or "").splitlines()
        and "sh .swarm/accept" in item.get("command", "") for item in commands
    )
    return threads[0] if len(threads) == 1 else None


def normalize_usage(calls, dispatch):
    """Codex 0.179 reports thread totals, including prior resumed turns."""
    raw = {name: c.get("cumulative_usage", c["usage"]) for name, c in calls.items()}
    for item in dispatch:
        if not item["confirmed"]:
            continue
        name, previous = item["worker"], item["from"]
        current, baseline = raw[name], raw[previous]
        call = calls[name]
        if current is None or baseline is None:
            call["usage"] = None
            continue
        delta = {k: current[k] - baseline[k] for k in TOKENS}
        if min(delta.values()) < 0 or delta["cached_input_tokens"] > delta["input_tokens"]:
            raise ValueError(f"non-cumulative thread usage at {name}")
        if "cumulative_usage" in call and delta != call["usage"]:
            raise ValueError(f"wrong usage delta at {name}")
        call.update(usage=delta, cumulative_usage=current)


def audit(work, trial):
    threads = {}
    for call in trial["calls"]:
        attempt, worker = call["attempt"], call["worker"]
        folder = "queue" if attempt == 1 else "queue-resume"
        if trial["arm"] == "solo":
            log = work / worker / "runner.log"
        else:
            log = work / folder / worker / "agent.log"
        threads[attempt, worker] = inspect_call(read(log), call)
    trial["diff_sha256"] = hashlib.sha256(read(work / "review.diff")).hexdigest()
    if trial["arm"] == "solo":
        return
    trial["passes"] = []
    for attempt, folder in enumerate(["queue", "queue-resume"], 1):
        if not (work / folder).is_dir():
            continue
        summary = json.loads(read(work / folder / "summary.json"))
        metrics = {k: summary[k] for k in (
            "submitted", "landed", "conflicts", "rejected", "gates", "accept_runs",
            "accept_failures", "queue_s_max", "agent_s_total", "wall_s",
        )}
        metrics["dispatch"] = []
        for line in read(work / folder / "results.tsv").decode().splitlines():
            if not line.startswith("# dispatch\t"):
                continue
            match = re.fullmatch(r"# dispatch\t(agent-\d+)\twidth=(\d+)\tfrom=(-|agent-\d+)", line)
            if not match:
                raise ValueError(f"invalid dispatch in {work}")
            worker, width, prior = match.groups()
            current = threads.get((attempt, worker))
            confirmed = bool(current and current == threads.get((attempt, prior)))
            metrics["dispatch"].append({
                "worker": worker, "width": int(width), "from": prior, "confirmed": confirmed,
            })
        calls = {c["worker"]: c for c in trial["calls"] if c["attempt"] == attempt}
        normalize_usage(calls, metrics["dispatch"])
        trial["passes"].append(metrics)


def archive(folder, prices):
    plan = json.loads(read(folder / "plan.json"))
    if not plan.get("sessions_dynamic") or plan["model"] == "reference":
        raise ValueError("expected --complex live run")
    rounds = max(r for r, _, _ in plan["plan"])
    expected = [[r, name, arm] for r in range(1, rounds+1) for name in plan["issues"]
                for arm in order(name, r, COMPLEX, tuple(plan["arms"]))]
    if expected != plan["plan"]:
        raise ValueError("incomplete or out-of-order plan")
    for name, names in plan["issues"].items():
        project = COMPLEX[name]
        q = json.loads(read(folder.parent / "qualification" / name / "result.json"))
        if not check_qualification(project, q) or q["reference"] != plan["references"][name]:
            raise ValueError(f"invalid qualification for {name}")
        for issue in names:
            key = f"{name}/{issue}.md"
            if hashlib.sha256(read(folder / "checks" / key)).hexdigest() != plan["independent_sha256"][key]:
                raise ValueError(f"independent check changed for {issue}")
    plan["usd_per_million"] = prices
    plan["usage_basis"] = "Difference between consecutive thread totals on confirmed resumes"
    trials = []
    for r, name, arm in plan["plan"]:
        work = folder / f"{r}-{name}-{arm}"
        trial = json.loads(read(work / "result.json"))
        if (trial["project"], trial["arm"], trial["base"]) != (name, arm, COMPLEX[name].base):
            raise ValueError(f"unexpected trial in {work}")
        audit(work, trial)
        trial["round"] = r
        trial["estimated_usd"] = usage_cost(trial["calls"], prices)[1]
        trials.append(trial)
        print(work.name, correct(trial), "correct,", round(trial["total_s"], 2), "seconds")
    return {"plan": plan, "trials": trials}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("live", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--usd-per-million", nargs=3, type=float, required=True)
    args = parser.parse_args()
    save(args.output, archive(args.live, args.usd_per_million))
    print(render(args.output, args.usd_per_million))
