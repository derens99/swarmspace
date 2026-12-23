#!/usr/bin/env python3
"""On/off benchmark for the worker-assist mechanisms with scripted agents.

Each scenario runs `swarm run` twice on the same synthetic repository and
task set, once without and once with one mechanism, and reports wall time,
gate runs, landed tasks and (where it applies) wrong work that landed.

Agents are shell scripts, so the numbers isolate what the queue does. What
the mechanisms change in a real agent's behaviour needs live agents; see
README.md ("Assist mechanisms").

    python3 assist_bench.py [--swarm target/release/swarm] [--gate-s 2.0]
                            [--reps 3] [--only check-land,flake,...] [--json out.json]
"""

from __future__ import annotations

import argparse
import json
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path

RUNNER = ["sh", "-c", "awk 'found { print } /^### SCRIPT$/ { found = 1 }' | sh"]


def git(repo: Path, *args: str) -> str:
    out = subprocess.run(
        ["git", "-C", str(repo), *args], check=True, capture_output=True, text=True
    )
    return out.stdout.strip()


def make_repo(root: Path) -> Path:
    repo = root / "repo"
    repo.mkdir(parents=True)
    git(repo, "init", "--quiet", "-b", "main")
    git(repo, "config", "user.name", "Bench")
    git(repo, "config", "user.email", "bench@localhost")
    git(repo, "config", "commit.gpgsign", "false")
    (repo / "base.txt").write_text("base\n")
    git(repo, "add", "--all")
    git(repo, "commit", "--quiet", "-m", "initial")
    return repo


def write_task(root: Path, name: str, script: str, frontmatter: str = "") -> str:
    path = root / "tasks" / f"{name}.md"
    path.parent.mkdir(parents=True, exist_ok=True)
    front = f"---\n{frontmatter}\n---\n" if frontmatter else ""
    path.write_text(f"{front}Task {name}.\n### SCRIPT\n{script}\n")
    return str(path)


def swarm_run(swarm: str, repo: Path, root: Path, label: str, test: str,
              tasks: list[str], flags: list[str]) -> dict:
    run_dir = root / f"run-{label}"
    started = time.monotonic()
    proc = subprocess.run(
        [swarm, "run", str(repo), f"bench/{label}", str(run_dir), test,
         *flags, *tasks, "--", *RUNNER],
        capture_output=True, text=True,
    )
    wall = time.monotonic() - started
    summary_path = run_dir / "summary.json"
    if not summary_path.exists():
        sys.stderr.write(proc.stdout[-2000:] + proc.stderr[-2000:])
        raise SystemExit(f"{label}: swarm run produced no summary (exit {proc.returncode})")
    summary = json.loads(summary_path.read_text())
    summary["wall_s"] = wall
    summary["exit"] = proc.returncode
    summary["tip"] = git(repo, "rev-parse", f"bench/{label}")
    return summary


def on_branch(repo: Path, tip: str, check: str) -> bool:
    """Run a shell check against a clean export of `tip`."""
    with tempfile.TemporaryDirectory() as scratch:
        archive = subprocess.run(
            ["git", "-C", str(repo), "archive", tip], check=True, capture_output=True
        )
        subprocess.run(["tar", "-x", "-C", scratch], input=archive.stdout, check=True)
        return subprocess.run(["sh", "-c", check], cwd=scratch).returncode == 0


# --------------------------------------------------------------------------
# Scenarios. Each returns {arm: metrics}.
# --------------------------------------------------------------------------

def scenario_check(swarm: str, gate_s: float, train: bool) -> dict:
    """Six agents; three first submit work that does not compile, then fix it."""
    out = {}
    for arm in ("off", "on"):
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch).resolve()
            repo = make_repo(root)
            tasks = []
            for i in range(1, 7):
                if i % 2 == 0:
                    script = (
                        f"echo syntax-error > f{i}.broken\n"
                        f"echo feature > f{i}.txt\n"
                        "sh .swarm/land >/dev/null 2>&1\n"
                        f"rm -f f{i}.broken\n"
                        "sh .swarm/land >/dev/null 2>&1\n"
                    )
                else:
                    script = f"echo feature > f{i}.txt\nsh .swarm/land >/dev/null 2>&1\n"
                tasks.append(write_task(root, f"t{i}", script))
            compiles = "! ls *.broken >/dev/null 2>&1"
            test = f"sleep {gate_s}; {compiles}"
            flags = ["--train", "--land", "--max-train-size", "6"] if train else ["--land"]
            if arm == "on":
                flags += ["--check", compiles]
            s = swarm_run(swarm, repo, root, arm, test, tasks, flags)
            out[arm] = {
                "wall_s": s["wall_s"], "gates": s["gates"], "landed": s["landed"],
                "tasks": 6, "check_land_rejections": s["check_land_rejections"],
            }
    return out


def scenario_flake(swarm: str, gate_s: float) -> dict:
    """Six healthy tasks; the gate flakes on its 3rd and 6th invocation."""
    out = {}
    for arm in ("off", "on"):
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch).resolve()
            repo = make_repo(root)
            counter = root / "gate-count"
            tasks = [write_task(root, f"t{i}", f"echo feature > f{i}.txt") for i in range(1, 7)]
            test = (
                f"sleep {gate_s}; echo x >> '{counter}'; n=$(wc -l < '{counter}' | tr -d ' '); "
                "if [ \"$n\" -eq 3 ] || [ \"$n\" -eq 6 ]; then "
                "echo 'FAIL: test_clock (tests.TimeSuite.test_clock)'; exit 1; fi; echo ok"
            )
            flags = ["--jobs", "1"]
            if arm == "on":
                flags += ["--flake-retry", "1"]
            s = swarm_run(swarm, repo, root, arm, test, tasks, flags)
            out[arm] = {
                "wall_s": s["wall_s"], "gates": s["gates"], "landed": s["landed"],
                "tasks": 6, "flakes_caught": s["flakes_caught"],
                "flake_reruns": s["flake_reruns"],
            }
    return out


