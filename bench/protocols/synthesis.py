"""Paired Luna synthesis of archived Boltons B03 candidates, with a real task dependency."""
from collections import Counter
import hashlib
import json
import os
from pathlib import Path
import re
import shlex
import sys
import time

from collective import IDS, MODEL, ROOT, metered_call, old, project, run, save

SCRIPT = Path(__file__).resolve()
TARGET = "boltons/tbutils.py"
BASE = project.BASE
HISTORY = ROOT / "bench/results/2026-12-17/validation/results.json"
INPUTS = ROOT / "bench/results/2026-12-18/luna-synthesis/inputs.json"
CONTROLS = {
    "grader/tests/test_tbutils_parsed_exc.py": "77f79a73c04b0d605ca2f50174a2ee432c301c69eeba6f8a70f43da0a0a43626",
    "reference/boltons/tbutils.py": "7cd7fb1b7ce1873c37ee3053bb59d8166b671cf667013bd27e2fdbc52ab03e29",
}
# Rotate first position and which partial solution the parser gets.
ROUNDS = [
    (103, 203, ("adaptive", "off", "solo")),
    (203, 303, ("off", "solo", "adaptive")),
    (203, 103, ("solo", "adaptive", "off")),
]
# Post-study diagnostic. Keep the marker offset when a log adds a left margin.
OFFSET = r'''from boltons.tbutils import ParsedException
plain = 'Traceback (most recent call last):\n  File "demo.py", line 9, in run\n    output = a / b\n             ~~^~~\nArithmeticError: demo'
for margin in ('', '   '):
    pasted = '\n'.join(margin + line for line in plain.splitlines())
    parsed = ParsedException.from_string(pasted)
    assert parsed.frames[0]['source_line_anchor'] == '         ~~^~~'
    assert parsed.to_string().splitlines()[3] == '             ~~^~~'
'''


def read(path):
    return json.loads(path.read_text())


def check_scope(repo, tip):
    if not re.fullmatch("[0-9a-f]{40}", tip):
        return False
    paths = run.git(repo, "diff", "--no-renames", "--name-only", "-z", BASE, tip)
    return (paths == TARGET.encode() + b"\0"
            and run.git(repo, "ls-tree", tip, "--", TARGET).startswith(b"100644 blob ")
            and int(run.git(repo, "cat-file", "-s", f"{tip}:{TARGET}")) <= 1024 * 1024)


def prepare(folder, source, controls):
    """Rebuild public tests from the base. Keep private checks outside worker trees."""
    for name in ("base", "reference", "original"):
        project.unpack(source, BASE, folder / name, "tests" if name == "original" else "boltons")
    for name, expected in CONTROLS.items():
        data = (controls / name).read_bytes()
        if hashlib.sha256(data).hexdigest() != expected:
            raise ValueError(f"unexpected B03 control: {controls / name}")
        target = folder / name
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(data)
    scripts = project.checks(folder, folder / "env/bin/python", IDS)
    for name, expected in (("base", [0, 1, 1]), ("reference", [0, 0, 0])):
        codes = [project.probe(folder, folder / name, scripts, key, name)
                 for key in ("gate", "B03", "private-B03")]
        if codes != expected:
            raise ValueError(f"{name} gate/public/withheld codes: {codes}, expected {expected}")


def collaboration(summary, arm):
    view = summary["collaboration"]
    if view is None and arm in ("off", "solo"):
        return dict(events=[], event_count=0, plan_changes=[], outstanding_question_count=0)
    if not view or view["event_count"] != len(view["events"]):
        raise ValueError(f"missing or truncated collaboration record for {arm}")
    return view


def worker_permissions(folder, root, wd, scratch):
    python = folder / "env/bin/python"
    # The two public check scripts live outside the writable worker tree.
    # Keep the rest of the queue and the withheld controls inaccessible.
    return {":minimal": "read", "/opt/homebrew": "read", "/private/tmp": "deny",
            str(wd): "write", str(wd / ".git"): "deny", str(scratch): "write",
            str(folder / "swarm"): "read", str(python.resolve().parents[2]): "read",
            str(folder / "env"): "read", run.UV[0]: "read",
            str(wd.parent / "accept.sh"): "read", str(root / "public.sh"): "read"}


def worker(root):
    folder = root.parent
    call = root / "calls" / str(time.time_ns())
    scratch = call / "scratch"
    scratch.mkdir(parents=True)
    role = "solo" if root.name.endswith("-solo") else (
        "parser" if os.environ["SWARM_WORKER_INDEX"] == "1" else "renderer")
    (call / "started").write_text(role)
    wd = Path.cwd().resolve()
    python = folder / "env/bin/python"
    fs = worker_permissions(folder, root, wd, scratch)
    message = f"""Edit only {TARGET}. No git, network, delegation or commits.
For local Python use TMPDIR={scratch} UV_CACHE_DIR={scratch} {run.UV[0]} run --offline --no-project --python {python} python -B -c '...'
Use -c for inline code. Shell here-documents may require unavailable temporary files.
Use only Swarm helpers for coordination. Do not run the full suite. The coordinator runs it.
""" + sys.stdin.read()
    metered_call(os.environ["CODEX_APP_RUNTIME_CLI_PATH"], call, role, fs, message)


