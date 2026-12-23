"""Exploratory follow-up. Give each connected set its own model session.

Run two fresh matched pairs on the unchanged binary with an eight-worker limit.
Keep the same time and token ceilings. Alternate which workflow goes first.
Score separately from the three-worker experiment and keep all results.
"""
import json
import os
from pathlib import Path
import sys

import transfer as trial


def main(dest, source, control, python, binary):
    os.umask(0o077)
    run = trial.run
    folder = run.ensure_private_folder(dest)
    folder.mkdir(mode=0o700)
    records = json.loads((control / "controls.json").read_text())
    trial.validate(records)
    original = json.loads((trial.HERE / "plan.json").read_text())
    assert run.digest(binary) == original["hashes"]["swarm"]
    assert run.digest(control / "controls.json") == original["hashes"]["controls.json"]
    assert run.digest(Path(trial.__file__)) == original["hashes"]["transfer.py"]
    trial.JOBS = 8
    order = [["F", 1, "team"], ["F", 1, "solo"], ["F", 2, "solo"], ["F", 2, "team"]]
    original.update(jobs=trial.JOBS, order=order, followup="separate component per worker")
    original["hashes"]["width.py"] = run.digest(Path(__file__))
    run.check_frozen_plan(folder, original)
    harness, wrapper = run.snapshot_harness(folder)
    run.save_json(folder/"controls.json", records)
    rows = []
    for group, rep, arm in order:
        row = trial.trial(folder, source, control, python, binary, harness, wrapper, group, rep, arm, records)
        rows.append(row)
        run.save_json(folder / "results.json", rows)


if __name__ == "__main__":
    main(*(Path(arg).absolute() for arg in sys.argv[1:]))