def scenario_flake_real(swarm: str, gate_s: float) -> dict:
    """The cost side: two of six tasks really break a test. No flakes."""
    out = {}
    for arm in ("off", "on"):
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch).resolve()
            repo = make_repo(root)
            tasks = []
            for i in range(1, 7):
                extra = "echo bug > bug.txt\n" if i in (2, 5) else ""
                tasks.append(write_task(root, f"t{i}", f"{extra}echo feature > f{i}.txt"))
            test = (
                f"sleep {gate_s}; if [ -f bug.txt ]; then "
                "echo 'FAIL: test_total (tests.CartSuite.test_total)'; exit 1; fi; echo ok"
            )
            flags = ["--jobs", "1"]
            if arm == "on":
                flags += ["--flake-retry", "1"]
            s = swarm_run(swarm, repo, root, arm, test, tasks, flags)
            out[arm] = {
                "wall_s": s["wall_s"], "gates": s["gates"], "landed": s["landed"],
                "tasks": 6, "flake_reruns": s["flake_reruns"],
            }
    return out


def scenario_accept(swarm: str, gate_s: float) -> dict:
    """Six tasks; two pass the test suite without doing what was asked."""
    out = {}
    for arm in ("off", "on"):
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch).resolve()
            repo = make_repo(root)
            tasks, checks = [], []
            for i in range(1, 7):
                check = f"grep -q done f{i}.txt"
                checks.append(check)
                word = "todo" if i in (3, 6) else "done"
                # `expect:` is not a key swarm knows, so the off arm ignores it.
                key = "accept" if arm == "on" else "expect"
                tasks.append(write_task(root, f"t{i}", f"echo {word} > f{i}.txt",
                                        frontmatter=f"{key}: {check}"))
            s = swarm_run(swarm, repo, root, arm, f"sleep {gate_s}; true", tasks, ["--jobs", "1"])
            wrong = sum(
                1 for i, check in enumerate(checks, start=1)
                if on_branch(repo, s["tip"], f"test -f f{i}.txt")
                and not on_branch(repo, s["tip"], check)
            )
            out[arm] = {
                "wall_s": s["wall_s"], "gates": s["gates"], "landed": s["landed"],
                "tasks": 6, "wrong_work_landed": wrong,
                "accept_failures": s["accept_failures"],
            }
    return out


SCENARIOS = {
    "check-land": lambda swarm, g: scenario_check(swarm, g, train=False),
    "check-train": lambda swarm, g: scenario_check(swarm, g, train=True),
    "flake": scenario_flake,
    "flake-real-failures": scenario_flake_real,
    "accept": scenario_accept,
}


def main() -> None:
    here = Path(__file__).resolve().parent
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--swarm", default=str(here.parent.parent / "target/release/swarm"))
    parser.add_argument("--gate-s", type=float, default=2.0)
    parser.add_argument("--reps", type=int, default=3)
    parser.add_argument("--only", default="")
    parser.add_argument("--json", default="")
    args = parser.parse_args()
    if not shutil.which(args.swarm) and not Path(args.swarm).exists():
        raise SystemExit(f"swarm binary not found: {args.swarm}")
    names = [n for n in args.only.split(",") if n] or list(SCENARIOS)

    results: dict = {}
    for name in names:
        reps = [SCENARIOS[name](args.swarm, args.gate_s) for _ in range(args.reps)]
        merged: dict = {}
        for arm in ("off", "on"):
            keys = reps[0][arm].keys()
            merged[arm] = {
                key: statistics.median(rep[arm][key] for rep in reps) for key in keys
            }
            merged[arm]["wall_min"] = min(rep[arm]["wall_s"] for rep in reps)
            merged[arm]["wall_max"] = max(rep[arm]["wall_s"] for rep in reps)
        results[name] = merged
        print(f"done: {name}", file=sys.stderr)

    print(f"\nGate {args.gate_s:.1f}s, median of {args.reps} runs, scripted agents.\n")
    print("| Scenario | Arm | Wall s (min–max) | Gates | Landed | Other |")
    print("| --- | --- | --- | --- | --- | --- |")
    for name, arms in results.items():
        for arm in ("off", "on"):
            m = arms[arm]
            other = ", ".join(
                f"{key}={m[key]:g}" for key in m
                if key not in ("wall_s", "wall_min", "wall_max", "gates", "landed", "tasks")
            )
            print(
                f"| {name} | {arm} | {m['wall_s']:.1f} ({m['wall_min']:.1f}–{m['wall_max']:.1f}) "
                f"| {m['gates']:g} | {m['landed']:g}/{m['tasks']:g} | {other} |"
            )
    if args.json:
        Path(args.json).write_text(json.dumps(
            {"gate_s": args.gate_s, "reps": args.reps, "results": results}, indent=2) + "\n")


if __name__ == "__main__":
    main()
