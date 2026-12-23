"""Compare live recovery on identical failed patches. No independent review here."""
import hashlib
import json
import os
from pathlib import Path
import sys

from compare import HERE, parse_cell, run

# Put a known failed submission in a fresh checkout on the first call only.
# No tests, hidden results, exception text or hints go to the live adapter.
SCRIPT = '''import hashlib
import json
import os
import sys
from pathlib import Path

root = Path(sys.argv[-1])
flag = root / "injected"
if flag.exists():
    os.execv(sys.executable, [sys.executable, "-B", str(Path(__file__).with_name("run.py")), *sys.argv[1:]])
sys.stdin.buffer.read()
files = json.loads((root.parent / "patch.json").read_text())
if set(files) != set(json.loads(os.environ["SWARM_WORK_PATHS"])):
    sys.exit("incorrect retry scope")
for name, data in files.items():
    fd = os.open(name, os.O_RDWR | os.O_NOFOLLOW)
    with os.fdopen(fd,"rb+") as f:
        if hashlib.sha256(f.read()).hexdigest() != data["base"]:
            sys.exit("incorrect base")
        f.seek(0)
        f.write(data["body"].encode())
        f.truncate()
flag.touch(exist_ok=False)
print("DONE")
'''


def patch(key):
    fixture = json.loads((HERE / "failures.json").read_text())[key]
    goal = run.LIVE_GOALS[key]
    result = {}
    for name in goal.files:
        edit = fixture["files"][name]
        base = run.git(run.REPO_ROOT, "show", run.LIVE_BASES[goal.source] + ":" + name)
        lines = base.decode().splitlines(keepends=True)
        for i, j, body in reversed(edit["insertions"]):
            lines[i:j] = [body]
        body = "".join(lines)
        if hashlib.sha256(body.encode()).hexdigest() != edit["sha256"]:
            raise ValueError(f"{key} {name} does not reproduce {fixture['commit']}")
        result[name] = {"base": hashlib.sha256(base).hexdigest(), "body": body}
    return result


def main(dest, before, after):
    os.umask(0o077)
    dest = Path(dest).resolve()
    dest.mkdir(mode=0o700, parents=True)
    harness, wrapper = run.snapshot_harness(dest)
    runner = harness / "model_matrix/retry_case.py"
    runner.write_text(SCRIPT)
    binaries = {"before": Path(before).resolve(), "after": Path(after).resolve()}
    rows = []
    for key, mode in [("W5", "before"), ("W5", "after"), ("W6", "after"), ("W6", "before")]:
        work = dest / (key + "-" + mode)
        work.mkdir()
        run.save_json(work / "patch.json", patch(key))
        goal = run.LIVE_GOALS[key]
        row = run.run_autonomy_trial(
            work, parse_cell("codex:gpt-6-luna@medium"), key, 1, "team", goal, run.REPO_ROOT,
            run.LIVE_BASES[goal.source], binaries[mode], runner, wrapper,
            os.environ["CODEX_APP_RUNTIME_CLI_PATH"], {}, recommended_tier="medium", dry_run=False,
            rehearse=None, mutation_budget=8, mutation_min_kill=80, skip_mutation=True, auto_route=True)
        root = Path(row["root"])
        if not (root / "injected").exists() or row["actions"][0] != "resume_pending":
            raise RuntimeError(f"{key} {mode} did not exercise the failed gate")
        rows.append(dict(row, variant=mode, binary=run.digest(binaries[mode])))
        run.save_json(dest / "rows.json", rows)


if __name__ == "__main__":
    main(*sys.argv[1:])
