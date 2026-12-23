# /// script
# requires-python = "==3.12.*"
# dependencies = ["pytest==8.4.2", "whatever==0.7"]
# ///
"""Retrospective Funcy checks on completed trials, outside the timed benchmark."""

import argparse
import json
import os
import sys
import tempfile
from dataclasses import replace
from pathlib import Path

sys.dont_write_bytecode = True
from run import save
from scale import FUNCY_EXTRA, SCALE
from verification import freeze, verify
from workload import checkout, gate, git, suite

def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    args = parser.parse_args()
    root = args.directory.resolve()
    for key in ("SWARM_GATE_SANDBOX", "SWARM_GATE_SANDBOX_OPTIONAL", "SWARM_GATE_SANDBOX_WRITE",
                "PYTHONOPTIMIZE", "PYTEST_ADDOPTS"):
        os.environ.pop(key, None)
    output = Path(tempfile.mkdtemp(dir=root, prefix="audit-"))
    os.environ["SWARM_HOME"] = str(output / "home")
    print(output, flush=True)
    project = SCALE["funcy"]
    subset = replace(
        project,
        issues=tuple(replace(i, boundary=FUNCY_EXTRA[i.name]) for i in project.issues if i.name in FUNCY_EXTRA),
        tests="tests/test_seqs.py tests/test_colls.py tests/test_funcs.py tests/test_strings.py",
    )
    checks = output / "checks"
    reference = root / "qualification/funcy/source"
    plan = json.loads((root / "live/plan.json").read_text())
    if git(reference, "rev-parse", "HEAD^{tree}") != plan["references"]["funcy"]:
        raise ValueError(f"unexpected reference in {reference}")
    freeze(reference, subset, checks)
    tree = checkout(reference, output / "reference")
    if not gate(tree, suite(subset), output / "reference.log"):
        raise ValueError(f"reference failed, see {output}/reference.log")
    rows = []
    for r, name, arm in plan["plan"]:
        if name != "funcy":
            continue
        if arm not in ("solo", "script", "previous", "swarm") or r not in (1, 2, 3):
            raise ValueError(f"invalid trial {r}-{name}-{arm}")
        key = f"{r}-{name}-{arm}"
        folder = root / "live" / key
        row = json.loads((folder / "result.json").read_text())
        repo = folder / "source"
        branches = git(repo, "branch", "--format=%(refname:short)").splitlines()
        head = next((b for b in ("review-resume", "review") if b in branches), "main")
        if row["base"] != project.base or git(repo, "rev-parse", head + "^{tree}") != row["tree"]:
            raise ValueError(f"unexpected trial tree in {folder}")
        tree = checkout(repo, output / key, head)
        upstream = gate(tree, suite(subset), output / f"{key}.log")
        extra = verify(repo, "main", head, subset, checks)
        rows.append(dict(trial=key, tree=row["tree"], upstream=upstream, extra=extra))
        print(key, upstream, extra, flush=True)
    if not rows:
        parser.error("the live plan has no Funcy trials")
    save(output / "audit.json", rows)


if __name__ == "__main__":
    main()
