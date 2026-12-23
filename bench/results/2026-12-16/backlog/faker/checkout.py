"""Matched three-worker sensitivity run after solo returned two empty patches.

Keep the minimal sandbox and all guardrails on unrelated directories. Make
the entire disposable tree the writable root, instead of individual files.
The assignment remains the submission boundary for both workflows.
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
    harness, wrapper = run.snapshot_harness(folder)
    driver = harness / "model_matrix/run.py"
    assert run.digest(driver) == original["hashes"]["run.py"]
    source_code = driver.read_text()
    change = 'for name in files:\n                    fs[str(wd / name)] = "write"'
    assert source_code.count(change) == 1
    driver.write_text(source_code.replace(change, 'fs[str(wd)] = "write"'))
    original.update(followup="write access within each disposable checkout")
    original["hashes"]["checkout.py"] = run.digest(Path(__file__))
    original["hashes"]["checkout-run.py"] = run.digest(driver)
    run.check_frozen_plan(folder, original)
    run.save_json(folder/"controls.json", records)
    rows = []
    for group, rep, arm in original["order"]:
        row = trial.trial(folder, source, control, python, binary, harness, wrapper, group, rep, arm, records)
        repo = folder / f"{group}-{rep}-{arm}" / "repo"
        assert not run.git(repo, "status", "--porcelain", "--untracked-files=all"), "unexpected stray files"
        rows.append(row)
        run.save_json(folder / "results.json", rows)


if __name__ == "__main__":
    main(*(Path(arg).absolute() for arg in sys.argv[1:]))
