"""Live head-to-head: test-enabled Solo Codex vs Swarmspace (salvage + parallel mapped repair)."""
import hashlib
import json
import os
from pathlib import Path
import shlex
import shutil
import subprocess
import sys
import time

HERE = Path(__file__).resolve().parent
REPO_ROOT = HERE.parents[3]
BACKLOG = HERE.parent / "backlog"
sys.path.insert(0, str(BACKLOG))
sys.path.insert(0, str(REPO_ROOT / "bench" / "model_matrix"))

import project
from run import (
    WRAPPER,
    check_frozen_plan,
    checkout,
    combine_usage,
    digest,
    ensure_private_folder,
    freeze_trial,
    measure_events,
    run_process,
    save_json,
    snapshot_harness,
    trial_usage,
)

LIMIT_S = 360
LIMIT_UNITS = 4_000_000
JOBS = 5
MODEL_SPEC = "codex:gpt-6-luna@medium"
IDS = list(range(1, 21))


def build_public_helpers(root: Path, public_tests: Path, python: Path) -> tuple[Path, Path]:
    """Create read-only public-check.sh and public-gate.sh accessible inside agent sessions."""
    # Build public-gate.sh (accepts optional test file basenames, e.g. test_listutils.py)
    original = public_tests.resolve()
    exclude = []
    visible = set()
    for i in IDS:
        for node in project.PROFILE["tasks"][i - 1]["cases"]:
            mod = node.split("::")[0]
            if (original / mod).is_file():
                visible.add(mod)
            exclude.append("--deselect=" + node)
    gate_helper = root / "public-gate.sh"
    with gate_helper.open("w") as out:
        print("#!/bin/sh", file=out)
        print("set -eu", file=out)
        print('export PYTHONPATH="$PWD" PYTEST_DISABLE_PLUGIN_AUTOLOAD=1', file=out)
        base_cmd = [
            str(python), "-B", "-m", "pytest", "-p", "no:cacheprovider",
            "--import-mode=importlib", "-q", f"--rootdir={original}",
        ] + exclude
        print('if [ "$#" -gt 0 ]; then', file=out)
        print('  targets=""', file=out)
        print('  for arg in "$@"; do', file=out)
        print(f'    case "$arg" in', file=out)
        print(f'      /*) targets="$targets $arg" ;;', file=out)
        print(f'      tests/*) targets="$targets {original}/$arg" ;;', file=out)
        print(f'      *) targets="$targets {original}/tests/$arg" ;;', file=out)
        print('    esac', file=out)
        print('  done', file=out)
        print(f'  exec {shlex.join(base_cmd)} $targets', file=out)
        print('fi', file=out)
        all_mods = [str(original / name) for name in sorted(visible)]
        print(f'exec {shlex.join(base_cmd + all_mods)}', file=out)
    gate_helper.chmod(0o755)

    # Build public-check.sh (accepts optional B01..B20 args; defaults to all 20)
    probes_dir = root / "public-probes"
    probes_dir.mkdir(exist_ok=True)
    for i in IDS:
        k = project.key(i)
        p = probes_dir / f"{k}.py"
        p.write_text(project.PUBLIC[i][1] + "\n")
    check_helper = root / "public-check.sh"
    with check_helper.open("w") as out:
        print("#!/bin/sh", file=out)
        print("set -u", file=out)
        print('export PYTHONPATH="$PWD"', file=out)
        print('if [ "$#" -eq 0 ]; then', file=out)
        print("  set -- " + " ".join(project.key(i) for i in IDS), file=out)
        print("fi", file=out)
        print("failed=0", file=out)
        print('for id in "$@"; do', file=out)
        print(f'  script="{probes_dir}/$id.py"', file=out)
        print('  if [ ! -f "$script" ]; then echo "UNKNOWN $id"; failed=1; continue; fi', file=out)
        print(f'  if out=$({shlex.quote(str(python))} -B "$script" 2>&1); then', file=out)
        print('    echo "PASS $id"', file=out)
        print('  else', file=out)
        print('    echo "FAIL $id"', file=out)
        print('    printf "%s\\n" "$out" | tail -n 12', file=out)
        print('    failed=1', file=out)
        print('  fi', file=out)
        print('done', file=out)
        print('exit "$failed"', file=out)
    check_helper.chmod(0o755)
    return gate_helper, check_helper


