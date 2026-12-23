# /// script
# requires-python = "==3.12.*"
# dependencies = ["pytest==8.4.2", "pytest-mock==3.15.1", "simplejson==3.20.2", "tomli-w==1.2.0", "typing-extensions==4.15.0"]
# ///
"""Compare independent repair workflows on complete upstream trees."""

import argparse
import dataclasses
import hashlib
import json
import math
import os
import shutil
import subprocess as sp
import sys
from pathlib import Path

sys.dont_write_bytecode = True
from cases import PROJECTS
from preflight import check_worker
from scale import SCALE
from maintenance import MAINTENANCE, DIAGNOSTIC
from complex_cases import COMPLEX
from trials import ARMS, TIMEOUT, trial
from verification import freeze
from workload import HELPER, SWARM, fetch, qualify


def fingerprint(project):
    body = json.dumps(dataclasses.asdict(project), sort_keys=True)
    return hashlib.sha256(body.encode()).hexdigest()


def check_qualification(project, result):
    names = {i.name for i in project.issues}
    if result.get("fingerprint") != fingerprint(project) or result["base"] != project.base:
        return False
    for stage, expected in (("before", False), ("after", True)):
        if result[stage]["controls"] is not True:
            return False
        for key in ("public", "hidden"):
            checks = result[stage][key]
            if set(checks) != names or any(v is not expected for v in checks.values()):
                return False
    return True


def save(path, data):
    tmp = path.with_suffix(".tmp")
    tmp.write_text(json.dumps(data, indent=2) + "\n")
    tmp.replace(path)


def order(name, repetition, projects=PROJECTS, arms=ARMS):
    offset = (list(projects).index(name) + repetition - 1) % len(arms)
    return arms[offset:] + arms[:offset]


