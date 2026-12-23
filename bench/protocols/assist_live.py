#!/usr/bin/env python3
"""Live-agent on/off experiments for the assist mechanisms (fixture-assist).

    uv run assist_live.py trap   <work> <results>   # notes + run memory
    uv run assist_live.py accept <work> <results>   # acceptance checks (+ check tier)
    uv run assist_live.py dag    <work> <results>   # .swarm/blocked-on
    uv run assist_live.py preflight <work> <results>  # accept check before a slow gate
    uv run assist_live.py scale  <work> <results>   # the same on 12-task fixture-scale
    uv run assist_live.py models <work> <results>   # worker models compared on fixture-scale

Each arm starts on a fresh copy of the same fixture repository and the driver
writes <results>/<experiment>.json. Live workers are headless Claude Code
agents started by haiku.sh (Haiku, medium effort by default).
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import shlex
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from collections import Counter
from pathlib import Path

if __package__:
    from .historical import require_030
else:
    from historical import require_030

HERE = Path(__file__).resolve().parent
FIXTURE = HERE / "fixture-assist"
SWARM = HERE.parent.parent / "target/release/swarm"
RUNNER = HERE / "haiku.sh"
GATE = "python3 tools/gen_tables.py >/dev/null && python3 -m unittest discover -s tests -t ."
BASE_FLAGS = ["--land", "--union=append-only", "--timeout", "420", "--test-timeout", "120",
              "--max-cost-usd", "2"]


def git(repo: Path, *args: str) -> str:
    return subprocess.run(["git", "-C", str(repo), *args], check=True,
                          capture_output=True, text=True).stdout.strip()


def fresh_repo(work: Path, label: str, fixture: Path = FIXTURE) -> Path:
    repo = work / f"repo-{label}"
    shutil.copytree(fixture / "repo", repo)
    git(repo, "init", "--quiet", "-b", "main")
    git(repo, "config", "user.name", "Bench")
    git(repo, "config", "user.email", "bench@localhost")
    git(repo, "config", "commit.gpgsign", "false")
    git(repo, "add", "--all")
    git(repo, "commit", "--quiet", "-m", "fixture")
    return repo


def prepare_tasks(work: Path, label: str, source: str, accept_key: str = "expect") -> list[str]:
    target = work / f"tasks-{label}"
    target.mkdir(parents=True)
    paths = []
    for task in sorted((FIXTURE / source).glob("*.md")):
        text = task.read_text().replace("@ACCEPT@", accept_key)
        text = text.replace("@CHECKS@", str(FIXTURE / "acceptance"))
        (target / task.name).write_text(text)
        paths.append(str(target / task.name))
    return paths


def agent_stats(run_dir: Path) -> list[dict]:
    r"""Seconds, turns and cost of every agent, from results.tsv and agent logs.

    A restart replaces agent.log, so only the requeued agent's cost is unknown.

    >>> with tempfile.TemporaryDirectory() as scratch:
    ...     run = Path(scratch)
    ...     results = "# requeued\tagent-2\tafter=base\n"
    ...     for agent in ("agent-1", "agent-2"):
    ...         results += f"{agent}\taccepted\t0\t3\t0\t0\t0\tcommit\n"
    ...         (run / agent).mkdir()
    ...         _ = (run / agent / "agent.log").write_text('{"total_cost_usd":0.5}\n')
    ...     _ = (run / "results.tsv").write_text(results)
    ...     [row["cost_usd"] for row in agent_stats(run)]
    [0.5, None]
    """
    rows = {}
    requeued = set()
    for line in (run_dir / "results.tsv").read_text().splitlines():
        cols = line.split("\t")
        if len(cols) >= 2 and cols[0] == "# requeued":
            requeued.add(cols[1])
        elif len(cols) >= 8 and cols[0].startswith("agent-"):
            rows[cols[0]] = {"agent": cols[0], "outcome": cols[1], "agent_s": float(cols[3])}
    for agent, row in rows.items():
        turns, cost = 0, None
        usage: Counter[str] = Counter()
        log = run_dir / agent / "agent.log"
        if log.exists():
            for line in log.read_text(errors="replace").splitlines():
                line = line.strip()
                if not line.startswith("{"):
                    continue
                try:
                    data = json.loads(line)
                except json.JSONDecodeError:
                    continue
                turns += int(data.get("num_turns") or 0)
                if data.get("total_cost_usd") is not None:
                    cost = (cost or 0.0) + float(data["total_cost_usd"])
                if data.get("type") == "turn.completed":
                    turns += 1
                    usage.update({key: value for key, value in (data.get("usage") or {}).items()
                                  if key.endswith("_tokens") and isinstance(value, int)})
                if "mock_feedback" in data:
                    row["mock_feedback"] = data["mock_feedback"]
        row["turns"] = turns
        row["cost_usd"] = None if cost is None or agent in requeued else round(cost, 4)
        if usage:
            row["token_usage"] = dict(usage)
        attempts = run_dir / agent / "land-attempts.log"
        row["land_attempts"] = len(attempts.read_text().splitlines()) if attempts.exists() else 0
    return [rows[key] for key in sorted(rows)]


def run_arm(work: Path, label: str, tasks: list[str], flags: list[str],
            gate: str = GATE, fixture: Path = FIXTURE, base_flags: list[str] | None = None,
            swarm: Path = SWARM, runner: tuple[str, ...] = (str(RUNNER),)) -> dict:
    repo = fresh_repo(work, label, fixture)
    run_dir = work / f"run-{label}"
    started = time.monotonic()
    proc = subprocess.run(
        [str(swarm), "run", str(repo), f"bench/{label}", str(run_dir), gate,
         *(BASE_FLAGS if base_flags is None else base_flags), *flags, *tasks,
         "--", *runner],
        capture_output=True, text=True,
    )
    wall = time.monotonic() - started
    if not (run_dir / "summary.json").exists():
        sys.stderr.write(proc.stdout[-3000:] + proc.stderr[-3000:])
        raise SystemExit(f"{label}: no summary (exit {proc.returncode})")
    summary = json.loads((run_dir / "summary.json").read_text())
    agents = agent_stats(run_dir)
    costs = [agent["cost_usd"] for agent in agents]
    tokens: Counter[str] = Counter()
    for agent in agents:
        tokens.update(agent.get("token_usage", {}))
    notes = run_dir / "notes.tsv"
    return {
        "label": label, "flags": flags, "wall_s": round(wall, 1), "exit": proc.returncode,
        "repo": str(repo), "run_dir": str(run_dir), "tip": git(repo, "rev-parse", f"bench/{label}"),
        "summary": summary, "agents": agents,
        "notes": notes.read_text().splitlines() if notes.exists() else [],
        "median_agent_s": statistics.median(a["agent_s"] for a in agents) if agents else None,
        "median_turns": statistics.median(a["turns"] for a in agents) if agents else None,
        "total_cost_usd": round(sum(costs), 4) if costs and all(cost is not None for cost in costs) else None,
        "token_usage": dict(tokens) if tokens else None,
    }


def export_tip(arm: dict, target: Path) -> None:
    archive = subprocess.run(["git", "-C", arm["repo"], "archive", arm["tip"]],
                             check=True, capture_output=True)
    subprocess.run(["tar", "-x", "-C", target], input=archive.stdout, check=True)


def on_tip(arm: dict, command: str) -> subprocess.CompletedProcess:
    """Run a shell command in a clean export of the arm's final branch."""
    with tempfile.TemporaryDirectory() as scratch:
        export_tip(arm, Path(scratch))
        return subprocess.run(
            ["sh", "-c", f"python3 tools/gen_tables.py >/dev/null && {command}"],
            cwd=scratch, capture_output=True, text=True,
        )