def build_suite_reporter(root: Path, python: Path, wrapper: Path, probes_dir: Path) -> str:
    """Trusted JSONL suite reporter emitting bounded failure details on stdout."""
    reporter = root / "report.py"
    reporter.write_text(f"""import json, subprocess, sys
PYTHON = {str(python)!r}
WRAPPER = {str(wrapper)!r}
PROBES = {str(probes_dir)!r}
IDS = {[project.key(i) for i in IDS]!r}
failed = 0
for cid in IDS:
    cmd = ["sh", WRAPPER, PYTHON, "-B", f"{{PROBES}}/{{cid}}.py"]
    env = dict(__import__("os").environ, PYTHONPATH=__import__("os").getcwd())
    p = subprocess.run(cmd, env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    if p.returncode == 0:
        print(json.dumps({{"id": cid, "outcome": "pass"}}), flush=True)
    elif p.returncode == 1:
        tail = (p.stdout or "").strip()[-1200:]
        sys.stderr.write(f"=== {{cid}} ===\\n{{tail}}\\n")
        row = {{"id": cid, "outcome": "fail"}}
        if tail:
            row["detail"] = tail
        print(json.dumps(row), flush=True)
        failed = 1
    else:
        sys.stderr.write(f"=== {{cid}} error rc={{p.returncode}} ===\\n{{p.stdout}}\\n")
        sys.exit(2)
sys.exit(failed)
""")
    return shlex.join([str(python), "-B", str(reporter)])


