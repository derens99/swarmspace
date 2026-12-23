"""Regrade the initial H3/H4 exports after a uv cache permission error."""
from dataclasses import replace
import io
import json
import os
from pathlib import Path
import sys
import tarfile

from race import export, run


def main(original, dest):
    os.umask(0o077)
    folder = Path(dest).resolve()
    folder.mkdir(mode=0o700, parents=True)
    os.environ["UV_CACHE_DIR"] = str(folder / "uv")
    rows = json.loads((Path(original) / "rows.json").read_text())
    for row in rows:
        if row["pair"] not in ("H3", "H4") or not row["scope"]:
            continue
        root = Path(row["root"])
        assert all("Could not acquire lock" in (root / f"grade-{kind}.log").read_text()
                   for kind in ("gate", "example", "hidden"))
        goal = run.HARD_GOALS[row["pair"]]
        goal = replace(goal, checks={k: v.replace("python3 -B", "uv run --offline --no-project python -B")
                                     for k,v in goal.checks.items()})
        target = folder / root.name
        tree = target / "grade"
        tree.mkdir(parents=True)
        paths = sorted({str(Path(name).parent) for name in goal.files})
        data = run.git(root / "repo", "archive", row["tip"], "--", *paths)
        with tarfile.open(fileobj=io.BytesIO(data)) as archive:
            archive.extractall(tree, filter="data")
        for kind in ("gate", "example", "hidden"):
            code = run.run_check(target, tree, goal, kind, "grade", run.WRAPPER)
            assert code in (0,1), (target, kind, code)
            row["checks"][kind] = code == 0
        row["correct"] = all(row["checks"].values())
        row["passed"] = (row["correct"] and row["units"] <= row["limit_units"]
                         and row["seconds"] <= row["limit_s"])
        print(root.name, row["checks"], row["claimed"])
    export(folder, rows)


if __name__ == "__main__":
    main(*sys.argv[1:])
