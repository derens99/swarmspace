"""Compare two modes on the exact same commits. No live agents or private tests."""
import json
import os
from pathlib import Path
import shlex
import sys
import time

HERE = Path(__file__).resolve().parent
BACKLOG = HERE.parent / "backlog"
sys.path.insert(0, str(BACKLOG / "faker"))
import transfer
import project

run = project.run


def suite(root, checks):
    # Each trusted public probe still runs in its own sequential subprocess
    # with its own sandbox. Only the trusted adapter writes to standard output.
    path = root / "report.sh"
    with path.open("w") as out:
        print("set -eu\nfailed=0", file=out)
        for check in checks:
            name = check["name"]
            assert name.isalnum()
            print(f"""if {check['command']} >&2; then
    echo '{{"id":"{name}","outcome":"pass"}}'
else
    status=$?
    test "$status" = 1 || exit 2
    echo '{{"id":"{name}","outcome":"fail"}}'
    failed=1
fi""", file=out)
        print("exit $failed", file=out)
    return shlex.join(["sh", str(path)])


def configure(m, root, controls, python, wrapper, group, records, batch, scoped):
    ids = m.BATCHES[group]
    scripts = m.checks(controls, python, ids)
    spec, visible, files, checks = [], [], [], []
    name = "faker" if m is transfer else "boltons"
    title = f"Resolve this {name.title()} maintenance backlog."
    for i in ids:
        key = m.key(i)
        paths = records[key]["paths"]
        files.extend(p for p in paths if p not in files)
        brief, snippet = m.PUBLIC[i]
        spec.append(f"{key} ({', '.join(paths)}) {brief}")
        visible.append(f"{key}\n{snippet}")
        goal = run.Goal("coupled", name, ((), ()), "", "", scripts)
        command = shlex.join(run.write_probe_script(root, goal, key, wrapper))
        example = brief + ("\n" + snippet if scoped else "")
        checks.append(dict(name=key, example=example, paths=paths, preserve=False, command=command))
    policy = dict(repository=str(root / "repo"), work_paths=files, checks=checks, timeout_s=run.AUTONOMY_LIMIT)
    if batch:
        policy["suite"] = suite(root, checks)
        for check in checks:
            del check["command"]
    run.save_json(root / "policy.json", policy)
    objective = title if scoped else title + "\n" + "\n".join(spec)
    return run.Goal("coupled", name, (tuple(files), ()), objective, "" if scoped else "\n\n".join(visible), scripts)


def replay(folder, boltons, faker, b_controls, f_controls, b_python, f_python, binary):
    os.umask(0o077)
    folder = run.ensure_private_folder(folder)
    folder.mkdir(mode=0o700)
    _, wrapper = run.snapshot_harness(folder)
    rows = []
    for j, (group, rev) in enumerate([("A", "base"), ("A", "tip"), ("B", "tip"),
                                      ("C", "tip"), ("F", "base"), ("F", "tip")]):
        m, archive, controls, python = ((transfer, faker, f_controls, f_python) if group == "F"
                                        else (project, boltons, b_controls, b_python))
        old = archive / (group + "-1-team")
        commit = m.BASE if rev == "base" else json.loads((old / "result.json").read_text())["tip"]
        proof, = (old / "home/goals").glob("*/" + ("run/" if rev == "tip" else "") + "goal-checks.json")
        oracle = json.loads(proof.read_text())
        assert oracle["commit"] == commit
        expected = {r["name"]:r["status"] for r in oracle["checks"]}
        records = json.loads((controls / "controls.json").read_text())
        m.validate(records)
        row = dict(group=group, rev=rev, commit=commit, expected=expected)
        for batch in ([True, False] if j % 2 else [False, True]):
            label = "suite" if batch else "isolated"
            root = folder / f"{group}-{rev}-{label}"
            root.mkdir()
            run.checkout(old / "repo/.git", root / "repo", commit)
            goal = configure(m, root, controls, python, wrapper, group, records, batch, False)
            args = [str(binary), "goal", goal.goal(), ".", "--execute", "--json", "--policy",
                    str(root / "policy.json"), "--test", "false", "--jobs", "3", "--", "/usr/bin/false"]
            # Stop at the intentionally red queue gate. No changes or worker calls needed.
            run.run_process(root, args, "goal", time.monotonic()+90,
                            env=dict(os.environ, SWARM_HOME=str(root / "home")))
            marker, = (root / "home/goals").glob("*/goal-checks.json")
            evidence = json.loads(marker.read_text())
            assert evidence["commit"] == commit
            actual = {r["name"]:r["status"] for r in evidence["checks"]}
            assert expected == actual, (group, rev, label, expected, actual)
            row[label] = round((marker.stat().st_mtime_ns - (root/"goal.input").stat().st_mtime_ns)/1e9, 3)
            print(group, rev, label, row[label], flush=True)
        rows.append(row)
        run.save_json(folder / "replay.json", dict(binary=run.digest(binary), rows=rows))


if __name__ == "__main__":
    replay(*(Path(arg).absolute() for arg in sys.argv[1:]))
