"""Offline measurement with the rejected package. Never select using private tests."""
from pathlib import Path
import json
import os
import sys
import time

from project import BATCHES, checks, key, probe, run, unpack


def replay(source, control, out, python):
    out.mkdir(mode=0o700)
    folder, = source.glob("home/goals/*/run")
    objects = folder / "objects.git"
    records = json.loads((control / "controls.json").read_text())
    result = json.loads((source / "result.json").read_text())
    failed, = [s.split("\t")[7] for s in (folder / "results.tsv").read_text().splitlines()
               if "\ttests_failed\t" in s and s.startswith("agent-")]
    tip = result["tip"]
    assert run.git(objects, "rev-parse", failed+"^").decode().strip() == tip
    paths = run.git(objects, "diff", "--name-only", "--no-renames", tip, failed).decode().splitlines()
    assert sorted(paths) in [sorted(scope) for scope in result["scopes"]]
    assigned = {key(i):records[key(i)]["paths"] for i in BATCHES[result["group"]]
                if set(records[key(i)]["paths"]).intersection(paths)}
    # In this submission each issue had its own file.
    assert sorted(p for files in assigned.values() for p in files) == sorted(paths)
    scripts = checks(control, python, BATCHES[result["group"]])
    evidence = dict(tip=tip, rejected=failed, groups=assigned)
    accepted = []
    start = time.monotonic()
    for label in [*assigned, "combined"]:
        tree = out / label
        unpack(objects, tip, tree, "boltons")
        selected = accepted if label == "combined" else [label]
        for k in selected:
            for p in assigned[k]:
                assert run.git(objects, "ls-tree", failed, "--", p).startswith(b"100644 blob ")
                assert int(run.git(objects, "cat-file", "-s", f"{failed}:{p}")) < 1_048_576
                file = tree / p
                assert file.is_file() and file.resolve()==file and file.stat().st_nlink==1
                file.write_bytes(run.git(objects, "show", f"{failed}:{p}"))
        names = (["gate", *(key(i) for i in BATCHES[result["group"]])]
                 if label == "combined" else ["gate", label])
        codes = {k:probe(out, tree, scripts, k, label) for k in names}
        assert set(codes.values()) <= {0, 1}
        if label != "combined" and not any(codes.values()):
            accepted.append(label)
        evidence[label] = codes
    evidence["seconds"] = round(time.monotonic()-start, 2)
    evidence["kept"] = accepted
    evidence["private"] = {k:probe(out, out/"combined", scripts, "private-"+k, "grade")
                           for k in evidence["combined"] if k != "gate"}
    run.save_json(out / "isolation.json", evidence)
    print(evidence)


if __name__ == "__main__":
    os.umask(0o077)
    replay(*(Path(arg).absolute() for arg in sys.argv[1:]))
