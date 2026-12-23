"""Live, test-enabled Luna comparison using the archived Boltons protocol."""
import json
import os
from pathlib import Path
import shlex
import shutil
import subprocess
import sys
import tempfile
import time

if __package__:
    from .historical import require_030
else:
    from historical import require_030

ROOT = Path(__file__).resolve().parents[2]
PRIOR = ROOT / "bench/results/2026-12-16/real-codex-vs-swarm"
sys.path.insert(0, str(PRIOR))
import compare as old

project = old.project
run = project.run
IDS = old.IDS = [1, 2, 3, 5, 6, 18]
ARMS = ["solo", "plain-2", "plain-4", "collective-2", "collective-4",
        "experiment-4", "focused-4", "challenge-4", "replay-4", "retry-4", "confirm-4",
        "validated-4", "validation-4"]
MODEL = "gpt-6-luna"


def save(path, data):
    with tempfile.NamedTemporaryFile("w", dir=path.parent, delete=False) as tmp:
        json.dump(data, tmp, indent=2)
        tmp.write("\n")
    Path(tmp.name).replace(path)


def worker(root):
    cfg = json.loads((root / "config.json").read_text())
    message = sys.stdin.read()
    scout = message.startswith("Independent assessment")
    author = message.startswith("Independent experiment")
    validator = message.startswith("Independent validator.")
    role = "scout" if scout else "repair" if "Correct the failed" in message or "Final audit of the requirements" in message else "editor"
    if author:
        role = "experiment"
    if validator:
        role = "validator"
    # A diagnostic replay pays for one new correction, with the original
    # implementation and both reviewers' proposals held fixed.
    if cfg.get("replay") and role != "repair":
        if author:
            index = int(message.split()[2].rstrip("."))
            print(json.dumps(cfg["replay"]["authors"][index]))
        else:
            subprocess.run(["/usr/bin/patch", "-p1", "-f", "-s"], input=(root/"editor.diff").read_bytes(), check=True)
        return
    call = root / "calls" / f"{time.time_ns()}-{os.getpid()}"
    call.mkdir()
    (call / "started").write_text(role)
    wd = Path.cwd().resolve()
    fs = {":minimal": "read", "/opt/homebrew": "read", "/private/tmp": "deny",
          str(wd): "read" if scout or author or validator else "write", str(wd/".git"): "deny", str(wd/".swarm"): "deny"}
    if cfg.get("validation"):
        scratch = call/"scratch"
        scratch.mkdir(mode=0o700)
        fs[str(scratch)] = "write"
        fs[run.UV[0]] = "read"
        fs.update({p: "read" for p in cfg["read"][:3]})
        message += f"\nFor Python use TMPDIR={scratch} UV_CACHE_DIR={scratch} {run.UV[0]} run --offline --no-project --python {root.parent}/env/bin/python python -B -\n"
        if author:
            message += "\nSubmit a compact test for each requirement even if you think it passes. Use documented APIs. Prefer a precise omitted behavior over many speculative assertions.\n"
    if author or validator:
        fs.update({p: "read" for p in cfg["read"][:3]})
        if cfg.get("challenge"):
            scratch = call/"scratch"
            scratch.mkdir(mode=0o700)
            fs[str(scratch)] = "write"
            fs[run.UV[0]] = "read"
            message += f"""
Submit an executable regression test even if you believe the patch is correct.
Use a JSON array with one Python script under 1400 bytes. Omit comments. Exercise all parts of the request,
including behaviors the public example omits. Read the implementation first.
If local execution is unavailable still return your best test for external replay.
You may use TMPDIR={scratch} UV_CACHE_DIR={scratch} {run.UV[0]} run --offline --no-project --python {root.parent}/env/bin/python python -B - for Python.
"""
        elif not cfg.get("validation"):
            message += f"\nUse uv run --no-cache --offline --no-project --python {root.parent}/env/bin/python python -B - for Python.\n"
    elif not scout:
        fs.update({p: "read" for p in cfg["read"]})
        example = cfg.get("focus") or "B01 B02 (substitute your assigned IDs)"
        message = f"""Edit only the assigned files. Use no git, network, external resources or delegation.
Run sh {cfg['check']} {example} for public examples.
Run sh {cfg['gate']} for existing tests. Fix problems before exiting. No commits.
{message}"""
    metered_call(cfg["cli"], call, role, fs, message)


