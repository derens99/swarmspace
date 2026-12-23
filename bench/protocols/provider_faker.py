"""Exercise Helium medium in local Autopilot on qualified Faker regressions."""
import argparse
import json
import os
from pathlib import Path
import shlex
import shutil
import subprocess
import sys
import time

from provider_backlog import invoke, run, save

HERE = Path(__file__).resolve()
ARCHIVE = HERE.parents[1] / "results/2026-12-16/backlog/faker"
sys.path.insert(0, str(ARCHIVE))
import transfer as suite

CONTROLS = json.loads((ARCHIVE / "controls.json").read_text())
IDS = suite.BATCHES["F"]
GROUPS = [[3, 13], *([i] for i in IDS if i not in (3, 13))]


def paths(group):
    return sorted({path for i in group for path in CONTROLS[suite.key(i)]["paths"]})


def worker():
    task = sys.stdin.read()
    group, = [g for g in GROUPS if "FAKER_" + suite.key(g[0]) in task]
    files = paths(group)
    prompt = ("Edit only these files in your current directory: " + ", ".join(files)
              + ". Read and edit using local file tools only. No shell commands, tests, "
              "network, delegation or Git. The coordinator runs tests. Implement all fixes.\n")
    for i in group:
        goal, example = suite.PUBLIC[i]
        prompt += goal + "\nExample with Faker imported:\n" + example + "\n"
    return invoke("helium", prompt, files)


def trial(args):
    os.environ["UV_NO_CACHE"] = "1"
    root = args.output
    if CONTROLS != json.loads((args.controls / "controls.json").read_text()):
        raise ValueError("Faker controls differ from qualified archive")
    for fixture in ("original", "grader"):
        if not (args.controls / fixture / "tests/test_proxy.py").is_file():
            raise ValueError(f"missing {fixture} tests in {args.controls}, requalify the controls")
    root.mkdir(mode=0o700)
    repo = root / "repo"
    run.checkout(args.source, repo, suite.BASE)
    if run.git(repo, "remote").strip():
        raise ValueError("Autopilot trial must have no remotes")
    (repo / ".swarm").mkdir()
    wrapper = shlex.join(["sh", str(run.WRAPPER)])
    (repo / ".swarm/local.toml").write_text(
        '[sandbox]\nmode = "off"\n[gate]\nwrapper = ' + json.dumps(wrapper) + '\n')
    scripts = suite.checks(args.controls, args.python, IDS)
    for name, script in scripts.items():
        (root / (name + ".sh")).write_text(script)

    def command(key):
        return shlex.join(["sh", str(root / (key + ".sh"))])

    tasks = []
    for group in GROUPS:
        name = suite.key(group[0])
        check = " && ".join(command(prefix + suite.key(i)) for i in group
                            for prefix in ("", "private-"))
        item = dict(id="module-" + name, observation=name + ".json", paths=paths(group), check=check)
        save(root / item["observation"], dict(id=item["id"], goal="run-clarity",
             problem="FAKER_" + name, evidence="regression tests",
             improvement="pass the independent checks", paths=paths(group), check=check, impact="blocker"))
        tasks.append(item)
    policy = root / "policy.json"
    executable = shutil.which("uv")
    if not executable:
        raise ValueError("uv is required on PATH")
    save(policy, dict(repository=str(repo), goal="run-clarity", tasks=tasks,
                      test=command("gate"), runner=[str(Path(executable).resolve()), *run.UV[1:], str(HERE), "worker"]))
    cmd = [args.swarm, "autopilot", repo, "--policy", policy, "--execute", "--auto-merge",
           "--until-empty", "--on-failure", "skip", "--timeout", "1800"]
    start = time.monotonic()
    with (root / "pilot.log").open("w") as log:
        proc = subprocess.run(cmd, env=dict(os.environ, SWARM_HOME=str(root / "home"), UV_NO_CACHE="1"),
                              stdout=log, stderr=subprocess.STDOUT)
    elapsed = round(time.monotonic() - start, 2)
    changed = run.git(repo, "diff", "--name-only", "--no-renames", suite.BASE, "HEAD").decode().splitlines()
    if not set(changed) <= set(paths(IDS)):
        raise ValueError("unexpected Autopilot edit")
    result = dict(base=suite.BASE, tip=run.git(repo, "rev-parse", "HEAD").decode().strip(),
                  status=proc.returncode, seconds=elapsed, changed=changed)
    save(root / "frozen.json", result)
    scores = {}
    for key in scripts:
        code = suite.probe(root, repo, scripts, key, "final")
        if code not in (0, 1):
            raise RuntimeError(f"{key} exited {code}")
        scores[key] = code == 0
    result["checks"] = scores
    result["complete"] = [suite.key(i) for i in IDS if scores["gate"]
                          and scores[suite.key(i)] and scores["private-" + suite.key(i)]]
    save(root / "results.json", result)
    print(result)


if __name__ == "__main__":
    if sys.argv[1:] == ["worker"]:
        sys.exit(worker())
    parser = argparse.ArgumentParser(description=__doc__)
    for arg in ("source", "controls", "python", "swarm", "output"):
        parser.add_argument(arg, type=lambda s: Path(s).absolute())
    trial(parser.parse_args())
