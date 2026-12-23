"""Live mixed-provider repair of the one quarantined group from provider_replay."""
import argparse
import json
import os
from pathlib import Path
import shlex
import subprocess
import sys
import time


def observe():
    from boltons.tableutils import Table
    for case in json.load(sys.stdin):
        n, = case
        expected = ["a"] + ["None"] * n if n else []
        try:
            if n:
                t = Table([list(range(n + 1))], headers=[])
                t.headers = ["a"]
                actual = [c.strip() for c in t.to_text().splitlines()[0].split(" | ")]
            else:
                text = Table([[]]).to_text()
                actual = [] if text == "" else [text]
        except Exception as error:
            actual = [type(error).__name__]
        print(json.dumps([case, json.dumps(expected), json.dumps(actual)]))


if __name__ == "__main__" and sys.argv[1:2] == ["probe"]:
    observe()
    sys.exit()

from provider_backlog import checks, invoke, project, run, save

SCRIPT = Path(__file__).resolve()
MODULE = "boltons/tableutils.py"


def worker():
    prompt = sys.stdin.read()
    role = prompt.partition(".")[0]
    provider = {"Role A": "helium", "Role B": "astra", "Role properties": "helium",
                "Role synthesis": "helium"}[role]
    prompt += ("\nOnly read and edit boltons/tableutils.py. Do not run commands, tests, "
               "or delegate. The coordinator will test. For properties do not edit any file.")
    return invoke(provider, prompt, [] if role == "Role properties" else [MODULE])


def challenge(args):
    root = args.output
    root.mkdir(mode=0o700)
    prior = args.replay / "repo"
    head = run.git(prior, "rev-parse", "HEAD").decode().strip()
    repo = root / "repo"
    run.checkout(prior, repo, head)
    # Provider CLIs sandbox themselves. Isolate all coordinator tests separately.
    (repo / ".swarm").mkdir()
    (repo / ".swarm/local.toml").write_text('[sandbox]\nmode = "off"\n')
    policy = root / "policy.json"
    public = " && ".join(shlex.join(["sh", str(args.controls / (key + ".sh"))])
                         for key in ["B06", "gate"])
    probe = shlex.join([*run.UV, str(SCRIPT), "probe"])
    save(policy, dict(repository=str(repo), path=MODULE, mode="challenge",
                      task=project.PUBLIC[6][0], gate=public,
                      wrapper=shlex.join(["sh", str(run.WRAPPER)]),
                      domain="0 means zero columns, n>0 means n missing header cells after a",
                      max=[7], exhaustive=True, probe='PYTHONPATH="$PWD" ' + probe))
    out = root / "review"
    start = time.monotonic()
    proc = subprocess.run([args.swarm, "challenge", repo, policy, out,
                           "--", *run.UV, SCRIPT, "worker"],
                          env=dict(os.environ, SWARM_HOME=str(root / "home"), UV_NO_CACHE="1"))
    elapsed = round(time.monotonic() - start, 2)
    report = json.loads((out / "summary.json").read_text())
    if run.git(repo, "rev-parse", "HEAD").decode().strip() != head:
        raise ValueError("challenge moved the source branch")
    if proc.returncode or not report["accepted"] or not report["domain_verified"]:
        raise ValueError("no domain-verified fix")
    # Check the selected patch in another disposable repository. Never merge.
    tree = root / "grade"
    run.checkout(prior, tree, head)
    run.git(tree, "apply", "--check", str(out / "selected.patch"))
    run.git(tree, "apply", str(out / "selected.patch"))
    if run.git(tree, "diff", "--name-only").decode().splitlines() != [MODULE]:
        raise ValueError("unexpected patch scope")
    scores = {}
    scripts = checks(args.grader)
    for key in scripts:
        status = project.probe(root, tree, scripts, key, "grade")
        if status not in (0, 1):
            raise ValueError(f"invalid grader status {status} for {key}")
        scores[key] = status == 0
    save(root / "scored.json", dict(seconds=elapsed, checks=scores, report=report))
    print(elapsed, "seconds. Failed checks", [k for k in scores if not scores[k]])
    return int(not all(scores.values()))


if __name__ == "__main__":
    if sys.argv[1:2] == ["worker"]:
        sys.exit(worker())
    parser = argparse.ArgumentParser(description=__doc__)
    for arg in ("replay", "controls", "grader", "swarm", "output"):
        parser.add_argument(arg, type=lambda p: Path(p).resolve())
    sys.exit(challenge(parser.parse_args()))