HYBRID_MODES = ("hybrid", "chains", "explicit")
PAID_MODES = ("live", "matrix", *HYBRID_MODES)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("mode", choices=("fetch", "qualify", "replay", "grouping", *PAID_MODES))
    parser.add_argument("directory", type=Path)
    parser.add_argument("--project", choices=PROJECTS.keys() | SCALE.keys() | COMPLEX.keys() | MAINTENANCE.keys() | {"networkx"}, action="append")
    selection = parser.add_mutually_exclusive_group()
    selection.add_argument("--complex", action="store_true", help="use multi-module backlogs with fresh workers")
    selection.add_argument("--maintenance", action="store_true", help="60 seeded Python and JavaScript repairs")
    selection.add_argument("--euler", action="store_true", help="isolated NetworkX acceptance diagnostic")
    selection.add_argument("--scale", action="store_true", help="use the larger seeded backlogs")
    parser.add_argument("--baseline", type=Path, help="compare a previous swarm binary instead of the script")
    parser.add_argument("--rounds", type=int, choices=(1, 2, 3), default=1)
    parser.add_argument("--model", default="reference")
    parser.add_argument("--effort", choices=("low", "medium", "high", "xhigh", "max"), default="medium")
    parser.add_argument("--usd-per-million", nargs=3, type=float, metavar=("INPUT", "CACHED", "OUTPUT"),
                        help="freeze estimated model prices for a live comparison")
    parser.add_argument("--spend-credits", action="store_true")
    args = parser.parse_args()
    if args.usd_per_million and (
        args.mode != "live" or any(not math.isfinite(x) or x < 0 for x in args.usd_per_million)
    ):
        parser.error("--usd-per-million requires live mode and finite nonnegative prices")
    if args.mode == "live" and args.maintenance and not args.usd_per_million:
        parser.error("--maintenance live requires --usd-per-million INPUT CACHED OUTPUT")
    if args.mode == "grouping" and args.rounds != 1:
        parser.error("grouping runs one matched pair per project")
    if args.mode == "live" and (not args.spend_credits or args.model == "reference"):
        parser.error("live requires --spend-credits and an explicit --model")
    if args.mode == "matrix" and (
        not args.scale or not args.spend_credits or args.model != "reference" or args.effort != "medium"
    ):
        parser.error("matrix requires --scale --spend-credits and uses fixed model and effort settings")
    if args.mode in HYBRID_MODES:
        parser.error(f"{args.mode} requires the archived session experiment eb6c767")
    if args.mode in PAID_MODES and not shutil.which("codex"):
        parser.error(f"{args.mode} requires codex on PATH")
    if args.mode not in PAID_MODES and (args.spend_credits or args.model != "reference"):
        parser.error("--spend-credits and --model only apply to live")
    for key in (
        "SWARM_SESSION_TURN",
        "SWARM_SESSION_RESUME",
        "SWARM_SESSION_CWD",
        "SWARM_GATE_SANDBOX",
        "SWARM_GATE_SANDBOX_OPTIONAL",
        "SWARM_GATE_SANDBOX_WRITE",
        "PYTHONOPTIMIZE",
        "PYTEST_ADDOPTS",
    ):
        os.environ.pop(key, None)
    root = args.directory.resolve()
    os.environ["SWARM_HOME"] = str(root / "home")
    projects = COMPLEX if args.complex else SCALE if args.scale else PROJECTS
    if args.maintenance or args.euler:
        projects = MAINTENANCE if args.maintenance else {"networkx": DIAGNOSTIC}
        if args.baseline or args.mode == "grouping":
            parser.error("maintenance and Euler require the three standard workflows")
        if args.maintenance and not shutil.which("node"):
            parser.error("--maintenance requires Node.js for the Underscore checks")
        if args.euler and args.mode == "live":
            parser.error("--euler is an offline diagnostic only")
    names = args.project or list(projects)
    if any(name not in projects for name in names) or ((args.scale or args.complex) and args.mode == "grouping"):
        parser.error("check --project and workload selection (grouping requires historical projects)")
    arms = ARMS
    if args.baseline:
        if args.mode not in ("replay", "live") or not args.baseline.is_file():
            parser.error("--baseline requires an existing swarm binary and live or replay")
        args.baseline = args.baseline.resolve()
        arms = ("solo", "previous", "swarm")
    if len(names) != len(set(names)):
        parser.error("duplicate --project")
    if args.mode in ("fetch", "qualify"):
        for name in names:
            project = projects[name]
            cache = root / "upstream" / name
            print(args.mode, name, flush=True)
            if args.mode == "fetch":
                fetch(cache, project)
            else:
                folder = root / "qualification" / name
                result = qualify(cache, folder, project)
                result["fingerprint"] = fingerprint(project)
                save(folder / "result.json", result)
        return

    version = sp.check_output([SWARM, "--version"], text=True).strip()
    if not version.startswith("swarm 0.4."):
        parser.error(f"expected Swarmspace 0.4 at {SWARM}, found {version}")
    references = {}
    for name in names:
        qualified = json.loads((root / "qualification" / name / "result.json").read_text())
        if not check_qualification(projects[name], qualified):
            parser.error(f"stale qualification for {name}")
        references[name] = qualified["reference"]
    output = root / args.mode
    if output.exists():
        parser.error(f"refusing to overwrite existing trials in {output}")
    if args.mode in PAID_MODES:
        for name in names:
            check_worker(root, name, projects[name])
    output.mkdir(mode=0o700)
    if args.mode == "grouping":
        from grouping import compare

        compare(root, output, references, save)
        return
    for name in names:
        freeze(root / "qualification" / name / "source", projects[name], output / "checks" / name)
    if args.mode == "matrix":
        from effort import compare

        compare(root, output, references, args.rounds, save)
        return
    plan = [(r, name, arm) for r in range(1, args.rounds + 1) for name in names for arm in order(name, r, projects, arms)]
    save(
        output / "plan.json",
        {
            "model": args.model,
            "effort": args.effort,
            "version": version,
            "platform": sys.platform,
            "usd_per_million": args.usd_per_million,
            "jobs": 4,
            "attempts": 2,
            "node": sp.check_output(["node", "--version"], text=True).strip() if args.maintenance else None,
            "qualification": {name: fingerprint(projects[name]) for name in names},
            "swarm_sha256": hashlib.sha256(SWARM.read_bytes()).hexdigest(),
            "plan": plan,
            "arms": arms,
            "issues": {name: [i.name for i in projects[name].issues] for name in names},
            "baseline_sha256": hashlib.sha256(args.baseline.read_bytes()).hexdigest() if args.baseline else None,
            "helper_sha256": hashlib.sha256(HELPER.read_bytes()).hexdigest(),
            "timeout_s": TIMEOUT,
            "independent": True,
            "sessions_dynamic": False,
            "shared_baseline_planner": bool(args.complex and args.baseline),
            "independent_sha256": {
                str(p.relative_to(output / "checks")): hashlib.sha256(p.read_bytes()).hexdigest()
                for p in sorted((output / "checks").glob("*/*.md"))
            },
            "policy": "group-checked, split unresolved on retry",
            "references": references,
            "python": sys.version.split()[0],
        },
    )
    fields = ["minutes"]
    if args.maintenance:
        fields += ["escaped_regressions", "false_stops"]
    (output / "review.csv").write_text(
        "trial," + ",".join(fields) + "\n"
        + "".join(f"{r}-{name}-{arm}" + "," * len(fields) + "\n" for r, name, arm in plan)
    )
    failures = []
    for r, name, arm in plan:
        print(r, name, arm, flush=True)
        work = output / f"{r}-{name}-{arm}"
        result = trial(root, name, arm, projects[name], work, args)
        if args.mode == "live" and args.maintenance:
            from session_report import inspect_call, read

            for call in result["calls"]:
                if arm == "swarm":
                    directory = "queue" if call["attempt"] == 1 else "queue-resume"
                    log = work / directory / call["worker"] / "agent.log"
                else:
                    log = work / call["worker"] / "runner.log"
                inspect_call(read(log), call)
        save(work / "result.json", result)
        print(result["score"], flush=True)
        if args.mode == "live" and (not result["calls"] or any(c["usage"] is None for c in result["calls"])):
            sys.exit(
                f"Missing Codex usage in {work}. Check the runner logs before spending more."
            )
        if args.mode == "replay" and (
            result["tree"] != references[name]
            or not result["score"]
            or not result["score"]["controls"]
            or not all(result["score"]["public"].values())
            or not all(result["score"]["hidden"].values())
            or not all(result["score"]["independent"].values())
            or not any(c["attempt"] == 2 for c in result["calls"])
        ):
            failures.append(work.name)
    if failures:
        sys.exit(f"Reference replay failed: {failures}")


if __name__ == "__main__":
    main()