def suite_passes(arm: dict) -> bool:
    return on_tip(arm, "python3 -m unittest discover -s tests -t .").returncode == 0


def experiment_trap(work: Path) -> dict:
    """Every agent hits the same setup trap. Do notes spare later agents?"""
    memory = work / "memory"
    arms = []
    arms.append(run_arm(work, "control", prepare_tasks(work, "control", "tasks-trap"),
                        ["--jobs", "2"]))
    for label in ("notes-cold", "notes-warm"):
        arms.append(run_arm(work, label, prepare_tasks(work, label, "tasks-trap"),
                            ["--jobs", "2", "--notes", "--memory-dir", str(memory)]))
    for arm in arms:
        arm["suite_passes"] = suite_passes(arm)
    return {"experiment": "trap", "arms": arms}


def experiment_accept(work: Path) -> dict:
    """Tasks whose acceptance check covers edge cases the text only hints at."""
    arms = [
        run_arm(work, "off", prepare_tasks(work, "off", "tasks-accept", "expect"), []),
        run_arm(work, "on", prepare_tasks(work, "on", "tasks-accept", "accept"),
                ["--check", "python3 -m compileall -q ledgerkit tests"]),
    ]
    for arm in arms:
        correct = {}
        for check in sorted((FIXTURE / "acceptance").glob("check_*.py")):
            name = check.stem.removeprefix("check_")
            if name == "dag":
                continue
            correct[name] = on_tip(arm, f"PYTHONPATH=. python3 {check}").returncode == 0
        arm["correct"] = correct
        arm["correct_count"] = sum(correct.values())
        arm["suite_passes"] = suite_passes(arm)
    return {"experiment": "accept", "arms": arms}


