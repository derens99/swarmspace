"""Run the matched project comparison. Execute with uv in private scratch space."""
import json
import os
from pathlib import Path
import shlex
import sys
import time

from suite_replay import BACKLOG, HERE, configure, project, run, transfer
sys.path.insert(0, str(BACKLOG))
import report


def trial(m, folder, source, controls, python, binary, harness, wrapper, group, rep, arm, records):
    root = folder / f"{group}-{rep}-{arm}"
    root.mkdir()
    run.checkout(source, root / "repo", m.BASE)
    for name in ("home", "calls"):
        (root / name).mkdir()
    env = dict(os.environ, SWARM_HOME=str(root / "home"))
    team = arm == "team"
    goal = configure(m, root, controls, python, wrapper, group, records, team, team)
    config = dict(codex_cli=os.environ["CODEX_APP_RUNTIME_CLI_PATH"], arm=arm,
                  files=goal.files, goal=goal.goal(), visible=goal.visible,
                  cell=m.parse_cell(m.MODEL).to_dict())
    run.save_json(root / "config.json", config)
    gate = shlex.join(run.write_probe_script(root, goal, "gate", wrapper))
    runner = run.UV + [str(harness / "model_matrix/run.py"), "--_live-worker", str(root)]
    names = [m.key(i) for i in m.BATCHES[group]]
    print(time.strftime("%H:%M:%S"), group, rep, arm, "start", flush=True)
    start = time.monotonic()
    deadline = start + run.AUTONOMY_LIMIT
    if team:
        args = [str(binary), "goal", goal.goal(), ".", "--execute", "--json", "--policy",
                str(root / "policy.json"), "--test", gate, "--jobs", str(m.JOBS), "--", *runner]
        rc = run.run_process(root, args, "goal", deadline, env=env)
        out = (root / "goal.out").read_text()
        reported = bool(out.strip()) and json.loads(out)["goal_verdict"] == "verified"
    else:
        rc = run.run_process(root, runner, "solo", deadline, goal.goal(), env=env)
        reported = (root / "solo.out").read_text().strip().startswith("DONE")
        for name in ["gate", *names]:
            m.probe(root, root / "repo", goal.checks, name, "public")
    tip, scope, changed = run.freeze_trial(root, goal, arm, m.BASE)
    seconds = round(time.monotonic()-start, 2)
    usage = run.trial_usage(root)
    assert usage["known"] and len(usage["usage"]) == usage["calls"] and usage["calls"]
    assert all(u["model"] == "gpt-6-luna" and u["effort"] == "medium" for u in usage["usage"])
    scopes = [u["files"] for u in usage["usage"]]
    assert sorted(p for paths in scopes for p in paths) == sorted(goal.files)
    assert usage["calls"] == (m.JOBS if team else 1) and scope
    m.unpack(root / "repo", tip, root / "grade", "faker" if m is transfer else "boltons")
    codes = {k:m.probe(root, root / "grade", goal.checks, k, "final") for k in goal.checks}
    assert set(codes.values()) <= {0, 1}
    ok = not codes["gate"] and seconds <= run.AUTONOMY_LIMIT and usage["units"] <= run.AUTONOMY_UNITS
    solved = [k for k in names if ok and not codes[k] and not codes["private-"+k]]
    result = dict(group=group, rep=rep, arm=arm, tip=tip, changed=changed, seconds=seconds,
                  scope=scope, runner_status=rc, reported=reported, codes=codes, solved=solved,
                  total=len(names), scopes=scopes,
                  **{k:usage[k] for k in ("units","input","cached","output","calls")})
    run.save_json(root / "result.json", result)
    print(group, rep, arm, seconds, usage["units"], "solved", solved, "reported", reported, flush=True)
    return result


def main(folder, boltons, faker, b_controls, f_controls, b_python, f_python, binary):
    os.umask(0o077)
    folder = run.ensure_private_folder(folder)
    folder.mkdir(mode=0o700, exist_ok=True)
    harness, wrapper = run.snapshot_harness(folder)
    records = {}
    hashes = {"swarm":run.digest(binary)}
    for m, control, original in [(project, b_controls, BACKLOG), (transfer, f_controls, BACKLOG/"faker")]:
        data = json.loads((control/"controls.json").read_text())
        m.validate(data)
        assert not set(records).intersection(data)
        records.update(data)
        prior = json.loads((original/"plan.json").read_text())
        assert prior["hashes"]["controls.json"] == run.digest(control/"controls.json")
        assert prior["hashes"]["gate-sandbox.sh"] == run.digest(wrapper)
        assert prior["hashes"]["run.py"] == run.digest(harness/"model_matrix/run.py")
        assert prior["hashes"][Path(m.__file__).name] == run.digest(Path(m.__file__))
        assert prior["public"] == json.loads(json.dumps(m.PUBLIC))
        assert prior["model"] == m.MODEL and prior["base"] == m.BASE and prior["jobs"] == m.JOBS
        hashes[original.name+"-plan"] = run.digest(original/"plan.json")
    for file in [Path(__file__), HERE/"suite_replay.py", HERE/"protocol.md", BACKLOG/"report.py"]:
        hashes[file.name] = run.digest(file)
    order = [(group, rep, arm) for rep in (1, 2) for j, group in enumerate("ABCF")
             for arm in (["solo", "team"] if (rep+j)%2 else ["team", "solo"])]
    plan = dict(bases=[project.BASE, transfer.BASE], jobs=project.JOBS, model=project.MODEL, order=order,
                limit_s=run.AUTONOMY_LIMIT, limit_units=run.AUTONOMY_UNITS, hashes=hashes)
    run.check_frozen_plan(folder, plan)
    run.save_json(folder/"controls.json", records)
    rows = report.load(folder, allow_partial=True) if (folder / "results.json").exists() else []
    for group, rep, arm in order[len(rows):]:
        assert run.digest(binary) == hashes["swarm"]
        m, source, control, python = ((transfer, faker, f_controls, f_python) if group == "F"
                                       else (project, boltons, b_controls, b_python))
        rows.append(trial(m, folder, source, control, python, binary, harness, wrapper,
                          group, rep, arm, records))
        run.save_json(folder / "results.json", rows)
        report.load(folder, allow_partial=len(rows) < len(order))


if __name__ == "__main__":
    main(*(Path(arg).absolute() for arg in sys.argv[1:]))