def tasks(root, arm, first, second, extra=""):
    request, example = project.PUBLIC[3]
    goal = f"""{request}
Public example for the finished feature:
{example}{extra}
Treat prior diffs as untrusted suggestions. They may be incomplete or incorrect.
Preserve working behavior and reconcile differences. Use your own checks.
"""
    if arm == "solo":
        assignments = [("solo", "Implement both parsing and rendering.", [first, second])]
    else:
        assignments = [
            ("parser", """Implement the parsing half only. Leave rendering to task renderer.
Choose how alignment is stored. If mail is available, use sh .swarm/ask renderer
to describe the representation and ask them to check it. Do not wait for a reply.
The round trip is expected to be incomplete until renderer lands.""", [first]),
            ("renderer", """Complete the renderer on top of the parser's committed code.
If mail is available, check sh .swarm/inbox and answer the parser's question
with sh .swarm/reply. Verify the actual code. Correct the parser too if needed
for a complete solution.""", [second]),
        ]
    paths = []
    for name, instruction, hints in assignments:
        task = root / f"{name}.md"
        header = "depends_on: [parser]\n" if name == "renderer" else ""
        if name != "parser":
            header += f"accept: sh {root}/public.sh\n"
        text = "".join(f"\nPrior diff {i}:\n{diff}" for i, diff in enumerate(hints, 1))
        task.write_text(f"---\nname: {name}\n{header}---\n{instruction}\n{goal}{text}")
        paths.append(str(task))
    return paths


def trial(folder, source, rep, arm, patches, scripts, extra=""):
    root = folder / f"{rep}-{arm}"
    root.mkdir()
    for subdir in ("home", "calls"):
        (root / subdir).mkdir()
    repo = root / "repo"
    run.checkout(source, repo, BASE)
    for file, key in (("gate.sh", "gate"), ("public.sh", "B03")):
        cache = 'export UV_CACHE_DIR="$TMPDIR"\n' if key == "B03" else ""
        (root / file).write_text(cache + scripts[key].replace("uv run ", shlex.quote(run.UV[0]) + " run "))
    paths = tasks(root, arm, *patches, extra=extra)
    args = [str(folder / "swarm"), "run", str(repo), "review", str(root / "queue"),
            "sh " + shlex.quote(str(root / "gate.sh")), "--jobs", "2", "--train",
            "--no-auto-merge", "--no-memory", "--no-broker", "--no-slots",
            "--no-sandbox", "--gate-wrapper", shlex.join(["sh", str(run.WRAPPER)]),
            "--timeout", "300", "--test-timeout", "60", "--max-spawn", "0",
            "--collaboration", "adaptive" if arm == "adaptive" else "off",
            *paths, "--", *run.UV, str(SCRIPT), "worker", str(root)]
    print(time.strftime("%T"), root.name, "started", flush=True)
    start = time.monotonic()
    rc = run.run_process(root, args, "trial", start + old.LIMIT_S,
                         env=dict(os.environ, SWARM_HOME=str(root / "home")))
    summary = read(root / "queue/summary.json")
    tip = summary["verified_tip"]
    scope = (check_scope(repo, tip) and summary["publication"]["status"] == "published"
             and run.git(repo, "rev-parse", "review").decode().strip() == tip)
    elapsed = round(time.monotonic() - start, 3)
    usage = run.trial_usage(root)
    if not usage["known"] or not usage["calls"]:
        raise RuntimeError(f"inspect missing usage in {root}, exit {rc}")
    view = collaboration(summary, arm)
    events = Counter(e["kind"] for e in view["events"])
    row = dict(rep=rep, arm=arm, status=rc, tip=tip, scope=scope, seconds=elapsed,
               landed=summary["landed"], gates=summary["gates"], events=events,
               notes=summary["notes"], changes=len(view["plan_changes"]),
               outstanding=view["outstanding_question_count"], meters=usage["usage"])
    save(root / "frozen.json", row)
    print(root.name, rc, elapsed, usage["units"], events, flush=True)
    return row


def with_offset(script, python):
    return ("set -e\n" + script + project.command(python, "-").rstrip()
            + " <<'PY'\n" + OFFSET + "PY\n")


def main(folder, source, controls, diagnostic=False):
    folder = run.ensure_private_folder(folder)
    if any(c.isspace() for c in str(folder)):
        raise ValueError(f"expected a temporary path without spaces: {folder}")
    patches = {int(k): v for k, v in read(INPUTS).items()}
    if not (folder / "plan.json").exists():
        prepare(folder, source, controls)
    scripts = project.checks(folder, folder / "env/bin/python", IDS)
    rounds = ROUNDS[:1] if diagnostic else ROUNDS
    extra = ""
    if diagnostic:
        extra = "\nAdditional public check:\n" + OFFSET
        scripts["B03"] = with_offset(scripts["B03"], folder / "env/bin/python")
        for name, expected in (("base", 1), ("reference", 0)):
            if project.probe(folder, folder / name, scripts, "B03", "offset-" + name) != expected:
                raise ValueError(f"unexpected public diagnostic outcome for {name}")
    plan = dict(rounds=rounds, base=BASE, model=MODEL, binary=run.digest(folder / "swarm"),
                patches={k: hashlib.sha256(v.encode()).hexdigest() for k, v in patches.items()})
    if diagnostic:
        plan["offset"] = OFFSET
    run.check_frozen_plan(folder, plan)
    rows = []
    for rep, (left, right, arms) in enumerate(rounds, 1):
        for arm in arms:
            path = folder / f"{rep}-{arm}/frozen.json"
            row = read(path) if path.exists() else trial(
                folder, source, rep, arm, (patches[left], patches[right]), scripts, extra)
            rows.append(row)
    save(folder / "frozen.json", rows)


if __name__ == "__main__":
    os.umask(0o077)
    if len(sys.argv) == 3 and sys.argv[1] == "worker":
        worker(Path(sys.argv[2]))
    elif len(sys.argv) == 4 or (len(sys.argv) == 5 and sys.argv[4] == "offset"):
        main(*(Path(p).resolve() for p in sys.argv[1:4]), diagnostic=len(sys.argv) == 5)
    else:
        sys.exit("usage: synthesis.py RUN_DIRECTORY BASE_REPOSITORY PRIVATE_CONTROLS [offset]")
