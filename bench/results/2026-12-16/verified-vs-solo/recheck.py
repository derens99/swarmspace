"""Replay the stopped reviews up to the original error, then use live Codex."""
import hashlib
import json
import os
from pathlib import Path
import sys

from compare import BASE, make_goal, parse_cell, run
from retry import SCRIPT

# Same fixed-patch worker as the compiler replay. Intercept the original
# responses once. Thereafter delegate to the unchanged live runner.
REPLAY = '''    import subprocess
    message = sys.stdin.buffer.read()
    answers = json.loads((root.parent / "answers.json").read_text())
    for role, prefix in [("designer", b"Swarmspace case designer"), ("reviewer", b"Swarmspace independent reviewer")]:
        marker = root / ("played-" + role)
        if message.startswith(prefix) and role in answers and not marker.exists():
            marker.touch(exist_ok=False)
            print(answers[role])
            sys.exit(0)
    cmd = [sys.executable, "-B", str(Path(__file__).with_name("run.py")), *sys.argv[1:]]
    sys.exit(subprocess.run(cmd, input=message).returncode)
'''


def main(source, dest, binary):
    os.umask(0o077)
    dest = Path(dest).resolve()
    dest.mkdir(mode=0o700, parents=True)
    harness, wrapper = run.snapshot_harness(dest)
    runner = harness / "model_matrix/recheck.py"
    lines = SCRIPT.splitlines(keepends=True)
    runner.write_text("".join(REPLAY if line.startswith("    os.execv(") else line for line in lines))
    binary = Path(binary).resolve()
    rows = []
    for old in json.loads((Path(source) / "rows.json").read_text()):
        if old["arm"] != "team" or old["pair"] not in ("W4", "W5", "R1") or old["claimed"]:
            continue
        key, base = old["pair"], old["base"]
        root = Path(old["root"])
        work = dest / key
        work.mkdir()
        goal = make_goal(work) if key == "R1" else run.LIVE_GOALS[key]
        assert base == (BASE if key == "R1" else run.LIVE_BASES[goal.source])
        answers = {}
        for call in sorted((root / "calls").iterdir()):
            role = (call / "started").read_text()
            if role in ("designer", "reviewer"):
                answers[role] = (call / "last").read_text()
        files = {}
        for name in goal.files:
            content = run.git(root / "repo", "show", old["tip"] + ":" + name)
            initial = run.git(run.REPO_ROOT, "show", base + ":" + name)
            files[name] = dict(base=hashlib.sha256(initial).hexdigest(), body=content.decode())
        run.save_json(work / "patch.json", files)
        run.save_json(work / "answers.json", answers)
        row = run.run_autonomy_trial(
            work, parse_cell("codex:gpt-6-luna@medium"), key, 1, "team", goal, run.REPO_ROOT,
            base, binary, runner, wrapper, os.environ["CODEX_APP_RUNTIME_CLI_PATH"], {},
            recommended_tier="medium", dry_run=False, rehearse=None, mutation_budget=8,
            mutation_min_kill=80, skip_mutation=True, auto_route=True, independent_review=True)
        new = Path(row["root"])
        assert "retrying this stage once" in (new / "goal.err").read_text()
        assert all((new / ("played-" + r)).exists() for r in answers)
        proof, = (new / "home/goals").glob("*/run/goal-checks.json")
        first = json.loads(proof.read_text())["commit"]
        assert run.git(new / "repo", "diff", base, first) == (root / "submission.diff").read_bytes()
        rows.append(dict(row, variant="evidence retry", binary=run.digest(binary)))
        run.save_json(dest / "rows.json", rows)


if __name__ == "__main__":
    main(*sys.argv[1:])