def worker_main(root_arg: str) -> None:
    """Metered live Codex worker with test execution enabled for BOTH solo and team arms."""
    root = Path(root_arg)
    cfg = json.loads((root / "config.json").read_text())
    message = sys.stdin.read()
    previous = [json.loads(p.read_text()) for p in sorted((root / "calls").glob("*/meter.json"))]
    total = combine_usage(previous)
    if not total["known"] or total["units"] >= LIMIT_UNITS:
        sys.exit("Usage limit exceeded")

    if cfg["arm"] == "solo":
        role = "solo" if not previous else "solo_repair"
    elif "Correct the failed" in message:
        role = "repair"
    else:
        role = "worker"

    files = list(cfg["files"])
    if role in ("worker", "repair") and os.environ.get("SWARM_WORK_PATHS"):
        files = json.loads(os.environ["SWARM_WORK_PATHS"])
        if not files or not set(files).issubset(cfg["files"]):
            sys.exit("Invalid worker scope")

    call = root / "calls" / f"{time.time_ns()}-{os.getpid()}"
    call.mkdir(parents=True, exist_ok=True)
    (call / "started").write_text(role)

    gate_helper = cfg["gate_helper"]
    check_helper = cfg["check_helper"]
    if role in ("solo", "solo_repair"):
        prompt = (
            "Work only in this private checkout. No network, delegation, git operations, or external resources.\n"
            "You have full write access to the 15 assigned Boltons files in this checkout.\n"
            "Work methodically file by file (edit a few files at a time rather than trying one giant shell command).\n"
            "You CAN and SHOULD run tests and public checks directly inside this checkout:\n"
            f"- Run `sh {check_helper} [B01 B02 ...]` to verify public examples (omit args to run all 20).\n"
            f"- Run `sh {gate_helper} [test_foo.py]` to run existing unit tests (omit args to run all).\n"
            "Implement ALL remaining issues cleanly, verify them with both scripts, and preserve existing tests. "
            "Do not touch files outside the 15 assigned files. Final answer DONE when complete.\n\n"
            + message
        )
    else:
        prompt = (
            "Work only in this private checkout. No network, delegation, git operations, or external resources.\n"
            "You have write access to your assigned files in this checkout.\n"
            "You CAN and SHOULD run tests and public checks directly inside this checkout:\n"
            f"- Run `sh {check_helper} <your assigned issue IDs>` to verify your assigned public examples.\n"
            f"- Run `sh {gate_helper} [test_foo.py]` to run existing unit tests for your modules.\n"
            "Implement ONLY your assigned requirements, verify them before exiting, and do not touch files outside your assigned scope. "
            "Finish by exiting; no git commands or landing files needed.\n\n"
            + message
        )

    wd = Path.cwd().resolve()
    fs = {
        ":minimal": "read",
        "/opt/homebrew": "read",
        "/private/tmp": "deny",
        str(wd): "write",
        str(wd / ".git"): "deny",
        str(wd / ".swarm"): "deny",
    }
    for ro in cfg["read_paths"]:
        fs[ro] = "read"
    rules = ",".join(json.dumps(k) + "=" + json.dumps(v) for k, v in fs.items())
    args = [
        cfg["codex_cli"], "-a", "never", "exec",
        "--ignore-user-config", "--ignore-rules", "--ephemeral", "--json",
        "--disable", "multi_agent", "--disable", "multi_agent_v2",
        "-m", "gpt-6-luna",
        "-c", 'model_reasoning_effort="medium"',
        "-c", 'web_search="disabled"',
        "-c", 'shell_environment_policy.inherit="core"',
        "-c", "allow_login_shell=false",
        "-c", 'default_permissions="matched"',
        "-c", "permissions.matched.filesystem={" + rules + "}",
        "-o", str(call / "last"),
        "-",
    ]
    with (call / "events").open("wb") as out, (call / "stderr").open("wb") as err:
        proc = subprocess.run(args, input=prompt.encode(), stdout=out, stderr=err)
    events = []
    for line in (call / "events").read_bytes().splitlines():
        try:
            ev = json.loads(line)
        except ValueError:
            events.append(None)
            continue
        if ev.get("type") in ("turn.started", "turn.completed", "turn.failed", "error"):
            events.append(ev)
    measured = measure_events(events)
    output_text = (call / "last").read_text() if (call / "last").is_file() else ""
    meter = {
        "role": role,
        "files": files,
        "returncode": proc.returncode,
        "model": "gpt-6-luna",
        "effort": "medium",
        **measured,
    }
    save_json(call / "meter.json", meter)
    if proc.returncode != 0:
        sys.exit(proc.returncode)
    sys.stdout.write(output_text)


