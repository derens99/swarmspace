#!/usr/bin/env python3
"""Paired, offline Swarm replay on pinned upstream source trees."""
import argparse
import hashlib
import json
import os
import platform
import re
import shlex
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
import xml.etree.ElementTree as ET
from pathlib import Path

HERE = Path(__file__).resolve().parent
ARMS = {
    "simple": [],
    "optimized": ["--train", "--max-train-size", "4", "--warm-workers"],
}
PUBLISH = "pilot"
TEST_ARGS = [sys.executable, "-B", "-m", "pytest", "-q", "-p", "no:cacheprovider"]


def command(args, cwd=None, *, env=None, data=None, check=True, timeout=240):
    return subprocess.run(args, cwd=cwd, env=env, input=data, capture_output=True,
                          check=check, timeout=timeout, text=True)


def git(path, *args, **kwargs):
    kwargs.setdefault("env", git_environment())
    return command(["git", "-C", str(path), *args], **kwargs)


def write_json(path, value):
    path.write_text(json.dumps(value, indent=2) + "\n")


def patch(source, revision, path, context=None):
    flags = ["--binary", "--no-renames", "--no-ext-diff", "--no-textconv"]
    if context is not None:
        flags.append(f"--unified={context}")
    return git(source, "diff", *flags, revision + "^", revision, "--", path).stdout


def clone(source, branch, revision, dest):
    command(["git", "clone", "--quiet", "--depth", "1", "--single-branch",
             "--branch", branch, source.as_uri(), str(dest)], env=git_environment())
    if git(dest, "rev-parse", "HEAD").stdout.strip() != revision:
        raise ValueError(f"{source}: {branch} does not point to {revision}")
    git(dest, "switch", "--quiet", "-C", "main")
    git(dest, "remote", "remove", "origin")
    git(dest, "config", "user.name", "Swarm Replay")
    git(dest, "config", "user.email", "swarm-replay@example.invalid")


def apply(repo, diff):
    git(repo, "apply", "--whitespace=nowarn", "-", data=diff)


def render_task(profile, task):
    task_file = HERE / "tasks" / profile["name"] / f'{task["id"]}.md'
    if task_file.is_file():
        return task_file.read_text()
    return f'# {task["id"]} — {task["title"]}\n'


def prepare(profile, source, dest):
    dest.mkdir()
    changes = []
    for task in profile["tasks"]:
        identifier, revision = task["id"], task["revision"]
        if not task["cases"]:
            raise ValueError(f"{identifier}: at least one regression case is required")
        implementation = patch(source, revision, profile["source_path"], profile["patch_context"])
        oracle = patch(source, revision, "tests", profile["patch_context"])
        if not implementation.strip() or not oracle.strip():
            raise ValueError(f"{identifier}: expected both a source edit and an oracle edit")
        changes.append({**task, "implementation": implementation, "oracle": oracle})
        (dest / f"{identifier}.patch").write_text(implementation)
        (dest / f"{identifier}.md").write_text(
            render_task(profile, task) + f"\nSWARM_PILOT_TASK={identifier}\n")
    return changes


def gate_command(profile, tasks):
    excluded = sorted({case for task in tasks for case in task["cases"]})
    return [*pytest_command(profile), *profile["gate_paths"],
            *[f"--deselect={case}" for case in excluded]]


def pytest_command(profile):
    return [*TEST_ARGS, *profile.get("pytest_args", [])]


def case_report(path):
    """Group parameterized junit outcomes by unparameterized pytest node."""
    if not path.exists():
        return {}
    outcomes = {}
    for case in ET.parse(path).iter("testcase"):
        key = case.get("classname", "") + "." + case.get("name", "").split("[", 1)[0]
        passed = all(case.find(status) is None for status in ("error", "failure", "skipped"))
        outcomes[key] = outcomes.get(key, True) and passed
    return outcomes


def oracle_checks(repo, tasks, output, env, profile, full=False):
    for task in tasks:
        apply(repo, task["oracle"])
    junit = output.with_suffix(".xml")
    if full:
        paths = ["tests"]
    else:
        paths = sorted({case for task in tasks for case in task["cases"]})
    excluded = [f"--deselect={case}" for case in profile.get("oracle_exclude", [])]
    report = command([*pytest_command(profile), f"--junitxml={junit}", *excluded, *paths],
                     repo, env=env, check=False, timeout=180)
    output.write_text(report.stdout + report.stderr)
    outcomes = case_report(junit)
    verified = {}
    for task in tasks:
        case_keys = [case.removesuffix(".py").replace(".py::", "::")
                     .replace("/", ".").replace("::", ".") for case in task["cases"]]
        verified[task["id"]] = all(outcomes.get(key, False) for key in case_keys)
    return report.returncode, verified


