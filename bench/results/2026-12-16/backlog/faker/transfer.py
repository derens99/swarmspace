"""Independent transfer test on the Faker replay. Run with uv on macOS."""
import json
import os
from pathlib import Path
import shlex
import sys
import time

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
from project import command, probe, unpack, run, parse_cell, MODEL, ROOT, JOBS

PROFILE = json.loads((ROOT / "faker.json").read_text())
BASE = PROFILE["base"]
BATCHES = {"F": [3,4,5,6,7,8,10,11,13]}
PUBLIC = {
    3: ("Support subscripting unique by locale and maintain global uniqueness across locales.",
        "x=Faker(['en_US','fr_FR'])\nassert x.unique['fr_FR'].random_int(min=4,max=4)==4"),
    4: ("Add fr_FR company rcs_number with optional city, letter (A or B) and siren. "
        "Update the proxy type stub too. Render RCS, city, letter, and three groups of three digits separated by spaces. Respect supplied values.",
        "assert Faker('fr_FR').rcs_number(city='Paris',letter='B',siren='123')=='RCS Paris B 123'"),
    5: ("Capitalize en_GB street suffixes.",
        "x=Faker('en_GB')\nassert all(x.street_suffix()[0].isupper() for i in range(40))"),
    6: ("Make -i/--include take one provider at a time and support repeated options without swallowing the command.",
        "from faker.cli import Command\nfrom unittest.mock import patch\n"
        "with patch('faker.cli.print_doc') as show:\n Command(['faker','-i','example.custom','name']).execute()\n"
        " assert show.call_args.args[0]=='name'"),
    7: ("Fix pyfloat with positive=True and a small fractional max_value. Keep the result positive and bounded.",
        "x=Faker()\nassert all(0 < x.pyfloat(positive=True,max_value=0.1) <= 0.1 for _ in range(5))"),
    8: ("Honor tzinfo when resolving relative date_time_between_dates bounds regardless of system timezone.",
        "import os,time\nfrom datetime import datetime,timezone\nos.environ['TZ']='Asia/Tokyo'\ntime.tzset()\n"
        "v=Faker().date_time_between_dates('-2s','now',tzinfo=timezone.utc)\n"
        "assert abs((datetime.now(timezone.utc)-v).total_seconds())<5"),
    10: ("Factory.create with includes should never mutate the configured default provider sequence.",
         "from faker.factory import Factory\nfrom faker.config import PROVIDERS\nsaved=list(PROVIDERS)\n"
         "Factory.create(includes=['faker.providers.file'])\nassert list(PROVIDERS)==saved"),
    11: ("Make pt_PT postcodes follow the four-digit hyphen three-digit format with a nonzero first digit.",
         "x=Faker('pt_PT')\nassert all(x.postcode()[0]!='0' for i in range(100))"),
    13: ("On deepcopy preserve factory identities within the copied locale map, rebind unique and optional proxies "
         "to the copy and isolate copied uniqueness state. Support both single and multiple locales.",
         "from copy import deepcopy\nx=deepcopy(Faker('fr_FR'))\nassert x.optional._proxy is x"),
}


def key(i):
    return f"F{i:02}"


def checks(folder, python, issues):
    original = folder / "original"
    tests = ["-m", "pytest", "-q", "-p", "no:cacheprovider", "-p", "faker.contrib.pytest.plugin",
             "-o", "addopts="]
    result = {}
    exclude = []
    for i in issues:
        nodes = PROFILE["tasks"][i-1]["cases"]
        exclude.extend("--deselect=" + node for node in nodes)
        snippet = "from faker import Faker\nFaker.seed(37)\n" + PUBLIC[i][1]
        result[key(i)] = command(python, "-").rstrip() + " <<'PY'\n" + snippet + "\nPY\n"
        result["private-"+key(i)] = command(python, *tests, "--rootdir="+str(folder/"grader"),
                                             *(str(folder/"grader"/node) for node in nodes))
    result["gate"] = command(python,*tests,"--rootdir="+str(original),
                             *(str(original/f) for f in PROFILE['gate_paths']),*exclude)
    return result


def qualify(folder, source, history, python):
    from hashlib import sha256
    folder.mkdir(mode=0o700)
    base, ref = folder/"base", folder/"reference"
    for target in (base, ref):
        unpack(source, BASE, target, "faker")
    for name in ("original","grader"):
        unpack(source, BASE, folder/name, "tests")
    records = {}
    for i in BATCHES["F"]:
        rev = PROFILE["tasks"][i-1]["revision"]
        paths = run.git(history,"diff","--name-only",rev+"^",rev,"--","faker").decode().splitlines()
        assert paths and all(p.startswith("faker/") and p.endswith((".py", ".pyi")) for p in paths)
        item = records[key(i)] = dict(paths=paths)
        for kind, target in (("faker",ref), ("tests",folder/"grader")):
            data = run.git(history, "diff", "--binary", "--no-renames", "--no-ext-diff", "--no-textconv",
                           "--unified=1", rev+"^",rev,"--",kind)
            diff = folder / (key(i)+kind+".patch")
            diff.write_bytes(data)
            run.git(target, "apply", "--whitespace=nowarn", str(diff))
            item[kind+"_sha256"] = sha256(data).hexdigest()
    scripts = checks(folder, python, BATCHES["F"])
    for name in scripts:
        codes = [probe(folder, tree, scripts, name, tree.name) for tree in (base,ref)]
        print(name, codes, flush=True)
        records.setdefault("F", {})[name] = codes
    run.save_json(folder/"controls.json",records)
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
                               root, run.Goal("coupled", "faker", ((), ()), "", "", scripts),
                               key(i), wrapper))))
    objective = "Resolve this Faker maintenance backlog.\n" + "\n".join(specs)
    goal = run.Goal("coupled", "faker", (tuple(files), ()), objective, "\n\n".join(public), scripts)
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
    unpack(root / "repo", tip, root / "grade", "faker")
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
    sources = [Path(__file__), HERE.parent / "project.py", HERE / "protocol.md",
               HERE.parent.parent / "edit-context/upstream.py", HERE.parent.parent / "edit-context/race.py",
               run.HERE / "run.py", ROOT / "faker.json", run.WRAPPER, controls / "controls.json"]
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