def metered_call(cli, call, role, fs, message, *, cwd=None):
    """Use the same ephemeral Luna session and usage accounting across protocols."""
    rules = ",".join(json.dumps(k) + "=" + json.dumps(v) for k, v in fs.items())
    args = [cli, "-a", "never", "exec", "--ignore-user-config", "--ignore-rules",
            "--ephemeral", "--json", "--disable", "multi_agent", "--disable", "multi_agent_v2",
            "-m", MODEL, "-c", 'model_reasoning_effort="medium"', "-c", 'web_search="disabled"',
            "-c", 'shell_environment_policy.inherit="core"', "-c", "allow_login_shell=false",
            "-c", 'default_permissions="matched"', "-c", "permissions.matched.filesystem={" + rules + "}",
            "-o", str(call / "last"), "-"]
    if cwd is not None:
        # Explicit working directories here are isolated, non-Git source exports.
        args.insert(-1, "--skip-git-repo-check")
    t = time.monotonic()
    with (call / "events").open("wb") as out, (call / "stderr").open("wb") as err:
        proc = subprocess.run(args, input=message.encode(), stdout=out, stderr=err, cwd=cwd)
    events = [json.loads(line) for line in (call / "events").read_bytes().splitlines()]
    measured = old.measure_events([e for e in events if e["type"] in ("turn.started", "turn.completed", "turn.failed", "error")])
    measured["cache_write"] = sum(e["usage"]["cache_write_input_tokens"] for e in events if e["type"] == "turn.completed")
    save(call / "meter.json", dict(role=role, model=MODEL, effort="medium", seconds=round(time.monotonic()-t, 2),
                                    returncode=proc.returncode, **measured))
    if proc.returncode:
        sys.exit(proc.returncode)
    print((call / "last").read_text())


