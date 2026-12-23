"""Validate the matched trials, summarize results and optionally replay the scored trees."""

import argparse
from collections import Counter
import json
import math
import os
from pathlib import Path
import re
from statistics import median
import sys
from tempfile import TemporaryDirectory

from compare import (ARMS, EFFORT, FIX, MODEL, TASKS, command, digest, estimate, gate, git,
                     prompt, read_record, score, usage, write_json)


def schedule():
    for rep in range(1, 4):
        order = ARMS[rep - 1:] + ARMS[:rep - 1]
        for size in TASKS:
            for arm in (order if size == 2 else reversed(order)):
                yield arm, size, rep


def validate(runs):
    if [(r["arm"], r["size"], r["rep"]) for r in runs] != list(schedule()):
        raise ValueError("expected all 18 trials in schedule order")
    if len({(r["base"], r["model"], r["effort"], r["version"]) for r in runs}) != 1:
        raise ValueError("unmatched inputs")
    for run in runs:
        size = run["size"]
        cases = TASKS[size]
        if run["arm"] != "swarm" and not 0 <= run["workspace_setup_s"] < math.inf:
            raise ValueError("invalid workspace setup time")
        if (run["model"], run["effort"]) != (MODEL, EFFORT) or run["prompts"] != {
                case: digest(prompt(case).encode()) for case in cases}:
            raise ValueError("unexpected worker settings or prompts")
        phases = run["phases"]
        if not 1 <= len(phases) <= 2:
            raise ValueError("invalid number of attempts")
        pending = cases
        for phase in phases:
            workers = phase["workers"]
            if not pending or sorted(w["task"] for w in workers) != sorted(pending):
                raise ValueError("unmatched retry or missing worker")
            if any(w["status"] not in {"accepted", "conflict", "tests_failed", "no_changes"}
                   for w in workers):
                raise ValueError("unexpected worker outcome")
            if not 0 < phase["wall_s"] < math.inf or any(
                    not 0 < w["worker_s"] <= phase["wall_s"] for w in workers):
                raise ValueError("invalid timing")
            pending = [w["task"] for w in workers if w["status"] != "accepted"]
            grades = phase["held_out"]
            expected = {"base", *cases} | ({"joint"} if size == 5 else set())
            if set(grades) != expected or any(type(g) is not bool for g in [phase["visible"], *grades.values()]):
                raise ValueError("invalid scores")
            if any(not re.fullmatch("[a-f0-9]{40}", phase[k]) for k in ("tip", "tree")):
                raise ValueError("invalid Git ID")
            if any(not 0 <= w["cached_input_tokens"] <= w["input_tokens"] or w["output_tokens"] < 0
                   for w in workers) or estimate(workers) != phase["estimated_usd"]:
                raise ValueError("inconsistent usage or estimate")
        if pending and len(phases) == 1:
            raise ValueError("retry missing")


def collect(lab, output):
    records = []
    patches = {}
    for arm, size, rep in schedule():
        folder = lab / f"{arm}-{size}-{rep}"
        run = json.loads(read_record(folder / "result.json"))
        records.append(run)
        repo = folder / ("store.git" if arm == "gastown" else "repo")
        for pos, phase in enumerate(run["phases"]):
            for worker in phase["workers"]:
                task = worker["task"]
                if arm == "swarm":
                    root = folder / ("run-resume" if pos else "run")
                    agent = f"agent-{phase.get('resubmitted', TASKS[size]).index(task)+1}"
                    log = root / agent / "agent.log"
                    path = root / "task-inputs" / agent / (task + ".md")
                else:
                    log = folder / (task + ("-retry.log" if pos else ".log"))
                    path = folder / (task + ".md")
                if any(worker[k] != v for k, v in usage(log).items()) or (
                        digest(read_record(path)) != run["prompts"][task]):
                    raise ValueError(f"mismatched worker log or task {log}")
            if git(repo, "rev-parse", phase["tip"] + "^{tree}") != phase["tree"]:
                raise ValueError(f"tree mismatch in {folder}")
            patches[phase["tree"]] = command(repo, "git", "diff", "--no-ext-diff", "--no-textconv",
                                             run["base"], phase["tip"]).stdout.decode()
    validate(records)
    output.mkdir(parents=True, exist_ok=True)
    write_json(output / "runs.json", records)
    write_json(output / "patches.json", patches)
    return records


