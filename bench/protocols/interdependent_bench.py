r"""Measure a three-worker invoice pipeline with and without Swarm task mail.

Example (from the repository root, with an already built binary)
  uv run --offline --no-project python -B bench/protocols/interdependent_bench.py \
    --swarm-bin target/debug/swarm --n 3 --output invoices.json

Each pair uses fresh local repositories and identical private task inputs.
The producer chooses a wire key, the reducer chooses a total key, and the
renderer needs the reducer's key. With mail off, readers retain legacy keys.
The queue gate checks syntax only. After publication, hidden invoices exercise
the three modules together. Success requires both acknowledged handoffs and
passing invoices with mail, plus two broken links in the landed control.
This tests scripted coordination, not agent quality or speedup. No model,
network, build or existing project checkout is needed.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shlex
import shutil
import subprocess
import sys
import tempfile
import time

SCRIPT = Path(__file__).resolve()
UV = ["uv", "run", "--offline", "--no-project", "--no-cache", "python", "-B"]
ROLES = ("producer", "reducer", "renderer")
REF = "refs/heads/integration/invoices"
KEY = r"[a-z][a-z0-9_]{0,31}"
BODIES = {
    "producer": """def produce(lines):
    return [{OUTPUT: price * count} for price, count in lines]
""",
    "reducer": """def reduce_invoice(rows):
    return {OUTPUT: sum(row[INPUT] for row in rows)}
""",
    "renderer": """def render(invoice):
    cents = invoice[INPUT]
    sign = '-' if cents < 0 else ''
    dollars, change = divmod(abs(cents), 100)
    return f'{sign}${dollars}.{change:02d}'
""",
}
GATE = """
import os, stat
for path in ('producer.py', 'reducer.py', 'renderer.py'):
    try:
        fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    except FileNotFoundError:
        continue
    with os.fdopen(fd, 'rb') as stream:
        info = os.fstat(fd)
        if not stat.S_ISREG(info.st_mode) or info.st_size > 4096:
            raise ValueError(path)
        compile(stream.read(4097), path, 'exec')