def trial(folder, source, controls, binary, rep, arm):
    archive = folder / f"{rep}-{arm}"
    if archive.exists():
        raise FileExistsError(archive)
    # Stable policy paths let repeat runs consult only the aggregate history.
    # Fresh git, workers, home and cache on every trial.
    root = folder / "active" if arm.startswith("collective") else archive
    root.mkdir()
    (root / "calls").mkdir()
    (root / "home").mkdir()
    history = root / "home/goals/collective"
    if root != archive and (folder / "history").is_dir():
        shutil.copytree(folder / "history", history)
    # A broker can outlive its run. Its socket must never move with "active".
    sockets = folder / "sockets" / archive.name
    sockets.mkdir(mode=0o700, parents=True)
    env = dict(os.environ, SWARM_HOME=str(root / "home"), SWARM_BROKER_SOCK=str(sockets / "broker.sock"))
    python = folder / "env/bin/python"
    repo = root / "repo"
    run.checkout(source, repo, project.BASE)
    public = folder / "public"
    validation = arm in ("validation-4", "validated-4")
    focus = arm in ("focused-4", "challenge-4", "retry-4", "confirm-4", "validation-4")
    issue = rep % 100 if validation else rep
    experiments = focus or arm in ("experiment-4", "replay-4", "validated-4")
    if focus and issue not in (3, 5, 6, 18):
        raise ValueError("focused runs use a previously unresolved issue ID")
    assigned = [issue] if focus else IDS
    old.IDS = IDS
    gate, check = old.build_public_helpers(root, public, python)
    scripts = project.checks(controls, python, IDS)
    if focus:
        old.IDS = assigned
        scripts = {k: v for k, v in scripts.items() if k in ("gate", project.key(issue), "private-"+project.key(issue))}
    records = json.loads((PRIOR / "controls.json").read_text())
    checks = [dict(name=project.key(i), paths=records[project.key(i)]["paths"], preserve=False,
                   feedback=True, example="\n".join(project.PUBLIC[i])) for i in assigned]
    files = sorted({p for c in checks for p in c["paths"]})
    replay = None
    if arm in ("replay-4", "retry-4"):
        prior = folder/f"{rep}-{'experiment' if arm == 'replay-4' else 'challenge'}-4"
        (record,) = prior.glob("home/goals/goal-*/run/probes.json")
        replay = json.loads(record.read_text())
        assert replay["ids"] == [c["name"] for c in checks]
        tip = replay["tip"]
        assert len(tip) == 40 and all(c in "0123456789abcdef" for c in tip)
        assert not run.git(prior/"repo", "diff", "--summary", project.BASE, tip)
        patch = run.git(prior/"repo", "diff", "--no-ext-diff", "--no-renames", project.BASE, tip, "--", *files)
        (root/"editor.diff").write_bytes(patch)
    read = [public, python.parent.parent, python.resolve().parents[2], root/"public-probes", gate, check]
    save(root/"config.json", dict(cli=os.environ["CODEX_APP_RUNTIME_CLI_PATH"], gate=str(gate),
                                  check=str(check), read=list(map(str, read)), focus=project.key(issue) if focus else None,
                                  validation=validation,
                                  challenge=arm in ("challenge-4", "confirm-4"), replay=replay))
    policy = dict(repository=str(repo), checks=checks, work_paths=files, repair_paths=files,
                  suite=old.build_suite_reporter(root, python, run.WRAPPER, root/"public-probes"),
                  timeout_s=old.LIMIT_S)
    if arm.startswith("collective"):
        policy["collective"] = True
    if experiments:
        executor = Path(__file__).with_name("isolated_probe.py").resolve()
        policy["experiment"] = dict(
            format="Python 3.12 script with imports and plain assert statements. Standard library and package under test only. No filesystem access except temporary files, no subprocesses or network. Assertions execute at top level.",
            command=shlex.join([run.UV[0], "run", "-q", "--offline", "--no-project",
                                "--python", str(python), "python", "-I", "-S", "-B", str(executor)]))
        if validation:
            policy["experiment"]["validate"] = True
    save(root/"policy.json", policy)
    objective = "Resolve the assigned Boltons maintenance issues. Preserve existing behavior elsewhere."
    runner = [*run.UV, str(Path(__file__).resolve()), "worker", str(root), "--model", MODEL]
    print(time.strftime("%H:%M:%S"), rep, arm, "started", flush=True)
    started = time.monotonic()
    end = started + old.LIMIT_S
    if arm == "solo":
        prompt = objective + "\n" + "\n".join(f"{c['name']} {c['paths']} {c['example']}" for c in checks)
        rc = run.run_process(root, runner, "solo", end, prompt, env=env)
        if not rc:
            pre = run.run_process(root, ["sh", str(run.WRAPPER), "sh", str(check)], "public", end, env=env)
            if pre == 1 and time.monotonic()+15 < end:
                failure = (root/"public.out").read_text()[-4000:]
                rc = run.run_process(root, runner, "repair", end, "Correct the failed checks.\n"+failure+"\n"+prompt, env=env)
    else:
        # The metering wrapper runs a sandboxed Codex CLI. Avoid nested
        # macOS Seatbelt profiles and explicitly sandbox the gate.
        (repo/".swarm").mkdir(exist_ok=True)
        (repo/".swarm/local.toml").write_text('schema_version = 1\n[sandbox]\nmode = "off"\n')
        gate_cmd = shlex.join(["sh", str(run.WRAPPER), "sh", str(gate)])
        extra = ["--max-tasks", "1"] if experiments else []
        args = [str(binary), "goal", objective, ".", "--execute", "--json", "--policy", str(root/"policy.json"),
                "--test", gate_cmd, "--jobs", arm[-1], *extra, "--", *runner]
        rc = run.run_process(root, args, "goal", end, env=env)
    goal = run.Goal("coupled", "boltons", (tuple(files), ()), objective, "", scripts)
    tip, scope, changed = run.freeze_trial(root, goal, "solo" if arm == "solo" else "team", project.BASE)
    elapsed = round(time.monotonic()-started, 2)
    usage = run.trial_usage(root)
    if not usage["known"] or not usage["calls"]:
        raise RuntimeError(f"missing usage in {root}, status {rc}")
    if not scope:
        raise RuntimeError(f"scope violation in {root}")
    project.unpack(repo, tip, root/"grade", "boltons")
    codes = {k: project.probe(root, root/"grade", scripts, k, "final") for k in scripts}
    if not set(codes.values()) <= {0, 1}:
        raise RuntimeError(codes)
    ok = not codes["gate"] and elapsed <= old.LIMIT_S and usage["units"] <= old.LIMIT_UNITS
    passed = [c["name"] for c in checks if not codes[c["name"]]]
    solved = [name for name in passed if ok and not codes["private-"+name]]
    reports = [json.loads(p.read_text()) for p in root.glob("home/goals/*/collective.json")]
    result = dict(rep=rep, arm=arm, seconds=elapsed, changed=changed, status=rc, tip=tip,
                  codes=codes, public=passed, solved=solved, reports=reports,
                  **{k:usage[k] for k in ("units","input","cached","output","calls","roles")})
    if experiments:
        (session,) = root.glob("home/goals/goal-*")
        first = json.loads((session/"run/experiments.json").read_text())
        if replay:
            assert run.git(repo, "rev-parse", first["tip"]+"^{tree}") == run.git(
                prior/"repo", "rev-parse", replay["tip"]+"^{tree}")
        last = session/"repair/experiments.json"
        final = json.loads(last.read_text()) if last.exists() else first
        assert final["tip"] == tip and first["hash"] == final["hash"]
        project.unpack(repo, first["tip"], root/"initial", "boltons")
        prior = {k: project.probe(root, root/"initial", scripts, k, "initial") for k in scripts}
        result["initial_codes"] = prior
        result["initial_tip"] = first["tip"]
        result["probes"] = [[{k: v for k, v in row.items() if k != "detail"} for row in report["rows"]]
                            for report in (first, final)]
        if validation:
            result["validation"] = [r["validation"] for r in (first, final)]
    save(root/"result.json", result)
    if root != archive:
        if history.is_dir():
            shutil.copytree(history, folder / "history", dirs_exist_ok=True)
        root.rename(archive)
    print(arm, elapsed, solved, usage["units"], usage["roles"], rc, flush=True)
    return result


