"""Offline control for dispatch with three equal-priority groups and two slots."""
import argparse
import json
import os
from pathlib import Path
import subprocess
import time

from luna_width import run, save
from historical import require_030


def measure(binary, root):
    require_030(binary, "collective timing policy")
    root.mkdir(mode=0o700)
    repo = root / "repo"
    home = root / "home"
    repo.mkdir()
    run.git(repo, "init", "-q", "-b", "main")
    (repo / "base").write_text("unchanged\n")
    run.git(repo, "add", "base")
    run.git(repo, "commit", "-qm", "base")
    base = run.git(repo, "rev-parse", "HEAD")
    names = list("abc")
    checks = [dict(name=n.upper(), command=f"test -f {n} && grep -qx {n} {n}", preserve=False,
                   paths=[n]) for n in names]
    policy = root / "policy.json"
    save(policy, dict(repository=str(repo), work_paths=names, collective=True, checks=checks))
    worker = root / "worker.sh"
    worker.write_text('''set -eu
case "$(cat)" in
  "Independent assessment "*) echo '["state","state","state"]'; exit ;;
esac
case "$SWARM_WORK_PATHS" in
  '["a"]') sleep 1; echo a > a ;;
  '["b"]') sleep 1; echo b > b ;;
  '["c"]') sleep 2; echo c > c ;;
  *) exit 2 ;;
esac
''')
    args = [binary, "goal", "Complete the three checks", repo, "--execute", "--json",
            "--test", "test -f base", "--jobs", "2", "--policy", policy,
            "--", "sh", worker, "--model", "timing-control"]
    reports = set()
    rows = []
    for iteration in range(3):
        start = time.monotonic()
        proc = subprocess.run(args, cwd=root, env=dict(os.environ, SWARM_HOME=str(home)),
                              capture_output=True, timeout=90)
        elapsed = round(time.monotonic() - start, 3)
        if proc.returncode or b"verified" not in proc.stdout:
            raise RuntimeError(proc.stderr.decode()[-1500:])
        files = set((home / "goals").glob("*/collective.json"))
        report, = files - reports
        reports = files
        data = json.loads(report.read_text())
        if data["first_failed"] or run.git(repo, "rev-parse", "HEAD") != base:
            raise ValueError("a task failed or the source branch changed")
        row = dict(iteration=iteration, seconds=elapsed, order=data["dispatch"])
        print(row, flush=True)
        rows.append(row)
    save(root / "timings.json", rows)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    measure(args.binary.resolve(), args.output.resolve())
