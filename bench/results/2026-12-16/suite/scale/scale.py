"""Run two larger live comparisons after the smaller sessions finish."""
from pathlib import Path
import json
import os
import sys

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
from compare import run, project, trial, report, BACKLOG


def main(folder, source, controls, python, binary, small_plan):
    os.umask(0o077)
    folder = run.ensure_private_folder(folder)
    folder.mkdir(mode=0o700)
    harness, wrapper = run.snapshot_harness(folder)
    small = json.loads(small_plan.read_text())
    previous = json.loads((BACKLOG/"plan.json").read_text())
    driver = harness/"model_matrix/run.py"
    assert run.digest(binary) == small["hashes"]["swarm"]
    assert run.digest(driver) == previous["hashes"]["run.py"]
    assert run.digest(controls/"controls.json") == previous["hashes"]["controls.json"]
    original = driver.read_text()
    phrase = "Use concise targeted reads."
    assert original.count(phrase) == 1
    driver.write_text(original.replace(phrase, "The sandbox grants per-file writes to your assignment. "
                                      "Try the intended edit before reporting a permissions problem. "+phrase))
    project.JOBS = 5
    ids = list(range(1,21))
    project.BATCHES = {"L":ids}
    scripts = project.checks(controls,python,ids)
    prior = json.loads((controls/"controls.json").read_text())
    records = {project.key(i):prior[project.key(i)] for i in ids}
    results = {}
    for group in ("A","B","C"):
        old_ids = [i for i in ids if project.key(i) in prior[group]]
        original_scripts = project.checks(controls, python, old_ids)
        for k, outcome in prior[group].items():
            if k != "gate":
                assert k not in results and original_scripts[k] == scripts[k]
                results[k] = outcome
    results["gate"] = [project.probe(folder,controls/name,scripts,"gate",name)
                       for name in ("base","reference")]
    records["L"] = results
    project.validate(records)
    run.save_json(folder/"controls.json",records)
    order = [("L",1,"solo"),("L",1,"team"),("L",2,"team"),("L",2,"solo")]
    hashes = {p.name:run.digest(p) for p in [Path(__file__), HERE/"protocol.md", driver,
              HERE.parent/"compare.py", HERE.parent/"suite_replay.py", small_plan,
              wrapper, folder/"controls.json"]}
    hashes["swarm"] = run.digest(binary)
    plan = dict(base=project.BASE,jobs=project.JOBS,model=project.MODEL,order=order,hashes=hashes,
                limit_s=run.AUTONOMY_LIMIT,limit_units=run.AUTONOMY_UNITS)
    run.check_frozen_plan(folder,plan)
    rows = []
    for group, rep, arm in order:
        assert hashes["swarm"] == run.digest(binary)
        rows.append(trial(project,folder,source,controls,python,binary,harness,wrapper,
                          group,rep,arm,records))
        run.save_json(folder/"results.json",rows)
        report.load(folder,allow_partial=len(rows)<len(order))


if __name__ == "__main__":
    main(*(Path(arg).absolute() for arg in sys.argv[1:]))