def git_environment():
    env = os.environ.copy()
    env = {key: value for key, value in env.items() if not key.startswith("GIT_")}
    env.update(GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull)
    return env


def fresh_env(root):
    env = {key: value for key, value in git_environment().items()
           if not key.startswith(("SWARM_", "PYTEST_", "PYTHON"))}
    env.update(PYTEST_DISABLE_PLUGIN_AUTOLOAD="1", PYTHONHASHSEED="0",
               PYTHONDONTWRITEBYTECODE="1", UV_OFFLINE="1",
               SWARM_HOME=str(root / "home"), XDG_CACHE_HOME=str(root / "cache"),
               TMPDIR=str(root / "tmp"))
    (root / "tmp").mkdir()
    return env


def qualify(profile, seed, tasks, output):
    """Positive controls: exact historical changes plus external tests at the benchmark base."""
    output.mkdir()
    scratch = seed.parent / f'control-{profile["name"]}'
    scratch.mkdir()
    env = fresh_env(scratch)
    checkout = scratch / "checkout"
    clone(seed, "main", profile["base"], checkout)
    gate = command(gate_command(profile, tasks), checkout, env=env, check=False)
    (output / "base-gate.log").write_text(gate.stdout + gate.stderr)
    for task in tasks:
        apply(checkout, task["implementation"])
    source_gate = command(gate_command(profile, tasks), checkout, env=env, check=False)
    (output / "patched-gate.log").write_text(source_gate.stdout + source_gate.stderr)
    code, verified = oracle_checks(checkout, tasks, output / "patched-oracle.log", env, profile,
                                   full=profile["full_oracle"])
    if gate.returncode or source_gate.returncode or code or not all(verified.values()):
        raise RuntimeError(f"{profile['name']}: qualification failed: {verified}; see {output}")
    negative = {}
    ineffective = []
    for task in tasks:
        # Each regression sees only its own test patch on the base. A missing
        # import for a new provider must not prevent unrelated cases from running.
        git(checkout, "reset", "--hard")
        git(checkout, "clean", "-fd")
        log = output / f'base-oracle-{task["id"]}.log'
        neg_code, scored = oracle_checks(checkout, [task], log, env, profile)
        if not neg_code or any(scored.values()):
            ineffective.append(task["id"])
        negative.update(scored)
    if ineffective:
        raise RuntimeError(f"{profile['name']}: ineffective negative controls {ineffective}; see {output}")
    return {"base_gate": True, "patched_gate": True, "patched_oracle": verified,
            "base_oracle": negative}


def replay(patches):
    """Apply one source-only edit and record actual worker overlap."""
    prompt = sys.stdin.read()
    identifiers = re.findall(r"^SWARM_PILOT_TASK=([a-z0-9-]+)$", prompt, re.MULTILINE)
    if len(identifiers) != 1:
        raise ValueError("expected one task identifier on stdin")
    item = identifiers[0]
    trace = Path(os.environ["SWARM_PILOT_TRACE"]) / f"{item}.json"
    started = time.monotonic_ns()
    try:
        # A fixed delay approximates a minimal asynchronous edit and makes peaks measurable.
        time.sleep(0.5)
        apply(Path.cwd(), (patches / f"{item}.patch").read_text())
    finally:
        write_json(trace, [started, time.monotonic_ns()])
    print(json.dumps({"total_cost_usd": 0.0, "replay_task": item}))


def replay_peak(trace):
    sequence = []
    for item in trace.glob("*.json"):
        start, end = json.loads(item.read_text())
        sequence.extend(((start, 1), (end, -1)))
    peak = active = 0
    for _, delta in sorted(sequence):
        active += delta
        peak = max(peak, active)
    return peak


