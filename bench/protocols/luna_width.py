"""Measure actual parallel Luna sessions on one pinned 20-issue Boltons backlog."""
from collections import Counter
import json
import os
from pathlib import Path
import re
import shlex
import shutil
import sys
import time

from collective import MODEL, ROOT, metered_call, project, run, save
from synthesis import worker_permissions

SCRIPT = Path(__file__).resolve()
BASE = project.BASE
IDS = tuple(range(1, 21))
CONTROL_MAP = json.loads((ROOT / "bench/results/2026-12-16/backlog/controls.json").read_text())
PATHS = {i: CONTROL_MAP[project.key(i)]["paths"] for i in IDS}
ORDER = (3, 10, 1, 20, 5)
PLAN = [(rep, n) for rep, order in enumerate((ORDER, ORDER[::-1]), 1) for n in order]
SOLO_CHECK = [(3, 1), (4, 1)]
# The same three prompts under a one-slot scheduler. The second field
# identifies the partition, while jobs specifies the concurrency limit.
SERIAL_CHECK = [(3, 3), (4, 3)]
# Keep related edits together where possible. At 20, different issues in one file
# deliberately become separate concurrent submissions to the real merge queue.
GROUPS = {
    1: [list(IDS)],
    3: [[18, 2, 4, 17, 9, 16], [3, 6, 8, 15, 13, 19, 20], [5, 1, 7, 14, 10, 11, 12]],
    5: [[18, 2, 9, 16], [3, 4, 17, 13], [5, 8, 15, 20], [6, 10, 11, 12], [1, 7, 14, 19]],
    10: [[18], [3, 19], [5, 2], [6, 13], [1, 7, 14], [8, 15], [9, 16], [11, 12], [4, 17], [10, 20]],
    20: [[i] for i in IDS],
}
WORKER_LIMIT = 360
TRIAL_LIMIT = 480


def read(path):
    return json.loads(path.read_text())


def checks(folder):
    return project.checks(folder, folder / "env/bin/python", IDS)


def prepare(folder, source, controls):
    for name in ("base", "reference", "original"):
        project.unpack(source, BASE, folder / name, "tests" if name == "original" else "boltons")
    for path in sorted({p for files in PATHS.values() for p in files}):
        shutil.copyfile(controls / "reference" / path, folder / "reference" / path)
    shutil.copytree(controls / "grader", folder / "grader")
    scripts = checks(folder)
    results = {}
    for name, expected in (("base", 1), ("reference", 0)):
        codes = {}
        for key in ["gate", *(k for k in scripts if k != "gate")]:
            codes[key] = project.probe(folder, folder / name, scripts, key, name)
            if codes[key] != (0 if key == "gate" else expected):
                raise ValueError(f"unexpected {name} {key} status {codes[key]}")
        print(name, "qualified", len(codes), flush=True)
        results[name] = codes
    save(folder / "controls.json", results)


def paths(issues):
    return sorted({p for i in issues for p in PATHS[i]})


def worker(root):
    folder = root.parent
    index = int(os.environ["SWARM_WORKER_INDEX"])
    call = root / "calls" / f"{index:02}"
    scratch = call / "scratch"
    scratch.mkdir(parents=True)
    (call / "started").write_text(str(index))
    wd = Path.cwd().resolve()
    fs = worker_permissions(folder, root, wd, scratch)
    python = folder / "env/bin/python"
    message = f"""Implement all of your assigned issues. Edit only the listed Python modules.
Work independently in your private checkout. If an edit overlaps a peer's work, you may
use task mail to share relevant discoveries. No git, network, delegation or commits.
Use sh {root}/public.sh B01 B02 (substitute your assigned IDs) to run examples.
Use TMPDIR={scratch} UV_CACHE_DIR={scratch} {run.UV[0]} run --offline --no-project --python {python} python -B -c '...' for inline Python.
Avoid shell heredocs. Check your work and fix failures. The coordinator runs the project suite.
""" + sys.stdin.read()
    start = time.monotonic_ns()
    try:
        metered_call(os.environ["CODEX_APP_RUNTIME_CLI_PATH"], call, "worker", fs, message)
    finally:
        save(call / "interval.json", [start, time.monotonic_ns()])


def write_tasks(root, n, scripts):
    tasks = []
    cases = []
    for i in IDS:
        key = project.key(i)
        # Isolate failures and give every assigned example a chance to run.
        cases.append(f"{key}) (\n{scripts[key]}\n) || failed=1 ;;")
    public = """export UV_CACHE_DIR="$PWD/.swarm/tmp" TMPDIR="$PWD/.swarm/tmp"
mkdir -p "$TMPDIR"
failed=0
for issue do
echo "$issue"
case "$issue" in
""" + "\n".join(cases) + """
*) echo "unknown issue $issue" >&2; exit 2 ;;
esac
done
exit "$failed"
"""
    (root / "public.sh").write_text(public.replace("uv run ", shlex.quote(run.UV[0]) + " run "))
    for index, group in enumerate(GROUPS[n], 1):
        file = root / f"part-{index}.md"
        body = [f"---\nname: part-{index}\n---", "Resolve these Boltons issues. Preserve existing behavior."]
        for i in group:
            request, example = project.PUBLIC[i]
            body.append(f"{project.key(i)} ({', '.join(PATHS[i])}) {request}\nPublic example:\n{example}")
        file.write_text("\n\n".join(body) + "\n")
        tasks.append(str(file))
    return tasks


