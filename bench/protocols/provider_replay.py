"""Post-hoc challenge and Autopilot controls for two graded provider_backlog trials."""
import argparse
import json
import os
from pathlib import Path
import shlex
import subprocess
import sys
import time

# The probe is run in each detached candidate, with no harness imports.
if __name__ == "__main__" and sys.argv[1:2] == ["probe"]:
    for case in json.load(sys.stdin):
        n, = case
        try:
            if sys.argv[2] == "B03":
                from boltons.tbutils import ParsedException
                anchor = " " * n + "^~~"
                s = ('Traceback (most recent call last):\n  File "p.py", line 3, in f\n    '
                     + "x" * 16 + "\n    " + anchor + "\nValueError: fail")
                ok = ParsedException.from_string(s).frames[0]["source_line_anchor"] == anchor
            else:
                from boltons.tableutils import Table
                if n:
                    table = Table([list(range(n + 1))], headers=[])
                    table.headers = ["a"]
                    cells = table.to_text().splitlines()[0].split(" | ")
                    ok = [c.strip() for c in cells] == ["a"] + ["None"] * n
                else:
                    ok = Table([[]]).to_text() == ""
        except Exception:
            ok = False
        print(json.dumps([case, "pass", "pass" if ok else "fail"]))
    sys.exit()

from luna_width import BASE, IDS, paths, project, run, save

quote = shlex.quote


def groups():
    remaining = set(IDS)
    while remaining:
        part = {min(remaining)}
        while True:
            shared = {i for i in remaining if set(paths([i])).intersection(paths(part))}
            if shared == part:
                break
            part = shared
        remaining -= part
        yield sorted(part)


def copy_module(trial, path):
    return f"cat {quote(str(trial / 'submission' / path))} > {quote(path)}"


def replay(args):
    root = args.output
    root.mkdir(mode=0o700)
    repo = root / "repo"
    run.checkout(args.helium / "repo", repo, BASE)
    env = dict(os.environ, SWARM_HOME=str(root / "home"), UV_NO_CACHE="1")
    for key, module in [("B03", "tbutils"), ("B06", "tableutils")]:
        path = f"boltons/{module}.py"
        worker = root / (key + ".sh")
        worker.write_text(f'''set -eu
case "$(cat)" in
  "Role A."*) {copy_module(args.helium, path)} ;;
  "Role B."*) {copy_module(args.astra, path)} ;;
  "Role properties."*) echo '[["all cases pass",[[0,1,7]],0]]' ;;
  "Role synthesis."*) : ;;
  *) exit 2 ;;
esac
''')
        policy = root / (key + ".json")
        probe = shlex.join([*run.UV, str(Path(__file__).resolve()), "probe", key])
        save(policy, dict(repository=str(repo), path=path, task=project.PUBLIC[int(key[1:])][0],
                          mode="challenge", gate=shlex.join(["sh", str(args.helium / (key + ".sh"))]),
                          domain="marker offset or missing header count", max=[7],
                          exhaustive=True, probe='PYTHONPATH="$PWD" ' + probe))
        out = root / key
        proc = subprocess.run([args.swarm, "challenge", repo, policy, out, "--", "sh", worker], env=env)
        result = json.loads((out / "summary.json").read_text())
        if result["accepted"] != (key == "B03") or proc.returncode != int(key == "B06"):
            raise ValueError(f"unexpected outcome for {key}")
    # Replay each whole connected set of files in a separate local iteration.
    runner = root / "runner.sh"
    lines = ["set -eu", 'case "$(cat)" in']
    tasks = []
    for group in groups():
        name = "module-" + project.key(group[0])
        files = paths(group)
        lines.append(f"*REPLAY_{name}*)")
        lines.extend(copy_module(args.helium, path) for path in files)
        lines.append(";;")
        check = " && ".join(shlex.join(["sh", str(args.helium / (prefix + project.key(i) + ".sh"))])
                           for i in group for prefix in ("", "private-"))
        observation = name + ".json"
        save(root / observation, dict(id=name, goal="run-clarity", problem="REPLAY_" + name,
             evidence="regression tests", improvement="pass the independent checks",
             paths=files, check=check, impact="blocker"))
        tasks.append(dict(id=name, observation=observation, paths=files, check=check))
    runner.write_text("\n".join(lines + ["*) exit 2 ;;", "esac", ""]))
    policy = root / "policy.json"
    save(policy, dict(repository=str(repo), goal="run-clarity", tasks=tasks,
                      test=shlex.join(["sh", str(args.helium / "gate.sh")]),
                      runner=["/bin/sh", str(runner)]))
    start = time.monotonic()
    cmd = [args.swarm, "autopilot", repo, "--policy", policy, "--execute", "--auto-merge",
           "--until-empty", "--on-failure", "skip"]
    with (root / "pilot.log").open("w") as log:
        proc = subprocess.run(cmd, env=env, stdout=log, stderr=subprocess.STDOUT)
    changed = run.git(repo, "diff", "--name-only", BASE, "HEAD").decode().splitlines()
    print(len(tasks), "groups", round(time.monotonic() - start, 2), "seconds", proc.returncode, changed)
    if set(changed) != set(paths(IDS)) - set(paths([6])):
        raise ValueError("expected all modules except the broken table fix")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for arg in ("helium", "astra", "swarm", "output"):
        parser.add_argument(arg, type=lambda p: Path(p).resolve())
    replay(parser.parse_args())
