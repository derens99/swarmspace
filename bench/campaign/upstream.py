# /// script
# requires-python = "==3.12.*"
# dependencies = ["pytest==8.4.2", "markupsafe==3.0.2", "ephemeral-port-reserve==1.1.4"]
# ///
"""Measure planner-produced pairs on pinned upstream source restorations."""

import argparse
import hashlib
import json
import os
import subprocess
import sys
import tempfile
from pathlib import Path
from types import SimpleNamespace

sys.dont_write_bytecode = True
from cases import Project
from effort import CREDITS, POLICIES
from hybrid import LIMIT, inspect
from preflight import check_worker
from report import correct
from run import check_qualification, fingerprint, save
from session_report import read
from trials import trial
from upstream_cases import PROJECTS, project
from verification import freeze
from workload import HELPER, SWARM, fetch, git, qualify

ARMS = ("paired", "solo-luna", "solo-terra")


def schedule(names, rounds, fixed=False):
    for r in range(1, rounds + 1):
        for index, name in enumerate(names):
            if fixed:
                yield r, name, "paired"
                continue
            shift = (r - 1 + index) % len(ARMS)
            for label in ARMS[shift:] + ARMS[:shift]:
                yield r, name, label


def prepare(root, name):
    cache = root / "upstream" / name
    upstream, base = PROJECTS[name][:2]
    if not cache.exists():
        fetch(cache, Project(upstream, base, "", ()))
    p = project(cache, name)
    folder = root / "qualification" / name
    result = qualify(cache, folder, p)
    if result["reference"] != git(cache, "rev-parse", base + "^{tree}"):
        raise ValueError(f"restored tree differs from upstream for {name}")
    result["fingerprint"] = fingerprint(p)
    save(folder / "result.json", result)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("mode", choices=("prepare", "live", "fixed", "recover-euler"))
    parser.add_argument("root", type=Path)
    parser.add_argument("--project", choices=PROJECTS, action="append")
    parser.add_argument("--rounds", type=int, choices=(1, 2, 3))
    parser.add_argument("--failed-round", type=int, choices=(1, 2, 3))
    parser.add_argument("--spend-credits", action="store_true")
    args = parser.parse_args()
    if args.spend_credits != (args.mode != "prepare"):
        parser.error("--spend-credits is required for live, fixed and recover-euler only")
    if args.mode == "recover-euler":
        if not args.failed_round or args.rounds or args.project:
            parser.error("recover-euler needs --failed-round without --project or --rounds")
    elif args.failed_round:
        parser.error("--failed-round requires recover-euler")
    names = args.project or list(PROJECTS)
    if len(names) != len(set(names)):
        parser.error("duplicate --project")
    root = args.root.resolve(strict=True)
    for key in ("SWARM_SESSION_TURN", "SWARM_SESSION_RESUME", "SWARM_SESSION_CWD",
                "SWARM_GATE_SANDBOX", "SWARM_GATE_SANDBOX_OPTIONAL", "SWARM_GATE_SANDBOX_WRITE",
                "PYTHONOPTIMIZE", "PYTEST_ADDOPTS"):
        os.environ.pop(key, None)
    os.environ["SWARM_HOME"] = str(root / "home")
    if args.mode == "recover-euler":
        from upstream_recovery import recover

        recover(root, args.failed_round)
        return
    if args.mode == "prepare":
        for name in names:
            print("qualifying", name, flush=True)
            prepare(root, name)
        return
    if args.mode == "live":
        parser.error("dynamic concurrency requires the archived session experiment eb6c767. Use fixed for four slots.")
    fixed = args.mode == "fixed"
    live(root, names, args.rounds or (1 if fixed else 3), fixed)


def live(root, names, rounds, fixed):
    projects = {n: project(root / "upstream" / n, n) for n in names}
    output = root / ("fixed" if fixed else "live")
    output.mkdir(mode=0o700)
    refs = {}
    for name, p in projects.items():
        folder = root / "qualification" / name
        q = json.loads(read(folder / "result.json"))
        if not check_qualification(p, q):
            raise ValueError(f"stale qualification for {name}")
        refs[name] = q["reference"]
        check_worker(root, name, p)
        freeze(folder / "source", p, output / "checks" / name)
    plan = list(schedule(names, rounds, fixed))
    policies = {k: POLICIES["terra-medium" if k == "solo-terra" else "hybrid"] for k in ARMS}
    save(output / "plan.json", {
        "plan": plan, "policies": policies, "credits_per_million": CREDITS,
        "dynamic_jobs": not fixed,
        "references": refs, "timeout_s": LIMIT, "jobs": 4, "verification_lanes": 4,
        "issues": {n: [i.name for i in p.issues] for n, p in projects.items()},
        "qualification": {n: fingerprint(p) for n, p in projects.items()},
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
        p = projects[name]
        key = f"{r}-{name}-{label}"
        print(key, flush=True)
        first, retry = policies[label]
        paired = label == "paired"
        args = SimpleNamespace(mode="live", model=first[0], effort=first[1], complex=False)
        experiment = SimpleNamespace(timeout=LIMIT, context="source" if paired else "plain",
                                     chains=False, dynamic=not fixed)
        # Retain the private review and per-call evidence, release the large temporary clones.
        work = output / key
        work.mkdir()
        with tempfile.TemporaryDirectory(dir=output, prefix=key + "-") as tmp:
            tree = Path(tmp)
            result = trial(root, name, "swarm" if paired else "solo", p, tree, args,
                           retry=retry, experiment=experiment)
            result.update(label=label, round=r)
            inspect(tree, result, policies[label])
            for path in (tree / "review.diff", tree / "grade" / "final.log"):
                if path.exists():
                    (work / path.name).write_bytes(read(path))
            for call in result["calls"]:
                folder = "queue" if call["attempt"] == 1 else "queue-resume"
                log = (tree / folder / call["worker"] / "agent.log" if paired
                       else tree / call["worker"] / "runner.log")
                (work / f"{call['attempt']}-{call['worker']}.log").write_bytes(read(log))
            save(work / "result.json", result)
        print(correct(result), "correct in", round(result["total_s"], 2), "seconds,",
              len(result["calls"]), "calls", flush=True)
        if not result["calls"] or any(c["usage"] is None for c in result["calls"]):
            sys.exit(f"Missing usage in {work}. Inspect logs before continuing.")
        if paired and result["groups"] != [[i.name, j.name] for i, j in zip(p.issues[::2], p.issues[1::2])]:
            sys.exit(f"unexpected planner output in {work}")


if __name__ == "__main__":
    main()
