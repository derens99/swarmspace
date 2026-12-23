"""Matched multi-module trials with cold and persistent workers."""

import concurrent.futures as cf
import hashlib
import re
import subprocess
import sys
from dataclasses import replace
from time import monotonic
from types import SimpleNamespace

from complex_cases import COMPLEX
from effort import CREDITS, POLICIES
from report import correct
from session_report import audit, read
from trials import trial
from verification import verify
from workload import HELPER, SWARM, grade

LIMIT = 420
ARMS = ("persistent", "solo-terra", "cold", "solo-luna")


def schedule(names, rounds, mode="hybrid"):
    labels = ARMS if mode == "hybrid" else (mode,)
    for r in range(1, rounds + 1):
        for index, name in enumerate(names):
            shift = (index + (r - 1) // 2) % len(labels)
            arms = labels[shift:] + labels[:shift]
            for label in (arms if r % 2 else reversed(arms)):
                yield r, name, label


def chains(project):
    """Group each complete prerequisite module with its single dependent module."""
    groups = {}
    owners = {}
    for issue in project.issues:
        parents = {owners[n] for n in issue.needs}
        if len(parents) > 1:
            raise ValueError(f"multiple prerequisite modules for {issue.name}")
        root = next(iter(parents), issue.path)
        groups.setdefault(root, []).append(issue)
        owners[issue.name] = root
    paths = [{i.path for i in group} for group in groups.values()]
    if any(len(p) != 2 for p in paths) or len(set().union(*paths)) != 2 * len(paths):
        raise ValueError("expected independent two-module chains")
    return list(groups.values())


def parallel_grade(repo, ref, work, project, checks):
    """One grade lane plus three disjoint independent-check lanes, all on the same tip."""
    start = monotonic()

    def timed(fn, *args, **kwargs):
        begin = monotonic() - start
        result = fn(*args, **kwargs)
        return result, (begin, monotonic() - start)

    parts = [replace(project, issues=project.issues[k::3]) for k in range(3)]
    with cf.ThreadPoolExecutor(max_workers=4) as pool:
        main = pool.submit(timed, grade, repo, ref, work / "grade", project, final=True)
        jobs = [pool.submit(timed, verify, repo, "main", ref, p, checks) for p in parts]
        score, interval = main.result()
        lanes = [interval]
        independent = {}
        for job in jobs:
            evidence, interval = job.result()
            independent.update(evidence)
            lanes.append(interval)
    if set(independent) != {i.name for i in project.issues}:
        raise ValueError(f"incomplete parallel verification in {work}")
    score["independent"] = {i.name: independent[i.name] for i in project.issues}
    return score, {"intervals_s": lanes, "elapsed_s": monotonic() - start}


def inspect(work, result, policy):
    audit(work, result)
    for call in result["calls"]:
        call["model"], call["effort"] = policy[call["attempt"] - 1]
        if result["arm"] == "solo":
            path = work / call["worker"] / "runner.log"
        else:
            folder = "queue" if call["attempt"] == 1 else "queue-resume"
            path = work / folder / call["worker"] / "agent.log"
        markers = re.findall(rb"(?m)^campaign-source-bytes=(\d+)$", read(path))
        call["source_bytes"] = int(markers[0]) if len(markers) == 1 else None


def compare(root, output, references, rounds, save, *, mode):
    plan = list(schedule(references, rounds, mode))
    policies = {k: POLICIES["terra-medium" if k == "solo-terra" else "hybrid"] for _, _, k in plan}
    save(output / "plan.json", {
        "mode": mode, "plan": plan, "policies": policies, "credits_per_million": CREDITS,
        "references": references, "timeout_s": LIMIT, "jobs": 4, "verification_lanes": 4,
        "issues": {n: [i.name for i in COMPLEX[n].issues] for n in references},
        "swarm_sha256": hashlib.sha256(SWARM.read_bytes()).hexdigest(),
        "helper_sha256": hashlib.sha256(HELPER.read_bytes()).hexdigest(),
        "independent_sha256": {
            str(p.relative_to(output / "checks")): hashlib.sha256(read(p)).hexdigest()
            for p in sorted((output / "checks").glob("*/*.md"))
        },
        "python": sys.version.split()[0],
        "codex": subprocess.check_output(["codex", "--version"], text=True).strip(),
    })
    for r, name, label in plan:
        work = output / f"{r}-{name}-{label}"
        print(work.name, flush=True)
        first, retry = policies[label]
        persistent = label in ("persistent", "chains", "explicit")
        args = SimpleNamespace(mode="live", model=first[0], effort=first[1], complex=persistent)
        context = "explicit" if label == "explicit" else "source" if persistent else "plain"
        experiment = SimpleNamespace(timeout=LIMIT, context=context, chains=label == "chains")
        arm = "solo" if label.startswith("solo-") else "swarm"
        result = trial(root, name, arm, COMPLEX[name], work, args, retry=retry, experiment=experiment)
        result.update(label=label, round=r)
        save(work / "raw.json", result)
        inspect(work, result, policies[label])
        save(work / "result.json", result)
        print(correct(result), "correct in", round(result["total_s"], 2), "seconds,",
              len(result["calls"]), "calls,", sum(d["confirmed"] for p in result.get("passes", [])
                                                for d in p["dispatch"]), "resumes", flush=True)
        if not result["calls"] or any(c["usage"] is None for c in result["calls"]):
            sys.exit(f"Missing usage in {work}. Inspect runner logs before continuing.")