def run_trial(args, profile, seed, patch_dir, tasks, output, jobs, arm, rep):
    output.mkdir()
    with tempfile.TemporaryDirectory(prefix="swp-", dir=args.work) as scratch:
        root = Path(scratch)
        source, run_dir, audit = (root / name for name in ("repo", "run", "audit"))
        clone(seed, "main", profile["base"], source)
        env = fresh_env(root)
        trace = root / "trace"
        trace.mkdir()
        env["SWARM_PILOT_TRACE"] = str(trace)
        request = [str(args.swarm), "run", str(source), PUBLISH, str(run_dir),
                   shlex.join(gate_command(profile, tasks)), "--jobs", str(jobs),
                   "--timeout", "45", "--test-timeout", "120", *ARMS[arm],
                   *[str(patch_dir / f'{task["id"]}.md') for task in tasks], "--",
                   sys.executable, "-B", str(Path(__file__).resolve()), "--worker", str(patch_dir)]
        started = time.monotonic()
        try:
            result = command(request, env=env, check=False, timeout=args.timeout)
            code = result.returncode
            (output / "swarm.log").write_text(result.stdout + result.stderr)
        except subprocess.TimeoutExpired as exc:
            code = -1
            (output / "swarm.log").write_bytes(
                (exc.stdout or b"") + (exc.stderr or b"") +
                f"Swarm exceeded {args.timeout}s\n".encode())
        wall = time.monotonic() - started
        for filename in ("summary.json", "results.tsv"):
            if (run_dir / filename).exists():
                shutil.copyfile(run_dir / filename, output / filename)
        summary_path = output / "summary.json"
        report = json.loads(summary_path.read_text()) if summary_path.exists() else {}
        report_tip = report.get("tip")
        branch_tip = git(source, "rev-parse", "--verify", PUBLISH, check=False)
        check_started = time.monotonic()
        verified = {}
        oracle_code = None
        if report_tip and report_tip == branch_tip.stdout.strip():
            clone(source, PUBLISH, report_tip, audit)
            try:
                oracle_code, verified = oracle_checks(audit, tasks, output / "oracle.log", env, profile,
                                                       full=profile["full_oracle"])
            except subprocess.CalledProcessError as exc:
                (output / "oracle.log").write_text(exc.stdout + exc.stderr)
        verify_wall = time.monotonic() - check_started
        count = sum(verified.values())
        end_to_end = wall + verify_wall
        peak = replay_peak(trace)
        row = {
            "repo": profile["name"], "rep": rep, "jobs": jobs, "arm": arm, "code": code,
            "requested": len(tasks), "peak_workers": peak, "landed": report.get("landed", 0),
            "gates": report.get("gates"), "conflicts": report.get("conflicts"),
            "verified": count, "verified_by_task": verified, "oracle_code": oracle_code,
            "swarm_s": round(wall, 3), "oracle_s": round(verify_wall, 3),
            "verified_per_h": round(count * 3600 / end_to_end, 1),
            "runner_s_per_verified": round(report["agent_s_total"] / count, 3)
            if count and "agent_s_total" in report else None,
            "api_usd_per_verified": 0.0 if count else None,
            "end_to_end_s_per_verified": round(end_to_end / count, 3) if count else None,
        }
        write_json(output / "trial.json", row)
        return row