def main(folder, source, controls, binary, labels):
    historical = [label for label in labels if label.split("-", 1)[-1]
                  not in ("solo", "plain-2", "plain-4")]
    if historical:
        require_030(binary, "collective/experiment comparison " + ", ".join(historical))
    run.ensure_private_folder(folder)
    os.environ["SWARM_HOME"] = str(folder/"home")
    if not (folder/"plan.json").exists():
        scripts = project.checks(controls, folder/"env/bin/python", IDS)
        for k in scripts:
            codes = [project.probe(folder, controls/t, scripts, k, t) for t in ("base","reference")]
            if codes != ([0, 0] if k == "gate" else [1, 0]):
                raise RuntimeError((k,codes))
        shutil.copytree(controls/"original", folder/"public")
        save(folder/"plan.json", dict(issues=IDS, labels=labels, model=MODEL, base=project.BASE,
                                      driver=run.digest(Path(__file__)), limits=[old.LIMIT_S, old.LIMIT_UNITS]))
    for label in labels:
        rep, arm = label.split("-", 1)
        if arm not in ARMS:
            raise ValueError(arm)
        trial(folder, source, controls, binary, int(rep), arm)
        save(folder/"results.json", [json.loads(f.read_text()) for f in sorted(folder.glob("*-*/result.json"))])


if __name__ == "__main__":
    if sys.argv[1] == "worker":
        worker(Path(sys.argv[2]))
    else:
        main(*(Path(p).resolve() for p in sys.argv[1:5]), sys.argv[5:])