"""


def module(role, incoming, outgoing):
    return f"INPUT = {incoming!r}\nOUTPUT = {outgoing!r}\n" + BODIES[role]


def mail(helper, *args):
    return subprocess.check_output(["sh", ".swarm/" + helper, *args],
                                   text=True, timeout=10)


def receive():
    deadline = time.monotonic() + 30
    while time.monotonic() < deadline:
        match = re.search(rf"^- (\d+) question from [^:\n]+: use ({KEY})$",
                          mail("inbox"), re.MULTILINE)
        if match:
            mail("ack", match[1])
            return match[2]
        time.sleep(0.1)
    raise TimeoutError("missing upstream field in .swarm/inbox")


def worker(mode):
    role, outgoing = re.search(
        rf"^INVOICE (producer|reducer|renderer) ({KEY})$", sys.stdin.read(), re.MULTILINE
    ).groups()
    incoming = {"producer": "unused", "reducer": "amount", "renderer": "total"}[role]
    if mode == "messages":
        if role != "producer":
            incoming = receive()
        if role != "renderer":
            mail("ask", "reducer" if role == "producer" else "renderer", "use " + outgoing)
    with open(role + ".py", "x") as stream:
        stream.write(module(role, incoming, outgoing))


def contracts(rep):
    return [prefix + hashlib.sha256(f"{prefix}{rep}".encode()).hexdigest()[:12]
            for prefix in ("line_", "sum_")]


def holdouts(files, keys):
    # Only run exact, trusted templates with validated literal substitutions.
    modules = {}
    fields = {}
    for role in ROLES:
        source = files[role]
        match = re.match(rf"INPUT = '({KEY})'\nOUTPUT = '({KEY})'\n", source)
        if not match or source != module(role, *match.groups()):
            raise ValueError(f"unexpected published {role}.py")
        fields[role] = match.groups()
        # Each function must retain its own module's INPUT and OUTPUT globals.
        modules[role] = {}
        exec(module(role, *match.groups()), modules[role])
    checks = {
        "producer_contract": fields["producer"][1] == keys[0],
        "reducer_contract": fields["reducer"][1] == keys[1],
        "line_link": fields["producer"][1] == fields["reducer"][0],
        "total_link": fields["reducer"][1] == fields["renderer"][0],
    }
    for name, lines, expected in [
        ("mixed", [(199, 3), (8, 2), (-10, 1)], "$6.03"),
        ("refund", [(-7, 2), (3, 3)], "-$0.05"),
        ("large", [(10000000000000001, 2)], "$200000000000000.02"),
        ("empty", [], "$0.00"),
    ]:
        try:
            rows = modules["producer"]["produce"](lines)
            invoice = modules["reducer"]["reduce_invoice"](rows)
            checks[name] = modules["renderer"]["render"](invoice) == expected
        except KeyError:
            checks[name] = False
    return checks


def coordinated(events):
    questions = [e for e in events if e["kind"] == "question"]
    if len(questions) != 2:
        return False
    first, second = questions
    chain = [first["task_id"], first["recipient_id"], second["recipient_id"]]
    return (chain == ["agent-1", "agent-2", "agent-3"] and second["task_id"] == chain[1]
            and all(any(e["kind"] == "acknowledgement" and e["message_id"] == q["id"]
                        and e["task_id"] == q["recipient_id"] for e in events)
                    for q in questions))


def git(repo, env, *args):
    return subprocess.check_output(
        ["git", "-c", "core.hooksPath=/dev/null", "-c", "core.fsmonitor=false",
         "-c", "commit.gpgsign=false", "-c", "user.name=Benchmark",
         "-c", "user.email=benchmark@localhost", *args],
        cwd=repo, env=env, text=True, timeout=15)


def published(repo, env, tip):
    if (not re.fullmatch(r"[0-9a-f]{40}(?:[0-9a-f]{24})?", tip)
            or git(repo, env, "rev-parse", "--verify", REF).strip() != tip):
        raise ValueError(f"{REF} differs from verified_tip {tip!r}")
    files = {}
    for role in ROLES:
        path = role + ".py"
        entry = git(repo, env, "ls-tree", tip, "--", path)
        spec = f"{tip}:{path}"
        if not entry.startswith("100644 blob ") or int(git(repo, env, "cat-file", "-s", spec)) > 4096:
            raise ValueError(f"missing or invalid {spec}")
        files[role] = git(repo, env, "cat-file", "blob", spec)
    return files


def trial(root, swarm, rep, mode):
    env = {k: v for k, v in os.environ.items() if not k.startswith(("SWARM_", "GIT_"))}
    env.update(SWARM_HOME=str(root / "home"), GIT_CONFIG_NOSYSTEM="1",
               GIT_CONFIG_GLOBAL=os.devnull, UV_OFFLINE="1")
    repo = root / "repo"
    repo.mkdir()
    git(repo, env, "init", "-q", "-b", "main")
    git(repo, env, "commit", "--allow-empty", "-qm", "invoice fixture")
    keys = contracts(rep)
    tasks = []
    for role, key in zip(ROLES, [*keys, "unused"]):
        path = root / (role + ".md")
        path.write_text(f"---\nname: {role}\npaths: [{role}.py]\n---\nINVOICE {role} {key}\n")
        tasks.append(str(path))
    run = root / "run"
    gate = root / "gate.py"
    gate.write_text(GATE)
    command = [swarm, "run", str(repo), REF.removeprefix("refs/heads/"), str(run),
               shlex.join([*UV, str(gate)]), "--jobs", "3", "--timeout", "60",
               "--no-auto-merge", "--no-memory", "--no-slots", "--no-broker",
               "--no-governor", "--collaboration", mode, *tasks,
               "--", *UV, str(SCRIPT), "--worker", mode]
    result = subprocess.run(command, cwd=root, env=env, capture_output=True,
                            text=True, timeout=150)
    if result.returncode:
        raise RuntimeError(f"swarm exited {result.returncode}: " +
                           (result.stdout + result.stderr)[-2000:])
    summary = json.loads((run / "summary.json").read_text())
    tip = summary["verified_tip"]
    files = published(repo, env, tip)
    checks = holdouts(files, keys)
    events = (summary.get("collaboration") or {}).get("events", [])
    mail_events = [e for e in events if e["kind"] in ("question", "acknowledgement", "reply")]
    if mode == "messages":
        ok = coordinated(mail_events) and all(checks.values())
    else:
        ok = (not mail_events and checks["producer_contract"] and checks["reducer_contract"]
              and not any(checks[k] for k in ("line_link", "total_link", "mixed", "refund", "large", "empty")))
    return dict(verified_tip=tip, landed=summary["landed"], gates=summary["gates"],
                events=mail_events, checks=checks, files=files,
                passed=ok and summary["landed"] == 3 and summary["gates"] > 0)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--swarm-bin", default="swarm", help="local swarm executable")
    parser.add_argument("-n", "--n", "--reps", type=int, default=3, help="paired repetitions (default 3)")
    parser.add_argument("--output", type=Path, default=Path("interdependent.json"),
                        help="JSON archive replaced after each trial")
    args = parser.parse_args()
    binary = shutil.which(args.swarm_bin)
    if not binary or args.n < 1:
        parser.error("--swarm-bin must be executable and --n must be positive")
    binary = str(Path(binary).resolve())
    args.output.parent.mkdir(parents=True, exist_ok=True)
    trials = []
    report = dict(version=1, swarm=binary, n=args.n, branch=REF, trials=trials)
    for rep in range(1, args.n + 1):
        for mode in ("messages", "off"):
            start = time.monotonic()
            try:
                with tempfile.TemporaryDirectory() as directory:
                    row = trial(Path(directory).resolve(), binary, rep, mode)
            except (OSError, subprocess.SubprocessError, RuntimeError, ValueError, LookupError, TypeError) as exc:
                row = dict(passed=False, error=str(exc))
            row.update(rep=rep, mode=mode, elapsed_s=round(time.monotonic() - start, 3))
            trials.append(row)
            report["passed"] = len(trials) == 2 * args.n and all(t["passed"] for t in trials)
            with tempfile.NamedTemporaryFile("w", dir=args.output.parent, delete=False) as stream:
                json.dump(report, stream, indent=2)
                stream.write("\n")
            os.replace(stream.name, args.output)
            print(rep, mode, "PASS" if row["passed"] else "FAIL", row.get("error", ""), flush=True)
    return int(not report["passed"])


if __name__ == "__main__":
    if sys.argv[1:2] == ["--worker"]:
        worker(sys.argv[2])
    else:
        sys.exit(main())