def summarize(output, rows, metadata):
    write_json(output / "results.json", {"metadata": metadata, "trials": rows})
    lines = ["# Real repository replay", "",
             "Throughput includes the independent verification checkout and tests.", "",
             "| Repository | Jobs | Arm | Reps | Peak | Verified | Gates | Swarm s | Oracle s | Verified/h | Runner s/verified | Elapsed s/verified | API $/verified |",
             "| --- | ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |"]
    metrics = ("gates", "swarm_s", "oracle_s", "verified_per_h", "runner_s_per_verified",
               "end_to_end_s_per_verified", "api_usd_per_verified")
    for key in sorted({(row["repo"], row["jobs"], row["arm"]) for row in rows}):
        group = [row for row in rows if (row["repo"], row["jobs"], row["arm"]) == key]
        peaks = [row["peak_workers"] for row in group]
        verified, requested = (sum(row[field] for row in group) for field in ("verified", "requested"))
        means = []
        for metric in metrics:
            series = [row[metric] for row in group if row[metric] is not None]
            means.append(f"{statistics.median(series):.2f}" if series else "—")
        fields = (*key, len(group), f"{min(peaks)}–{max(peaks)}", f"{verified}/{requested}", *means)
        lines.append("| " + " | ".join(str(field) for field in fields) + " |")
    (output / "summary.md").write_text("\n".join(lines) + "\n")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--swarm", type=Path)
    parser.add_argument("--source", action="append", default=[], help="NAME=/path/to/upstream-clone")
    parser.add_argument("--out", type=Path)
    parser.add_argument("--work", type=Path, default=Path(tempfile.gettempdir()))
    parser.add_argument("--jobs", nargs="+", type=int, default=[5, 12, 20])
    parser.add_argument("--arms", nargs="+", choices=ARMS, default=list(ARMS))
    parser.add_argument("--reps", type=int, default=2)
    parser.add_argument("--limit", type=int)
    parser.add_argument("--timeout", type=int, default=240)
    parser.add_argument("--qualify-only", action="store_true")
    parser.add_argument("--start-file", type=Path,
                        help="qualify inputs first and wait for this file before timing")
    parser.add_argument("--worker", type=Path, help=argparse.SUPPRESS)
    parser.add_argument("--swarm-source", default="unknown",
                        help="recorded commit or source-tree fingerprint of supplied Swarm binary")
    args = parser.parse_args()
    if args.worker:
        replay(args.worker)
        return 0
    if not (args.source and args.out and (args.swarm or args.qualify_only)):
        parser.error("--source, --out and --swarm are required; --qualify-only skips Swarm")
    if args.reps < 1 or min(args.jobs) < 1 or (args.limit is not None and args.limit < 1):
        parser.error("--reps, --jobs and --limit must be positive")
    args.work = args.work.resolve()
    args.out = args.out.resolve()
    args.swarm = args.swarm.resolve() if args.swarm else None
    args.out.mkdir(parents=True, exist_ok=False)
    args.work.mkdir(parents=True, exist_ok=True)
    rows = []
    metadata = {
        "platform": platform.platform(), "logical_cpus": os.cpu_count(),
        "python": sys.version.split()[0],
        "swarm": command([str(args.swarm), "--version"]).stdout.strip() if args.swarm else None,
        "swarm_sha256": hashlib.sha256(args.swarm.read_bytes()).hexdigest() if args.swarm else None,
        "swarm_source": args.swarm_source, "reps": args.reps, "jobs": args.jobs,
        "arms": {arm: ARMS[arm] for arm in args.arms}, "profiles": {},
    }
    with tempfile.TemporaryDirectory(prefix="swp-input-", dir=args.work) as temp:
        session = Path(temp)
        prepared = []
        for descriptor in args.source:
            name, folder = descriptor.split("=", 1)
            profile = json.loads((HERE / f"{name}.json").read_text())
            profile["tasks"] = profile["tasks"][:args.limit]
            source = Path(folder).resolve()
            case_dir = args.out / name
            case_dir.mkdir()
            seed, patch_dir = session / f"seed-{name}", session / f"patch-{name}"
            clone(source, profile["tag"], profile["base"], seed)
            tasks = prepare(profile, source, patch_dir)
            controls = qualify(profile, seed, tasks, case_dir / "controls")
            metadata["profiles"][name] = {
                "base": profile["base"], "tasks": [task["revision"] for task in tasks],
                "gate_paths": profile["gate_paths"], "full_oracle": profile["full_oracle"],
                "controls": controls,
            }
            print(f"{name}: qualified {len(tasks)} independent regression controls", flush=True)
            prepared.append((profile, seed, patch_dir, tasks, case_dir))
        summarize(args.out, rows, metadata)
        if args.qualify_only:
            return 0
        if args.start_file:
            print(f"Waiting for {args.start_file} before timing", flush=True)
            while not args.start_file.exists():
                time.sleep(0.5)
        for profile, seed, patch_dir, tasks, case_dir in prepared:
            for rep in range(1, args.reps + 1):
                arms = args.arms[::1 if rep % 2 else -1]
                for jobs in args.jobs:
                    for arm in arms:
                        output = case_dir / f"jobs{jobs}-rep{rep}-{arm}"
                        row = run_trial(args, profile, seed, patch_dir, tasks, output, jobs, arm, rep)
                        rows.append(row)
                        summarize(args.out, rows, metadata)
                        print(f"{profile['name']} jobs={jobs} rep={rep} {arm}: "
                              f"{row['verified']}/{row['requested']} verified, "
                              f"peak {row['peak_workers']}, {row['swarm_s']}s Swarm",
                              flush=True)
    summarize(args.out, rows, metadata)
    failed = [
        (row["repo"], row["jobs"], row["rep"], row["arm"])
        for row in rows
        if row["code"] or row["oracle_code"]
        or row["landed"] != row["requested"] or row["verified"] != row["requested"]
        or row["peak_workers"] != min(row["jobs"], row["requested"])
    ]
    if failed:
        print(f"Trials missed a landing, verification or concurrency target: {failed}",
              file=sys.stderr)
    return int(bool(failed))


if __name__ == "__main__":
    sys.exit(main())