def replay(runs, archive):
    """Reconstruct each index from the fixture and patch. Test only validated blob exports."""
    patches = json.loads(read_record(archive / "patches.json"))
    os.environ.update(MATCH_PYTHON=sys.executable, GIT_CONFIG_GLOBAL="/dev/null", GIT_CONFIG_NOSYSTEM="1")
    with TemporaryDirectory() as tmp:
        git(tmp, "init", "-q")
        git(tmp, "--work-tree=" + str(FIX / "repo"), "add", "--", ".gitignore",
            "SPEC.md", "storefront", "tests")
        base = git(tmp, "write-tree")
        for run in runs:
            for phase in run["phases"]:
                tree = phase["tree"]
                git(tmp, "read-tree", base)
                if patches[tree]:
                    command(tmp, "git", "apply", "--cached", "-", data=patches[tree].encode())
                if git(tmp, "write-tree") != tree:
                    raise ValueError(f"reconstructed tree differs for {tree}")
                if (gate(tmp, tree) != phase["visible"] or
                        score(tmp, tree, TASKS[run["size"]]) != phase["held_out"]):
                    raise ValueError(f"score changed for {tree}")
                print("Verified", tree, flush=True)


def complete(phase):
    return phase["visible"] and all(phase["held_out"].values())


def summary(runs):
    for size, cases in TASKS.items():
        for arm in ARMS:
            group = [r for r in runs if r["arm"] == arm and r["size"] == size]
            phases = [r["phases"] for r in group]
            wall = [sum(p["wall_s"] for p in trial) for trial in phases]
            outside = [sum(p["wall_s"] - max(w["worker_s"] for w in p["workers"])
                           for p in trial) for trial in phases]
            costs = [sum(p["estimated_usd"] for p in trial) for trial in phases]
            retries = [w for trial in phases for phase in trial[1:] for w in phase["workers"]]
            print(arm, size, "workers")
            for pos in (0, -1):
                print("  ", "first" if pos == 0 else "final",
                      "tasks", sum(t[pos]["held_out"][c] for t in phases for c in cases),
                      "complete", sum(complete(t[pos]) for t in phases))
            print("   seconds", [round(w, 3) for w in wall], "median", round(median(wall), 3),
                  "including setup", round(median(w + r.get("workspace_setup_s", 0)
                                                  for w, r in zip(wall, group)), 3))
            print("   median first attempt", median(t[0]["wall_s"] for t in phases),
                  "median retry", median(t[1]["wall_s"] if len(t) == 2 else 0 for t in phases))
            print("   median seconds outside the longest worker in each attempt", round(median(outside), 3))
            print("   USD", [round(c, 8) for c in costs], "median", round(median(costs), 8),
                  "sum", round(sum(costs), 8))
            print("   retries", len(retries), "in", sum(len(t) == 2 for t in phases), "runs",
                  "statuses", dict(Counter(w["status"] for t in phases for p in t for w in p["workers"])))
            print("   follow-up runs", sum(not complete(t[-1]) for t in phases),
                  "failed features", [c for t in phases for c in cases if not t[-1]["held_out"][c]])


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archive", type=Path)
    parser.add_argument("--collect", type=Path, metavar="LAB")
    parser.add_argument("--replay", action="store_true", help="run the archived fixture tests on macOS")
    args = parser.parse_args()
    if args.collect:
        runs = collect(args.collect, args.archive)
    else:
        runs = json.loads(read_record(args.archive / "runs.json"))
        validate(runs)
    summary(runs)
    if args.replay:
        replay(runs, args.archive)
