"""Run five fresh Boltons pairs against pinned, upstream regression tests.

The coding sessions see only the base repository, existing task text and
the examples below. Reference patches and new tests remain in private trees.
"""
import hashlib
import io
import json
import os
from pathlib import Path
import shlex
import sys
import tarfile

from race import MODEL, HERE, export, parse_cell, run

ROOT = run.BENCH_ROOT / "real-repo"
EXAMPLES = [
    'from boltons.iterutils import backoff\nassert backoff(3, 3, factor=1.0) == [3]',
    'from boltons.strutils import pluralize\nassert pluralize("box") == "boxes"',
    '''from boltons.tbutils import ParsedException
s = 'Traceback (most recent call last):\\n  File "p.py", line 3, in f\\n    x / y\\n    ~~^~~\\nValueError: fail'
assert ParsedException.from_string(s).to_string() == s''',
    '''
from boltons.statsutils import Stats
s = Stats([1])
s._pearson_precision = 4
s.skewness, s.kurtosis = 1, 10
assert s.pearson_type == 4''',
    '''from datetime import datetime
from boltons.timeutils import Eastern
a = datetime(2024, 11, 3, 1, 30, tzinfo=Eastern)
assert a.utcoffset() != a.replace(fold=1).utcoffset()''',
]


def unpack(repo, base, target, *paths):
    target.mkdir(parents=True)
    data = run.git(repo, "archive", base, *paths)
    with tarfile.open(fileobj=io.BytesIO(data)) as archive:
        archive.extractall(target, filter="data")


def patch(repo, rev, path, target):
    diff = run.git(repo, "diff", "--binary", "--no-renames", "--no-ext-diff",
                   "--no-textconv", rev + "^", rev, "--", path)
    assert diff
    patch_path = target.parent / (path + ".patch")
    patch_path.write_bytes(diff)
    run.git(target, "apply", "--whitespace=nowarn", str(patch_path))
    return hashlib.sha256(diff).hexdigest()


def prepare(folder, source, history, python, profile):
    cases = {}
    controls = {}
    for i, change in enumerate(profile["tasks"][:5]):
        name = change["id"]
        key = f"B{i+1:02d}"
        task = (ROOT / "tasks/boltons" / (name + ".md")).read_text().strip()
        paths = run.git(history, "diff", "--name-only", change["revision"]+"^", change["revision"],
                        "--", "boltons").decode().splitlines()
        assert len(paths) == 1 and paths[0] in task
        target = folder / "control" / key
        baseline, reference = target / "baseline", target / "reference"
        unpack(source, profile["base"], baseline, "boltons")
        unpack(source, profile["base"], reference, "boltons")
        unpack(source, profile["base"], target / "original", "tests")
        unpack(source, profile["base"], target / "grader", "tests")
        test_hash = patch(history, change["revision"], "tests", target / "grader")
        source_hash = patch(history, change["revision"], "boltons", reference)
        # Use the matching module's original tests as the public gate and
        # upstream regression nodes as the private, post-submission check.
        test = change["cases"][0].split("::")[0]
        prefix = ["uv", "run", "--offline", "--no-project", "--python", str(python), "python", "-B"]
        pytest = [*prefix, "-m", "pytest", "-q", "-p", "no:cacheprovider", "--import-mode=importlib"]
        env = 'export PYTEST_DISABLE_PLUGIN_AUTOLOAD=1 PYTHONPATH="$PWD"\n'
        hidden = [str(target / "grader" / node) for node in change["cases"]]
        # As in real-repo/pilot.py, the updated regression replaces an
        # incompatible old expectation when a node already exists on base.
        gate = [*pytest, "--rootdir=" + str(target / "original"), str(target / "original" / test),
                *["--deselect=" + case for case in change["cases"]]]
        checks = dict(gate=env + shlex.join(gate)+"\n",
                      example=env + shlex.join(prefix) + " - <<'PY'\n" + EXAMPLES[i] + "\nPY\n",
                      hidden=env + shlex.join([*pytest, *hidden])+"\n")
        goal = run.Goal("coupled", "boltons", (tuple(paths), ()), task, EXAMPLES[i], checks)
        controls[key] = dict(test_hash=test_hash, source_hash=source_hash, task=task)
        for path, want in [(baseline, [0, 1, 1]), (reference, [0, 0, 0])]:
            codes = [run.run_check(target, path, goal, k, path.name, run.WRAPPER) for k in checks]
            print(key, path.name, codes, flush=True)
            assert codes == want
            controls[key][path.name] = codes
        cases[key] = goal
    run.save_json(folder / "controls.json", controls)
    return cases


def main(dest, base_repo, history_repo, interpreter, binary=None, reps="1"):
    os.umask(0o077)
    folder = Path(dest).resolve()
    folder.mkdir(mode=0o700, parents=True)
    source = Path(base_repo).resolve()
    profile = json.loads((ROOT / "boltons.json").read_text())
    cases = prepare(folder, source, Path(history_repo).resolve(), Path(interpreter).absolute(), profile)
    if not binary:
        return
    binary = Path(binary).resolve(strict=True)
    sources = [Path(__file__), HERE / "race.py", ROOT / "boltons.json", run.HERE / "run.py",
               run.WRAPPER, folder / "controls.json"]
    hashes = {p.name: run.digest(p) for p in sources}
    hashes["swarm"] = run.digest(binary)
    order = [(key, rep, arm) for rep in range(1, int(reps)+1)
             for i, key in enumerate(cases)
             for arm in (["one","solo"] if (rep+i)%2 else ["solo","one"])]
    plan = dict(model=MODEL, order=order, hashes=hashes, base=profile["base"],
                limit_s=run.AUTONOMY_LIMIT, limit_units=run.AUTONOMY_UNITS,
                anchored_edits=True, public_check_feedback=True)
    run.check_frozen_plan(folder, plan)
    harness, wrapper = run.snapshot_harness(folder)
    rows = []
    for key, rep, arm in order:
        assert run.digest(binary) == hashes["swarm"]
        row = run.run_autonomy_trial(
            folder, parse_cell(MODEL), key, rep, arm, cases[key], source, profile["base"], binary,
            harness / "model_matrix/run.py", wrapper, os.environ["CODEX_APP_RUNTIME_CLI_PATH"], {},
            recommended_tier="medium", dry_run=False, rehearse=None, mutation_budget=8,
            mutation_min_kill=80, skip_mutation=True, anchored_edits=arm=="one")
        rows.append(row)
        run.save_json(folder / "rows.json", rows)
        export(folder, rows)


if __name__ == "__main__":
    main(*sys.argv[1:])