def run_trial(folder: Path, source: Path, controls: Path, public_tests: Path,
              python: Path, uv_python_root: Path, binary: Path, wrapper: Path,
              rep: int, arm: str, records: dict) -> dict:
    root = folder / f"L-{rep}-{arm}"
    root.mkdir()
    checkout(source, root / "repo", project.BASE)
    (root / "home").mkdir()
    (root / "calls").mkdir()
    env = dict(os.environ, SWARM_HOME=str(root / "home"))

    gate_helper, check_helper = build_public_helpers(root, public_tests, python)
    # Full grading scripts use controls (which contains both original and private grader)
    grade_scripts = project.checks(controls, python, IDS)

    files, specs, visible, mapped_checks = [], [], [], []
    for i in IDS:
        k = project.key(i)
        paths = records[k]["paths"]
        files.extend(p for p in paths if p not in files)
        brief, snippet = project.PUBLIC[i]
        specs.append(f"{k} ({', '.join(paths)}) {brief}")
        visible.append(f"{k}\n{snippet}")
        mapped_checks.append({
            "name": k,
            "paths": paths,
            "example": f"{brief}\n{snippet}",
            "preserve": False,
            "feedback": True,
        })

    solo_objective = (
        "Resolve this 20-issue Boltons maintenance backlog.\n"
        + "\n".join(specs)
        + "\n\nPublic examples:\n"
        + "\n\n".join(visible)
    )
    team_objective = "Resolve this 20-issue Boltons maintenance backlog."

    suite_cmd = build_suite_reporter(root, python, wrapper, root / "public-probes")
    policy = {
        "repository": str(root / "repo"),
        "work_paths": files,
        "repair_paths": files,
        "suite": suite_cmd,
        "checks": mapped_checks,
        "timeout_s": LIMIT_S,
    }
    save_json(root / "policy.json", policy)

    read_paths = [
        str(public_tests.resolve()),
        str(python.parent.parent.resolve()),
        str(uv_python_root.resolve()),
        str((root / "public-probes").resolve()),
        str(gate_helper.resolve()),
        str(check_helper.resolve()),
    ]
    cfg = {
        "codex_cli": os.environ["CODEX_APP_RUNTIME_CLI_PATH"],
        "arm": arm,
        "files": files,
        "gate_helper": str(gate_helper),
        "check_helper": str(check_helper),
        "read_paths": read_paths,
    }
    save_json(root / "config.json", cfg)

    # Gate command for swarm queue (wrapped via gate-sandbox.sh)
    gate_cmd = shlex.join(["sh", str(wrapper), "sh", str(gate_helper)])
    worker_cmd = [str(python), "-B", str(Path(__file__).resolve()), "--_worker", str(root)]

    print(time.strftime("%H:%M:%S"), f"L-{rep}-{arm} start", flush=True)
    start = time.monotonic()
    deadline = start + LIMIT_S
    if arm == "team":
        args = [
            str(binary), "goal", team_objective, ".", "--execute", "--json",
            "--policy", str(root / "policy.json"),
            "--test", gate_cmd,
            "--jobs", str(JOBS),
            "--", *worker_cmd,
        ]
        rc = run_process(root, args, "goal", deadline, env=env)
        out = (root / "goal.out").read_text() if (root / "goal.out").is_file() else ""
        reported = bool(out.strip()) and json.loads(out).get("goal_verdict") == "verified"
    else:
        rc = run_process(root, worker_cmd, "solo", deadline, solo_objective, env=env)
        # Check public examples; if any fail and time remains, give solo one repair pass
        # matching Swarmspace's 1 automatic repair wave.
        chk = subprocess.run(
            ["sh", str(check_helper)],
            cwd=root / "repo",
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
        )
        if chk.returncode != 0 and time.monotonic() + 15 < deadline:
            repair_prompt = (
                "Pass 1 left failing public checks. Your edits from pass 1 are in this checkout.\n"
                "Fix ALL remaining failing issues below without regressing passing ones:\n\n"
                + chk.stdout[-4000:]
                + "\n\nFull 20-issue specification for reference:\n"
                + solo_objective
            )
            rc = run_process(root, worker_cmd, "solo-repair", deadline, repair_prompt, env=env)
        last_out = root / ("solo-repair.out" if (root / "solo-repair.out").is_file() else "solo.out")
        out = last_out.read_text() if last_out.is_file() else ""
        reported = out.strip().startswith("DONE")

    goal_obj = project.run.Goal("coupled", "boltons", (tuple(files), ()), team_objective, "", grade_scripts)
    tip, scope, changed = freeze_trial(root, goal_obj, arm, project.BASE)
    seconds = round(time.monotonic() - start, 2)
    usage = trial_usage(root)

    # Inspect salvage & repair events for team arm
    salvages = 0
    repair_calls = sum(1 for u in usage["usage"] if u.get("role") in ("repair", "solo_repair"))
    if arm == "team":
        for res_tsv in (root / "home/goals").glob("*/*/results.tsv"):
            salvages += res_tsv.read_text().count("\tsalvaged\t")

    # Offline grading on a clean export using withheld private upstream regressions
    project.unpack(root / "repo", tip, root / "grade", "boltons")
    codes = {k: project.probe(root, root / "grade", grade_scripts, k, "final") for k in grade_scripts}
    assert set(codes.values()) <= {0, 1}, codes
    ok = (not codes["gate"]) and seconds <= LIMIT_S and usage["units"] <= LIMIT_UNITS
    public_passed = [project.key(i) for i in IDS if (not codes["gate"]) and not codes[project.key(i)]]
    solved = [project.key(i) for i in IDS if ok and not codes[project.key(i)] and not codes["private-" + project.key(i)]]

    result = {
        "group": "L",
        "rep": rep,
        "arm": arm,
        "tip": tip,
        "changed": changed,
        "seconds": seconds,
        "scope": scope,
        "runner_status": rc,
        "reported": reported,
        "gate_ok": not codes["gate"],
        "public_passed": public_passed,
        "solved": solved,
        "total": len(IDS),
        "codes": codes,
        "salvages": salvages,
        "repair_calls": repair_calls,
        "units": usage["units"],
        "input": usage["input"],
        "cached": usage["cached"],
        "output": usage["output"],
        "calls": usage["calls"],
    }
    save_json(root / "result.json", result)
    print(
        f"L-{rep}-{arm}: {seconds:.2f}s | pub={len(public_passed)}/20 | "
        f"graded={len(solved)}/20 | gate={not codes['gate']} | "
        f"calls={usage['calls']} (repair={repair_calls}, salvage={salvages}) | "
        f"units={usage['units']} | reported={reported}",
        flush=True,
    )
    return result