def experiment_dag(work: Path) -> dict:
    """Two tasks each need a module another task is writing, undeclared."""
    arms = [
        run_arm(work, "off", prepare_tasks(work, "off", "tasks-dag"), []),
        run_arm(work, "on", prepare_tasks(work, "on", "tasks-dag"), ["--max-spawn", "2"]),
    ]
    for arm in arms:
        out = on_tip(arm, f"PYTHONPATH=. python3 {FIXTURE / 'acceptance' / 'check_dag.py'}")
        try:
            arm["correct"] = json.loads(out.stdout.strip().splitlines()[-1])
        except (IndexError, json.JSONDecodeError):
            arm["correct"] = {}
        arm["correct_count"] = sum(arm["correct"].values())
        arm["suite_passes"] = suite_passes(arm)
    return {"experiment": "dag", "arms": arms}


SLOW_GATE_S = 20


def experiment_preflight(work: Path) -> dict:
    """The acceptance tasks under gate trains with the gate slowed to 20 s,
    without and with the acceptance check run before the gate. Two runs per
    arm, alternating, because how often an agent misses its check varies."""
    gate = f"sleep {SLOW_GATE_S}; {GATE}"
    arms = []
    for rep in (1, 2):
        for name, flags in (("off", ["--train", "--no-accept-preflight"]), ("on", ["--train"])):
            label = f"{name}-{rep}"
            arms.append(run_arm(work, label, prepare_tasks(work, label, "tasks-accept", "accept"),
                                flags, gate=gate))
    for arm in arms:
        correct = {}
        for check in sorted((FIXTURE / "acceptance").glob("check_*.py")):
            name = check.stem.removeprefix("check_")
            if name != "dag":
                correct[name] = on_tip(arm, f"PYTHONPATH=. python3 {check}").returncode == 0
        arm["correct"] = correct
        arm["correct_count"] = sum(correct.values())
        arm["suite_passes"] = suite_passes(arm)
    return {"experiment": "preflight", "gate_sleep_s": SLOW_GATE_S, "arms": arms}


SCALE = HERE / "fixture-scale"
SCALE_GATE = "python3 -B -m unittest discover -s tests -t ."
SCALE_FLAGS = ["--land", "--union=append-only", "--timeout", "900", "--test-timeout", "120",
               "--max-cost-usd", "3", "--train"]
