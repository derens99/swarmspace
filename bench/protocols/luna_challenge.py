"""Equal-budget ordinary Luna and generated counterexample trials on Boltons."""
import json
import os
from pathlib import Path
import shlex
import sys
import time

from collective import MODEL, metered_call, old, project, run, save
from luna_width import BASE, PATHS, read
from synthesis import worker_permissions

SCRIPT = Path(__file__).resolve()
PROBE = SCRIPT.with_name("challenge_probe.py")
DOMAINS = {
    3: ([12, 18, 3, 2, 1], "left margin, anchor offset, marker (caret/mixed/double/absent), "
        "outer frame (none/no source/source), bytes flag. Check anchor storage and normalized rendering."),
    5: ([3, 3, 23, 59, 1, 1], "US zone east to west, date (March gap/November repeat/January/July), "
        "hour, minute, fold, UTC conversion flag. Compare local and converted times with zoneinfo."),
    18: ([2, 12, 3, 1, 16], "mode (binary/buffered binary/text), repeat count, "
         "symbol (ASCII/accent/emoji/mixed), tiny rollover threshold flag, text seek distance back. "
         "Check counts, position and contents."),
}
ORDER = [(3, "ordinary"), (3, "challenge"), (5, "challenge"), (5, "ordinary"),
         (18, "ordinary"), (18, "challenge")]


def worker(root):
    message = sys.stdin.read()
    role = message.split()[1].rstrip(".")
    call = root / "calls" / role
    scratch = call / "scratch"
    scratch.mkdir(parents=True)
    (call / "started").write_text(role)
    wd = Path.cwd().resolve()
    folder = root.parent
    fs = worker_permissions(folder, root, wd, scratch)
    if role == "properties":
        fs[str(wd)] = "read"
    message += f"""
For Python use TMPDIR={scratch} UV_CACHE_DIR={scratch} {run.UV[0]} run --offline --no-project --python {folder}/env/bin/python python -B -c '...'
Do not run the full suite. The coordinator handles it.
"""
    metered_call(os.environ["CODEX_APP_RUNTIME_CLI_PATH"], call, role, fs, message)


def trial(folder, source, i, arm, scripts, *, domains=DOMAINS, probe=PROBE):
    key = project.key(i)
    root = folder / f"{key}-{arm}"
    if (root / "frozen.json").exists():
        return read(root / "frozen.json")
    root.mkdir()
    (root / "home").mkdir()
    repo = root / "repo"
    run.checkout(source, repo, BASE)
    gate = root / "gate.sh"
    gate.write_text("set -e\n" + scripts["gate"] + scripts[key])
    task, example = project.PUBLIC[i]
    path = PATHS[i][0] if len(PATHS[i]) == 1 else PATHS[i]
    policy = dict(repository=str(repo), mode=arm, task=task + " Public example (escaped): " + json.dumps(example),
                  path=path, gate=shlex.join(["sh", str(gate)]),
                  wrapper=shlex.join(["sh", str(run.WRAPPER)]))
    if arm == "challenge":
        limits, domain = domains[i]
        policy.update(max=limits, domain=domain + " Normalized observation is ok when behavior matches.",
                      probe='PYTHONPATH="$PWD" ' + shlex.join([run.UV[0], "run", "--offline", "--no-project",
                             "--python", str(folder / "env/bin/python"), "python", "-B", str(probe), str(i)]))
    save(root / "policy.json", policy)
    args = [str(folder / "swarm"), "challenge", str(repo), str(root / "policy.json"),
            str(root / "out"), "--", *run.UV, str(SCRIPT), "worker", str(root)]
    print(time.strftime("%T"), root.name, "started", flush=True)
    start = time.monotonic()
    rc = run.run_process(root, args, "trial", start + old.LIMIT_S,
                         env=dict(os.environ, SWARM_HOME=str(root / "home")))
    seconds = round(time.monotonic() - start, 3)
    usage = run.trial_usage(root)
    if not (root / "out/summary.json").is_file():
        save(root / "interrupted.json", dict(issue=i, arm=arm, seconds=seconds, usage=usage, status=rc))
        raise RuntimeError(f"trial {root} stopped with status {rc}, inspect trial.err")
    summary = read(root / "out/summary.json")
    if (summary["base"] != BASE or summary["path"] != path or rc != int(not summary["accepted"])
            or usage["calls"] != 4 or not usage["known"]):
        raise ValueError(f"inspect trial {root} status {rc} usage {usage}")
    row = dict(issue=i, arm=arm, seconds=seconds, usage=usage, summary=summary,
               budget=seconds <= old.LIMIT_S and usage["units"] <= old.LIMIT_UNITS)
    save(root / "frozen.json", row)
    print(root.name, seconds, usage["units"], summary["selected"], summary["accepted"], flush=True)
    return row


def main(folder, source, controls):
    folder = run.ensure_private_folder(folder)
    os.environ["UV_CACHE_DIR"] = str(folder / "cache")
    scripts = project.checks(controls, folder / "env/bin/python", list(DOMAINS))
    run.check_frozen_plan(folder, dict(base=BASE, order=ORDER, model=MODEL, effort="medium",
                          limits=[old.LIMIT_S, old.LIMIT_UNITS], binary=run.digest(folder / "swarm"),
                          adapter=run.digest(PROBE), domains=DOMAINS))
    rows = [trial(folder, source, i, arm, scripts) for i, arm in ORDER]
    save(folder / "frozen.json", rows)


if __name__ == "__main__":
    os.umask(0o077)
    if sys.argv[1] == "worker":
        worker(Path(sys.argv[2]))
    else:
        main(*(Path(p).resolve() for p in sys.argv[1:]))