def main(argv: list[str]) -> None:
    if len(argv) >= 2 and argv[0] == "--_worker":
        worker_main(argv[1])
        return
    folder = ensure_private_folder(Path(argv[0]).resolve())
    source = Path(argv[1]).resolve()
    controls = Path(argv[2]).resolve()
    uv_cache = Path(argv[3]).resolve()
    binary = Path(argv[4]).resolve(strict=True)

    os.umask(0o077)
    folder.mkdir(mode=0o700, exist_ok=True)
    _, wrapper = snapshot_harness(folder)

    # Set up clean virtualenv + public-tests OUTSIDE /private/tmp so /private/tmp deny never conflicts
    venv_dir = folder / "env"
    if not venv_dir.exists():
        env = dict(os.environ, UV_CACHE_DIR=str(uv_cache))
        subprocess.run(["uv", "venv", "--offline", "--python", "3.12", str(venv_dir)], env=env, check=True)
        subprocess.run(["uv", "pip", "install", "--offline", "--python", str(venv_dir / "bin/python"), "pytest==8.4.2"], env=env, check=True)
    python = venv_dir.resolve() / "bin/python"
    uv_python_root = Path(os.path.realpath(python)).parents[2]
    public_tests = (folder / "public-tests").resolve()
    if not public_tests.exists():
        shutil.copytree(controls / "original", public_tests)

    # Qualify union gate on controls (reusing prior checked individual controls)
    prior = json.loads((controls / "controls.json").read_text())
    records = {project.key(i): prior[project.key(i)] for i in IDS}
    scripts = project.checks(controls, python, IDS)
    union_res = {}
    for grp in ("A", "B", "C"):
        for k, v in prior[grp].items():
            if k != "gate":
                union_res[k] = v
    union_res["gate"] = [project.probe(folder, controls / name, scripts, "gate", name) for name in ("base", "reference")]
    records["L"] = union_res
    assert union_res["gate"] == [0, 0], union_res["gate"]
    save_json(folder / "controls.json", records)

    order = [(1, "solo"), (1, "team"), (2, "team"), (2, "solo")]
    plan = {
        "base": project.BASE,
        "jobs": JOBS,
        "model": MODEL_SPEC,
        "order": order,
        "limit_s": LIMIT_S,
        "limit_units": LIMIT_UNITS,
        "hashes": {
            "compare.py": digest(Path(__file__)),
            "protocol.md": digest(HERE / "protocol.md"),
            "gate-sandbox.sh": digest(wrapper),
            "controls.json": digest(folder / "controls.json"),
            "swarm": digest(binary),
        },
    }
    check_frozen_plan(folder, plan)

    rows = []
    for rep, arm in order:
        rows.append(run_trial(folder, source, controls, public_tests, python, uv_python_root, binary, wrapper, rep, arm, records))
        save_json(folder / "results.json", rows)


if __name__ == "__main__":
    main(sys.argv[1:])