SCALE_TASKS = tuple(f"{n:02d}" for n in range(1, 13))
SCALE_CASES = ("base", *SCALE_TASKS, "combined")
SCALE_FEEDBACK = SCALE / "feedback" / "check_feedback.py"
SCALE_SCORER = SCALE / "scoring" / "score_scale.py"


def scale_tasks(work: Path) -> list[str]:
    """Both arms receive the same runnable worker feedback command."""
    feedback = work / SCALE_FEEDBACK.name
    shutil.copyfile(SCALE_FEEDBACK, feedback)
    target = work / "tasks"
    target.mkdir()
    tasks = sorted((SCALE / "tasks").glob("*.md"))
    if tuple(task.stem.split("-", 1)[0] for task in tasks) != SCALE_TASKS:
        raise ValueError("scale task filenames must start with 01- through 12-")
    paths = []
    for case, task in zip(SCALE_TASKS, tasks, strict=True):
        # Invoke python3 directly so the raw command matches haiku.sh's `Bash(python3 *)`.
        command = shlex.join(["python3", "-I", "-B", str(feedback), f"Feedback.test_{case}"])
        front = f"---\nname: {task.stem}\naccept: {command}\n---\n"
        (target / task.name).write_text(front + task.read_text())
        paths.append(str(target / task.name))
    return paths


def scale_score(arm: dict, scorer: Path = SCALE_SCORER) -> dict:
    """Score the exported final branch against the fixed private case manifest."""
    outcomes = {}
    with tempfile.TemporaryDirectory() as scratch:
        export_tip(arm, Path(scratch))
        try:
            suite_passed = subprocess.run(["sh", "-c", SCALE_GATE], cwd=scratch, timeout=120,
                                          capture_output=True).returncode == 0
        except subprocess.TimeoutExpired:
            suite_passed = False
    for case in SCALE_CASES:
        with tempfile.TemporaryDirectory() as scratch:
            export_tip(arm, Path(scratch))
            try:
                result = subprocess.run([sys.executable, "-I", "-B", str(scorer), case], cwd=scratch,
                                        capture_output=True, text=True, timeout=30,
                                        env={"PATH": os.defpath})
            except subprocess.TimeoutExpired:
                outcomes[case] = {"status": "missing", "detail": "scorer timed out"}
                continue
            status = "missing"
            try:
                record = json.loads(result.stdout.splitlines()[-1])
                if (result.returncode == 0 and isinstance(record, dict) and record.get("case") == case
                        and record.get("status") in ("passed", "failed", "missing")):
                    status = record["status"]
            except (IndexError, json.JSONDecodeError):
                pass
            outcomes[case] = {"status": status, "exit": result.returncode}
            if status != "passed":
                outcomes[case]["detail"] = result.stderr.strip() or "case unavailable"
    correct = {case: result["status"] == "passed" for case, result in outcomes.items()}
    return {
        "correct": correct,
        "correct_count": sum(correct.values()),
        "correct_total": len(SCALE_CASES),
        "score_failed": sum(result["status"] == "failed" for result in outcomes.values()),
        "score_missing": sum(result["status"] == "missing" for result in outcomes.values()),
        "score_cases": outcomes,
        "suite_passes": suite_passed,
    }


def sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def experiment_scale(work: Path, *, reps: int = 2, gate_sleep: int = SLOW_GATE_S,
                     swarm: Path = SWARM, offline: bool = False, codex: bool = False) -> dict:
    """Compare early acceptance against gate-only acceptance on 12 tasks."""
    gate = f"sleep {gate_sleep} && {SCALE_GATE}"
    if offline:
        runner = (str(SCALE / "mock_runner.sh"), "--verify-feedback")
        runner_info = {"mock_source_sha256": sha256(SCALE / "mock_runner.py")}
    elif codex:
        runner = (sys.executable, "-B", str(SCALE / "codex_runner.py"))
        runner_info = json.loads(subprocess.check_output([*runner, "--describe"], text=True))
        runner_info["runner_source_sha256"] = sha256(SCALE / "codex_runner.py")
    else:
        runner = (str(RUNNER),)
        runner_info = {"model": os.environ.get("SWARM_MODEL", "haiku"),
                       "effort": os.environ.get("SWARM_EFFORT", "medium")}
    tasks = scale_tasks(work)
    plan = (("off", ["--no-accept-preflight"]), ("on", []))
    # Keep scripted smoke runs deterministic by applying one fixture task at a time.
    base_flags = [*SCALE_FLAGS, "--jobs", "1" if offline else "6"]
    setup = {
        "protocol": "scale-preflight-v2",
        "mode": "offline" if offline else "codex-chatgpt" if codex else "live",
        "repetitions_per_arm": reps,
        "gate": gate,
        "base_flags": base_flags,
        "swarm": {"path": str(swarm), "sha256": sha256(swarm)},
        "runner": {"command": runner, "sha256": sha256(Path(runner[0])), **runner_info},
        "feedback_sha256": sha256(work / SCALE_FEEDBACK.name),
        "scorer_sha256": sha256(SCALE_SCORER),
        "score_manifest": SCALE_CASES,
        "task_sha256": {Path(task).name: sha256(SCALE / "tasks" / Path(task).name) for task in tasks},
    }
    arms = []
    for rep in range(1, reps + 1):
        for name, flags in (plan if rep % 2 else reversed(plan)):
            label = f"{name}-{rep}"
            arm = run_arm(work, label, tasks, flags, gate=gate, fixture=SCALE,
                          base_flags=base_flags, swarm=swarm, runner=runner)
            arm["base_tree"] = git(Path(arm["repo"]), "rev-parse", "main^{tree}")
            arms.append(arm)
            (work / "partial.json").write_text(json.dumps({"setup": setup, "arms": arms}, indent=2) + "\n")
            if codex and not arm["token_usage"]:
                raise SystemExit(f"{label}: Codex reported no usage; inspect {arm['run_dir']}")
    for arm in arms:
        arm.update(scale_score(arm))
    return {"experiment": "scale", "gate_sleep_s": gate_sleep, "setup": setup, "arms": arms}


DEFAULT_MODELS = ("claude:haiku@medium", "codex:gpt-6-luna@medium")
MODEL_PROVIDERS = ("claude", "codex")


def parse_model_spec(spec: str, *, codex_bin: str | None = None) -> dict:
    """`<provider>:<model>[@<effort>]`, where provider is claude or codex."""
    provider, sep, rest = spec.partition(":")
    model, _, effort = rest.partition("@")
    plain = lambda value: bool(value) and all(ch.isalnum() or ch in "._-" for ch in value)
    if not sep or provider not in MODEL_PROVIDERS or not plain(model) or (effort and not plain(effort)):
        raise ValueError(f"model spec {spec!r} is not <claude|codex>:<model>[@<effort>]")
    effort = effort or "medium"
    if provider == "claude":
        runner = ("env", f"SWARM_MODEL={model}", f"SWARM_EFFORT={effort}", str(RUNNER))
        source = RUNNER
    else:
        env_args = [f"SCALE_CODEX_BIN={codex_bin}"] if codex_bin else []
        runner = ("env", *env_args, f"SCALE_CODEX_MODEL={model}", f"SCALE_CODEX_EFFORT={effort}",
                  sys.executable, "-B", str(SCALE / "codex_runner.py"))
        source = SCALE / "codex_runner.py"
    label = "".join(ch if ch.isalnum() else "-" for ch in model).strip("-")
    slug = f"{label}-{effort}"
    return {"spec": spec, "provider": provider, "model": model, "effort": effort,
            "label": label, "slug": slug, "runner": runner, "runner_source": source}


