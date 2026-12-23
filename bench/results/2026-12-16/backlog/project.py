"""Grade the merged branch of a project backlog, including partial submissions."""
from pathlib import Path
import json
import os
import shlex
import sys
import time

from requests_public import HERE, BATCHES, PUBLIC, ROOT
from upstream import patch, unpack
from race import MODEL, run, parse_cell

PROFILE = json.loads((ROOT / "boltons.json").read_text())
BASE = PROFILE["base"]
JOBS = 3


def key(i):
    return f"B{i:02}"


def command(python, *args):
    start = ["uv", "run", "--offline", "--no-project", "--python", str(python), "python", "-B"]
    return 'export PYTHONPATH="$PWD" PYTEST_DISABLE_PLUGIN_AUTOLOAD=1\n' + shlex.join(start + list(args)) + "\n"


def checks(folder, python, issues):
    result = {}
    original = folder / "original"
    tests = ["-m", "pytest", "-p", "no:cacheprovider", "--import-mode=importlib", "-q"]
    visible = set()
    exclude = []
    for i in issues:
        nodes = PROFILE["tasks"][i-1]["cases"]
        # B19 creates a new test file. It can only be a private regression.
        for node in nodes:
            module = node.split("::")[0]
            if (original / module).is_file():
                visible.add(module)
            else:
                assert module == "tests/test_excutils.py" and i == 19
        exclude.extend("--deselect=" + node for node in nodes)
        result[key(i)] = command(python, "-").rstrip() + " <<'PY'\n" + PUBLIC[i][1] + "\nPY\n"
        private = [str(folder / "grader" / node) for node in nodes]
        result["private-" + key(i)] = command(python, *tests, *private)
    result["gate"] = command(python, *tests, "--rootdir=" + str(original),
                             *(str(original / name) for name in sorted(visible)), *exclude)
    return result


def probe(root, tree, scripts, kind, label):
    goal = run.Goal("coupled", "boltons", ((), ()), "", "", scripts)
    return run.run_check(root, tree, goal, kind, label, run.WRAPPER)


def qualify(folder, source, history, python):
    folder.mkdir(mode=0o700)
    base = folder / "base"
    ref = folder / "reference"
    for name in ("original", "grader"):
        unpack(source, BASE, folder / name, "tests")
    for name in (base, ref):
        unpack(source, BASE, name, "boltons")
    records = {}
    for i, item in enumerate(PROFILE["tasks"], 1):
        rev = item["revision"]
        paths = run.git(history, "diff", "--name-only", rev+"^", rev, "--", "boltons").decode().splitlines()
        assert paths and all(p.startswith("boltons/") and p.endswith(".py") for p in paths)
        records[key(i)] = dict(paths=paths, source_sha256=patch(history, rev, "boltons", ref),
                               tests_sha256=patch(history, rev, "tests", folder / "grader"))
    for group, ids in BATCHES.items():
        scripts = checks(folder, python, ids)
        for name in scripts:
            actual = [probe(folder, tree, scripts, name, group+"-"+tree.name) for tree in (base, ref)]
            print(group, name, actual, flush=True)
            records.setdefault(group, {})[name] = actual
    run.save_json(folder / "controls.json", records)
    validate(records)


def validate(records):
    for group, ids in BATCHES.items():
        assert records[group]["gate"] == [0, 0]
        for i in ids:
            for prefix in ("", "private-"):
                assert records[group][prefix+key(i)] == [1, 0], (group, prefix, i)