def freeze(root, rep, n, rc, start, elapsed, jobs=None):
    summary = read(root / "queue/summary.json")
    repo = root / "repo"
    tip = summary["verified_tip"]
    if not re.fullmatch("[0-9a-f]{40}", tip):
        raise ValueError(f"invalid verified tip for {root}")
    if run.git(repo, "rev-parse", "review").decode().strip() != tip:
        raise ValueError(f"review ref mismatch for {root}")
    changed = run.git(repo, "diff", "--no-renames", "--name-only", "-z", BASE, tip).decode().split("\0")[:-1]
    if not set(changed) <= set(paths(IDS)):
        raise ValueError(f"unexpected changes in {root}: {changed}")
    blobs = {}
    for path in changed:
        if (not run.git(repo, "ls-tree", tip, "--", path).startswith(b"100644 blob ")
                or int(run.git(repo, "cat-file", "-s", tip + ":" + path)) > 1024 * 1024):
            raise ValueError(f"invalid blob {path} at {tip}")
        blobs[path] = run.git(repo, "rev-parse", tip + ":" + path).decode().strip()
    calls = []
    for index in range(1, n + 1):
        call = root / "calls" / f"{index:02}"
        meter = read(call / "meter.json") if (call / "meter.json").exists() else None
        interval = read(call / "interval.json") if (call / "interval.json").exists() else None
        times = [round((v - start) / 1e9, 4) for v in interval] if interval else None
        calls.append(dict(worker=index, interval=times, meter=meter))
    view = summary["collaboration"]
    if view["event_count"] != len(view["events"]):
        raise ValueError(f"truncated communication events in {root}")
    stats = {k: summary[k] for k in ("landed", "submitted", "gates", "conflicts", "rejected",
                                      "notes", "repaired", "wall_s", "agent_s_total", "interrupted")}
    events = Counter(e["kind"] for e in view["events"])
    row = dict(rep=rep, width=n, seconds=elapsed, status=rc, tip=tip, blobs=blobs, calls=calls,
               queue=stats, events=events)
    if jobs is not None:
        row["jobs"] = jobs
    save(root / "frozen.json", row)
    print(root.name, rc, elapsed, "landed", stats["landed"], "metered",
          sum(bool(c["meter"] and c["meter"]["known"]) for c in calls), flush=True)
    return row


def trial(folder, source, rep, n, jobs=None):
    root = folder / f"r{rep}-n{n}"
    if (root / "frozen.json").exists():
        row = read(root / "frozen.json")
        if row.get("jobs", n) != (jobs or n):
            raise ValueError(f"concurrency mismatch in {root}")
        return row
    root.mkdir()
    for name in ("home", "calls"):
        (root / name).mkdir()
    repo = root / "repo"
    run.checkout(source, repo, BASE)
    scripts = checks(folder)
    tasks = write_tasks(root, n, scripts)
    gate = root / "gate.sh"
    gate.write_text(scripts["gate"].replace("uv run ", shlex.quote(run.UV[0]) + " run "))
    args = [str(folder / "swarm"), "run", str(repo), "review", str(root / "queue"),
            "sh " + shlex.quote(str(gate)), "--jobs", str(jobs or n), "--train",
            "--no-auto-merge", "--no-memory", "--no-broker", "--no-slots", "--no-governor",
            "--no-sandbox", "--gate-wrapper", shlex.join(["sh", str(run.WRAPPER)]),
            "--timeout", str(WORKER_LIMIT), "--test-timeout", "60", "--max-spawn", "0",
            "--collaboration", "messages", *tasks, "--", *run.UV, str(SCRIPT), "worker", str(root)]
    print(time.strftime("%T"), root.name, "started", flush=True)
    start = time.monotonic_ns()
    rc = run.run_process(root, args, "trial", start / 1e9 + TRIAL_LIMIT,
                         env=dict(os.environ, SWARM_HOME=str(root / "home")))
    elapsed = round((time.monotonic_ns() - start) / 1e9, 4)
    return freeze(root, rep, n, rc, start, elapsed, jobs)


def main(folder, source, controls, mode=None):
    folder = run.ensure_private_folder(folder)
    if not (folder / "controls.json").exists():
        prepare(folder, source, controls)
    plan = dict(base=BASE, groups=GROUPS, order=PLAN, model=MODEL, effort="medium",
                binary=run.digest(folder / "swarm"), worker_limit=WORKER_LIMIT, trial_limit=TRIAL_LIMIT,
                controls=read(folder / "controls.json"),
                grader={str(p.relative_to(folder)): run.digest(p) for p in sorted((folder / "grader/tests").glob("*.py"))})
    run.check_frozen_plan(folder, plan)
    if mode == "serial-check":
        if not (folder / "frozen.json").is_file():
            raise ValueError("freeze both complete rounds before the scheduling control")
        save(folder / "serial-plan.json", dict(order=SERIAL_CHECK, jobs=1))
        save(folder / "serial.json", [trial(folder, source, rep, n, jobs=1) for rep, n in SERIAL_CHECK])
        return
    if mode == "solo-check":
        if not (folder / "frozen.json").is_file():
            raise ValueError("freeze both complete rounds before the supplemental solo runs")
        save(folder / "solo-plan.json", SOLO_CHECK)
        save(folder / "solo.json", [trial(folder, source, rep, n) for rep, n in SOLO_CHECK])
        return
    rows = [trial(folder, source, rep, n) for rep, n in PLAN]
    save(folder / "frozen.json", rows)


if __name__ == "__main__":
    os.umask(0o077)
    if len(sys.argv) == 3 and sys.argv[1] == "worker":
        worker(Path(sys.argv[2]))
    elif len(sys.argv) == 4 or (len(sys.argv) == 5 and sys.argv[4] in ("solo-check", "serial-check")):
        main(*(Path(p).resolve() for p in sys.argv[1:4]), mode=sys.argv[4] if len(sys.argv) == 5 else None)
    else:
        sys.exit("usage: luna_width.py RUN_DIRECTORY BASE_REPOSITORY PRIVATE_CONTROLS [solo-check|serial-check]")