def experiment_models(work: Path, *, models: tuple[str, ...] = DEFAULT_MODELS, reps: int = 1,
                      gate_sleep: int = 0, swarm: Path = SWARM,
                      codex_bin: str | None = None) -> dict:
    """Run the 12 scale tasks once per worker model, with everything else equal."""
    specs = [parse_model_spec(spec, codex_bin=codex_bin) for spec in models]
    if len({spec["slug"] for spec in specs}) != len(specs):
        raise SystemExit("two model specs share a slug; name each model@effort once")
    gate = f"sleep {gate_sleep} && {SCALE_GATE}" if gate_sleep else SCALE_GATE
    tasks = scale_tasks(work)
    base_flags = [*SCALE_FLAGS, "--jobs", "6"]
    setup = {
        "protocol": "scale-models-v1",
        "repetitions_per_arm": reps,
        "gate": gate,
        "base_flags": base_flags,
        "swarm": {"path": str(swarm), "sha256": sha256(swarm)},
        "models": [{"spec": spec["spec"], "provider": spec["provider"], "model": spec["model"],
                    "effort": spec["effort"], "command": spec["runner"],
                    "runner_source_sha256": sha256(spec["runner_source"])} for spec in specs],
        "feedback_sha256": sha256(work / SCALE_FEEDBACK.name),
        "scorer_sha256": sha256(SCALE_SCORER),
        "score_manifest": SCALE_CASES,
        "task_sha256": {Path(task).name: sha256(SCALE / "tasks" / Path(task).name) for task in tasks},
    }
    arms = []
    for rep in range(1, reps + 1):
        # Reverse the order each repetition so no model always runs first.
        for spec in (specs if rep % 2 else list(reversed(specs))):
            label = f"{spec['slug']}-{rep}"
            arm = run_arm(work, label, tasks, [], gate=gate, fixture=SCALE,
                          base_flags=base_flags, swarm=swarm, runner=spec["runner"])
            arm.update({"provider": spec["provider"], "model": spec["model"], "effort": spec["effort"]})
            arm["base_tree"] = git(Path(arm["repo"]), "rev-parse", "main^{tree}")
            arms.append(arm)
            (work / "partial.json").write_text(json.dumps({"setup": setup, "arms": arms}, indent=2) + "\n")
    for arm in arms:
        arm.update(scale_score(arm))
    return {"experiment": "models", "gate_sleep_s": gate_sleep, "setup": setup, "arms": arms}


EXPERIMENTS = {"trap": experiment_trap, "accept": experiment_accept, "dag": experiment_dag,
               "preflight": experiment_preflight, "scale": experiment_scale,
               "models": experiment_models}


def _build_parser(experiment: str | None = None) -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("experiment", choices=EXPERIMENTS)
    parser.add_argument("work", type=Path)
    parser.add_argument("results", type=Path)
    parser.add_argument("--reps", type=int, help="scale repetitions per arm (default 2; models: 1)")
    parser.add_argument("--models", nargs="+", metavar="SPEC",
                        help="models experiment: <claude|codex>:<model>[@<effort>] per arm "
                             f"(default {' '.join(DEFAULT_MODELS)})")
    parser.add_argument("--gate-sleep", type=int, help="scale gate delay in seconds (default 20, offline 0)")
    parser.add_argument("--swarm-bin", type=Path, help="scale swarm executable (default target/release/swarm)")
    runner = parser.add_mutually_exclusive_group()
    runner.add_argument("--offline", action="store_true", help="use scripted scale workers instead of Claude Code")
    if experiment == "models":
        runner.add_argument("--codex", metavar="PATH", help="codex executable path for models")
    elif experiment == "scale":
        runner.add_argument("--codex", action="store_true",
                            help="use ChatGPT-authenticated GPT-6.2 Sol high for scale")
    else:
        runner.add_argument("--codex", nargs="?", const=True, default=None,
                            help="for scale: use ChatGPT-authenticated GPT-6.2 Sol high; "
                                 "for models: path to codex executable")
    return parser