def trial(folder, source, controls, python, binary, harness, wrapper, group, rep, arm, records):
    ids = BATCHES[group]
    root = folder / f"{group}-{rep}-{arm}"
    root.mkdir()
    run.checkout(source, root / "repo", BASE)
    for name in ("home", "calls"):
        (root / name).mkdir()
    env = dict(os.environ, SWARM_HOME=str(root / "home"))
    scripts = checks(controls, python, ids)
    specs, public, files, mapped = [], [], [], []
    for i in ids:
        paths = records[key(i)]["paths"]
        files.extend(p for p in paths if p not in files)
        description, snippet = PUBLIC[i]
        specs.append(f"{key(i)} ({', '.join(paths)}) {description}")
        public.append(f"{key(i)}\n{snippet}")
        mapped.append(dict(name=key(i), example=description, paths=paths, preserve=False,
                           command=shlex.join(run.write_probe_script(
                               root, run.Goal("coupled", "boltons", ((), ()), "", "", scripts),
                               key(i), wrapper))))
    objective = "Resolve this Boltons maintenance backlog.\n" + "\n".join(specs)
    goal = run.Goal("coupled", "boltons", (tuple(files), ()), objective, "\n\n".join(public), scripts)
    config = dict(codex_cli=os.environ["CODEX_APP_RUNTIME_CLI_PATH"], arm=arm,
                  files=files, goal=goal.goal(), visible=goal.visible, cell=parse_cell(MODEL).to_dict())
    run.save_json(root / "config.json", config)
    policy = dict(repository=str(root / "repo"), work_paths=files, checks=mapped, timeout_s=run.AUTONOMY_LIMIT)
    run.save_json(root / "policy.json", policy)
    gate = shlex.join(run.write_probe_script(root, goal, "gate", wrapper))
    runner = run.UV + [str(harness / "model_matrix/run.py"), "--_live-worker", str(root)]
    print(time.strftime("%H:%M:%S"), group, rep, arm, "start", flush=True)
    start = time.monotonic()
    deadline = start + run.AUTONOMY_LIMIT
    if arm == "solo":
        rc = run.run_process(root, runner, "solo", deadline, goal.goal(), env=env)
        reported = (root / "solo.out").read_text().strip().startswith("DONE")
        # Time the same public checks even if the model disclaims completion.
        for name in ["gate", *(key(i) for i in ids)]:
            probe(root, root / "repo", scripts, name, "public")
    else:
        args = [str(binary), "goal", goal.goal(), ".", "--execute", "--json", "--policy",
                str(root / "policy.json"), "--test", gate, "--jobs", str(JOBS), "--", *runner]
        rc = run.run_process(root, args, "goal", deadline, env=env)
        out = (root / "goal.out").read_text()
        reported = bool(out.strip()) and json.loads(out)["goal_verdict"] == "verified"
    tip, scope, changed = run.freeze_trial(root, goal, arm, BASE)
    seconds = round(time.monotonic()-start, 2)
    usage = run.trial_usage(root)
    assert usage["known"] and len(usage["usage"]) == usage["calls"] and usage["calls"]
    assert all(m["model"] == "gpt-6-luna" and m["effort"] == "medium" for m in usage["usage"])
    scopes = [m["files"] for m in usage["usage"]]
    assert sorted(p for paths in scopes for p in paths) == sorted(files)
    assert usage["calls"] == (1 if arm == "solo" else JOBS)
    assert scope
    # Grade a fresh export of the submitted tree. No private outcome informs generation.
    unpack(root / "repo", tip, root / "grade", "boltons")
    codes = {name: probe(root, root / "grade", scripts, name, "final") for name in scripts}
    assert all(v in (0, 1) for v in codes.values()), codes
    ok = not codes["gate"] and seconds <= run.AUTONOMY_LIMIT and usage["units"] <= run.AUTONOMY_UNITS
    solved = [key(i) for i in ids if ok and not codes[key(i)] and not codes["private-"+key(i)]]
    result = dict(group=group, rep=rep, arm=arm, tip=tip, changed=changed, seconds=seconds,
                  scope=scope, runner_status=rc, reported=reported, codes=codes, solved=solved,
                  total=len(ids), scopes=scopes, **{k:usage[k] for k in ("units","input","cached","output","calls")})
    run.save_json(root / "result.json", result)
    print(group, rep, arm, seconds, usage["units"], "solved", solved, "reported", reported, flush=True)
    return result


def main(dest, base, history, interpreter, control=None, executable=None, repetitions="1"):
    os.umask(0o077)
    folder = run.ensure_private_folder(Path(dest))
    source = Path(base).resolve()
    python = Path(interpreter).absolute()
    if not control:
        qualify(folder, source, Path(history).resolve(), python)
        return
    folder.mkdir(mode=0o700)
    controls = Path(control).resolve()
    records = json.loads((controls / "controls.json").read_text())
    validate(records)
    binary = Path(executable).resolve(strict=True)
    sources = [Path(__file__), HERE / "requests_public.py", HERE / "protocol.md",
               HERE.parent / "edit-context/upstream.py", HERE.parent / "edit-context/race.py",
               run.HERE / "run.py", ROOT / "boltons.json", run.WRAPPER, controls / "controls.json"]
    hashes = {p.name: run.digest(p) for p in sources}
    hashes["swarm"] = run.digest(binary)
    order = [(group, rep, arm) for rep in range(1, int(repetitions)+1)
             for j, group in enumerate(BATCHES)
             for arm in (["solo", "team"] if (rep+j)%2 else ["team", "solo"])]
    plan = dict(base=BASE, jobs=JOBS, model=MODEL, order=order, hashes=hashes,
                limit_s=run.AUTONOMY_LIMIT, limit_units=run.AUTONOMY_UNITS, public=PUBLIC)
    run.check_frozen_plan(folder, plan)
    harness, wrapper = run.snapshot_harness(folder)
    rows = []
    for group, rep, arm in order:
        assert run.digest(binary) == hashes["swarm"]
        rows.append(trial(folder, source, controls, python, binary, harness, wrapper,
                          group, rep, arm, records))
        run.save_json(folder / "results.json", rows)


if __name__ == "__main__":
    main(*sys.argv[1:])