def main(argv: list[str] | None = None) -> None:
    raw_argv = list(sys.argv[1:] if argv is None else argv)
    experiment = next((arg for arg in raw_argv if arg in EXPERIMENTS), None)
    parser = _build_parser(experiment)
    args = parser.parse_args(raw_argv)
    name, work, results = args.experiment, args.work.resolve(), args.results.resolve()
    if name not in ("scale", "models") and (args.reps is not None or args.gate_sleep is not None
                                            or args.swarm_bin):
        parser.error("--reps, --gate-sleep and --swarm-bin are scale and models options")
    if name != "scale" and args.offline:
        parser.error("--offline is a scale option")
    if name not in ("scale", "models") and args.codex:
        parser.error("--codex is a scale or models option")
    if name != "models" and args.models:
        parser.error("--models is a models option")
    if args.models:
        try:
            for spec in args.models:
                parse_model_spec(spec)
        except ValueError as error:
            parser.error(str(error))
    if args.reps is not None and args.reps < 1:
        parser.error("--reps must be positive")
    if args.gate_sleep is not None and args.gate_sleep < 0:
        parser.error("--gate-sleep must be nonnegative")
    if name == "trap":
        require_030(SWARM, "trap comparison using --notes")
    target = results / f"{name}.json"
    if target.exists():
        raise SystemExit(f"results file already exists: {target}")
    work = work / name
    if work.exists():
        raise SystemExit(f"work directory already exists: {work}")
    work.mkdir(parents=True)
    results.mkdir(parents=True, exist_ok=True)
    if name == "scale":
        gate_sleep = args.gate_sleep if args.gate_sleep is not None else (0 if args.offline else SLOW_GATE_S)
        report = experiment_scale(work, reps=args.reps or 2, gate_sleep=gate_sleep,
                                  swarm=(args.swarm_bin or SWARM).resolve(), offline=args.offline,
                                  codex=bool(args.codex))
    elif name == "models":
        report = experiment_models(work, models=tuple(args.models or DEFAULT_MODELS), reps=args.reps or 1,
                                   gate_sleep=args.gate_sleep or 0, swarm=(args.swarm_bin or SWARM).resolve(),
                                   codex_bin=args.codex)
    else:
        report = EXPERIMENTS[name](work)
    target.write_text(json.dumps(report, indent=2) + "\n")
    print(f"\n{name}:")
    for arm in report["arms"]:
        s = arm["summary"]
        extra = ""
        if "correct" in arm:
            extra = f" correct={arm['correct_count']}/{arm.get('correct_total', len(arm['correct']))}"
        if "score_missing" in arm:
            extra += f" failed={arm['score_failed']} missing={arm['score_missing']}"
        agent_s = "-" if arm["median_agent_s"] is None else f"{arm['median_agent_s']:.0f}"
        turns = "-" if arm["median_turns"] is None else f"{arm['median_turns']:.0f}"
        cost = "unknown" if arm["total_cost_usd"] is None else f"${arm['total_cost_usd']:.3f}"
        print(
            f"  {arm['label']:<14} landed={s['landed']} rejected={s['rejected']} wall={arm['wall_s']}s "
            f"agent_s(med)={agent_s} turns(med)={turns} "
            f"cost={cost} land_calls={s['land_calls']} gates={s['gates']} "
            f"notes={s['notes']} check_rej={s['check_land_rejections']} accept_fail={s['accept_failures']} "
            f"accept_pre_rej={s['accept_land_rejections']} requeued={s['requeued']} spawned={s['spawned']} suite={'ok' if arm['suite_passes'] else 'RED'}{extra}"
        )
    if args.offline:
        for arm in report["arms"]:
            command = "raw" if "--no-accept-preflight" in arm["flags"] else "wrapper"
            used = sum(agent.get("mock_feedback") == command for agent in arm["agents"])
            if (used != len(SCALE_TASKS) or arm["summary"]["landed"] != len(SCALE_TASKS)
                    or not arm["suite_passes"] or arm["correct_count"] != len(SCALE_CASES)):
                raise SystemExit(f"{arm['label']}: offline smoke failed; see {target}")


if __name__ == "__main__":
    main()
