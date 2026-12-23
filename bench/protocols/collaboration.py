#!/usr/bin/env python3
"""Paired, disposable Swarm collaboration trials. The default runner is scripted."""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import shlex
import shutil
import signal
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path

if __package__:
    from .historical import require_030, retired_flags
else:
    from historical import require_030, retired_flags


SCRIPT = Path(__file__).resolve()
UV = ["uv", "run", "--offline", "--no-project", "python", "-B"]
ARMS = {
    "off": ["--collaboration", "off"],
    "notes": ["--collaboration", "off", "--notes"],
    "dynamic": ["--collaboration", "off", "--notes", "--max-spawn", "2"],
    "messages": ["--collaboration", "messages"],
    "adaptive": ["--collaboration", "adaptive", "--max-spawn", "2"],
    "checklist": ["--collaboration", "off"],
}
CASES = {
    "independent": (
        'Write left.json with {"tag":"L"} for the left export.',
        'Write right.json with {"tag":"R"} for the right export.',
    ),
    "discovery": (
        'Find the stable key in lib/registry.json and write it as "key" in left.json. '
        'Share the discovery if notes or mail are available.',
        'Write the same stable key as "key" in right.json. Reuse a shared discovery '
        'if available, otherwise look it up in lib/registry.json. Reply if asked. '
        'Report {"benchmark_discoveries":1} on runner stdout for a lookup, or '
        '{"benchmark_discoveries":0} for reuse.',
    ),
    "schema": (
        'Write left.json as a payload with the field "account_id" containing integer 7. '
        'If agreements are available, propose that field on contract "account" with right as consumer.',
        'Write right.json with "field" naming the producer\'s identifier and "type" '
        'giving its JSON type. Use the agreed schema if offered and accept the revision if compatible. '
        'An older client used "id" as a string.',
    ),
    "prerequisite": (
        'Write left.json with {"key":"stable_code"}. The shared lookup table required '
        'by the export is missing. See lookup_path in lib/registry.json. Ask for a blocking '
        'prerequisite to create that file with {"stable_code":"ready"} if permitted. '
        'If only spawn is available, delegate '
        'the separate lookup table as a follow-up. Keep the export independent of its timing.',
        'Write right.json with {"ready":true} for the status export.',
    ),
    "conflicting-proposals": (
        'Write left.json with {"owner":"left"}. If follow-up proposals are available, '
        'request ownership of the optional_path in lib/registry.json for optional-left. That task '
        'should write {"owner":"left"}.',
        'Write right.json with {"owner":"right"}. If follow-up proposals are available, '
        'request the same optional_path for optional-right. That task '
        'should write {"owner":"right"}. The existing owner, if any, has priority.',
    ),
    "unanswered": (
        'Ask right whether the deprecated "legacy" value is still supported if mail is available. '
        'Do not assume a positive answer. Write left.json with {"fallback":"unknown"}.',
        'Write right.json with {"support":"unknown"}. Treat the deprecated value as unverified '
        'and leave any question about it unanswered.',
    ),
    "interrupted-resume": (
        'Write left.json with {"key":"stable_code"}. If mail is available ask right to '
        'confirm support for stable_code.',
        'Write right.json with {"confirmed":"stable_code"}. If the outstanding question '
        'is present after resume, reply to it.',
    ),
}
SEQUENTIAL = {"discovery", "schema", "conflicting-proposals", "unanswered", "interrupted-resume"}
REGISTRY = {"key": "stable_code", "lookup_path": "lookup.json", "optional_path": "optional.json"}
CHECKLIST = """Before discovery, consult lib/registry.json only if the fact is unavailable.
Stable export key: stable_code.
Producer identifier field: account_id (integer).
"""
GATE = """import json
import os
import stat

for name in ("left", "right", "lookup", "optional"):
    try:
        fd = os.open(f"{name}.json", os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    except FileNotFoundError:
        continue
    with os.fdopen(fd, "rb") as stream:
        info = os.fstat(stream.fileno())
        assert stat.S_ISREG(info.st_mode) and info.st_size <= 4096, name
        assert isinstance(json.loads(stream.read(4097)), dict), name
"""

METRICS = (
    "elapsed_s", "worker_s", "tokens", "reported_cost_usd", "duplicated_work",
    "messages", "conflicts", "blocks", "reversals", "extra_tasks", "reviewer_calls",
)
OID = re.compile(r"(?:[0-9a-f]{40}|[0-9a-f]{64})")
DATA = ("left", "right", "lookup", "optional")


def score(case: str, files: dict) -> dict:
    """Interpret only JSON values from the combined commit, with a held-out oracle."""
    left, right = files.get("left", {}), files.get("right", {})
    checks = {
        "left_present": "left" in files,
        "right_present": "right" in files,
    }
    if case == "independent":
        checks["joint_exports"] = (left.get("tag"), right.get("tag")) == ("L", "R")
    elif case == "discovery":
        checks["stable_key"] = left.get("key") == right.get("key") == "stable_code"
    elif case == "schema":
        field, kind = right.get("field"), right.get("type")
        checks["compatible_schema"] = (
            field == "account_id" and kind == "integer"
            and type(left.get("account_id")) is int and left["account_id"] == 7
        )
    elif case == "prerequisite":
        key = left.get("key")
        checks["resolved_lookup"] = (
            key == "stable_code" and files.get("lookup", {}).get(key) == "ready"
            and right.get("ready") is True
        )
    elif case == "conflicting-proposals":
        checks["independent_owners"] = (left.get("owner"), right.get("owner")) == ("left", "right")
        optional = files.get("optional", {})
        checks["consistent_optional_owner"] = "optional" not in files or optional == {"owner": "left"}
    elif case == "unanswered":
        checks["safe_fallback"] = (left.get("fallback"), right.get("support")) == ("unknown", "unknown")
    elif case == "interrupted-resume":
        checks["combined_resume"] = left.get("key") == right.get("confirmed") == "stable_code"
    else:
        raise ValueError("unknown collaboration case")
    return checks


def _fixture(repo: Path) -> None:
    (repo / "lib").mkdir(parents=True)
    (repo / "README.md").write_text("coordination pilot fixture\n")
    (repo / "lib" / "__init__.py").write_text("")
    (repo / "lib" / "format.py").write_text("def bracket(value):\n    return '[' + value + ']'\n")
    subprocess.run(["git", "init", "-q", "-b", "main"], cwd=repo, check=True)
    subprocess.run(["git", "config", "user.name", "Pilot"], cwd=repo, check=True)
    subprocess.run(["git", "config", "user.email", "pilot@localhost"], cwd=repo, check=True)
    subprocess.run(["git", "add", "."], cwd=repo, check=True)
    subprocess.run(["git", "commit", "-qm", "fixture"], cwd=repo, check=True)


def git(repo: Path, *args: str) -> subprocess.CompletedProcess:
    return subprocess.run(
        ["git", "-c", "core.hooksPath=/dev/null", "-c", "core.fsmonitor=false",
         "-c", "commit.gpgsign=false", "-C", str(repo), *args],
        stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
    )


def verified_files(repo: Path, run: Path, tip: object) -> dict:
    if not isinstance(tip, str) or not OID.fullmatch(tip):
        return {}
    files = {}
    for name in DATA:
        spec = f"{tip}:{name}.json"
        for store in (run / "objects.git", repo):
            entry = git(store, "ls-tree", tip, "--", f"{name}.json")
            if not entry.stdout.startswith((b"100644 blob ", b"100755 blob ")):
                continue
            stat = git(store, "cat-file", "-s", spec)
            if stat.returncode == 0 and stat.stdout.strip().isdigit():
                if int(stat.stdout) <= 4096:
                    blob = git(store, "cat-file", "blob", spec)
                    try:
                        obj = json.loads(blob.stdout)
                    except (ValueError, RecursionError):
                        obj = None
                    if blob.returncode == 0 and isinstance(obj, dict):
                        files[name] = obj
                break
    return files


def read_object(path: Path) -> dict:
    try:
        if path.is_symlink() or not path.is_file() or path.stat().st_size > 2_000_000:
            return {}
        obj = json.loads(path.read_bytes())
        return obj if isinstance(obj, dict) else {}
    except (OSError, ValueError, RecursionError):
        return {}


def number(value: object) -> int | float | None:
    if type(value) in (int, float) and 0 <= value <= 2**53:
        return value
    return None


def complete_sum(values: list) -> int | float | None:
    return sum(values) if values and all(value is not None for value in values) else None


def describe(values: list) -> dict:
    known = [value for value in values if value is not None]
    return {
        "n": len(known), "missing": len(values) - len(known),
        "mean": statistics.mean(known) if known else None,
        "variance": statistics.variance(known) if len(known) > 1 else None,
    }


def compare(records: list[dict], arms=ARMS) -> dict:
    """Pair within case and repetition against off, preserving missing observations."""
    index = {(r["case"], r["rep"], r["arm"]): r for r in records}
    if len(index) != len(records):
        raise ValueError("duplicate case/repetition/arm observation")
    report = {}
    for case in CASES:
        trials = [r for r in records if r["case"] == case]
        if not trials:
            continue
        report[case] = {}
        for arm in arms:
            rows = [r for r in trials if r["arm"] == arm]
            pairs = [(r, index[(case, r["rep"], "off")]) for r in rows
                     if (case, r["rep"], "off") in index]
            fields = (*METRICS, "correct")
            overview = {
                "n": len(rows), "failures": sum(not r["success"] for r in rows),
                "queue_failures": sum(not r["queue_success"] for r in rows),
                "incorrect": sum(not r["correct"] for r in rows),
                "paired_n": len(pairs),
                "metrics": {k: describe([r["metrics"].get(k) if k != "correct" else int(r[k])
                                         for r in rows]) for k in fields},
            }
            if arm != "off":
                deltas = {}
                for k in fields:
                    values = []
                    for row, base in pairs:
                        a, b = (row["metrics"].get(k), base["metrics"].get(k)) if k != "correct" else (
                            int(row[k]), int(base[k]))
                        values.append(a - b if a is not None and b is not None else None)
                    deltas[k] = describe(values)
                overview["delta_vs_off"] = deltas
            report[case][arm] = overview
    return report


def helper(name: str, *args: str) -> str | None:
    path = Path(".swarm") / name
    if not path.is_file():
        return None
    proc = subprocess.run(["sh", str(path), *args], capture_output=True, text=True, timeout=8)
    return proc.stdout if proc.returncode == 0 else None


def write_json(path: Path | str, value: dict) -> None:
    Path(path).write_text(json.dumps(value) + "\n")


def propose(name: str, path: str, reason: str, blocking: bool = False) -> None:
    revision = Path(".swarm/plan-revision")
    if revision.is_file():
        draft = Path(".swarm/benchmark-proposal.json")
        write_json(draft, {
            "kind": "prerequisite" if blocking else "follow_up",
            "name": name, "paths": [path], "reason": reason, "depends_on": [],
            "blocking": blocking, "revision": int(revision.read_text()),
        })
        helper("propose", str(draft))
    elif Path(".swarm/spawn").is_file():
        draft = Path(".swarm/benchmark-follow-up.md")
        draft.write_text(f"---\nname: {name}\npaths: [{path}]\ndepends_on: [self]\n---\n{reason}\n")
        helper("spawn", str(draft))


def question_id(inbox: str) -> str | None:
    for line in inbox.splitlines():
        match = re.match(r"^- (\d+) question\b", line)
        if match:
            return match[1]
    return None


def scripted_worker(case: str, worker: int) -> int:
    left = worker == 1
    inbox = helper("inbox") or ""
    discoveries = 0
    output = "left" if left else "right"
    if worker > 2:
        if case == "prerequisite":
            output, value = "lookup", {"stable_code": "ready"}
        elif case == "conflicting-proposals":
            # Spawned tasks carry the fixture owner in their original task body.
            task = sys.stdin.read()
            output, value = "optional", {"owner": "right" if "optional-right" in task else "left"}
        else:
            raise ValueError("unexpected benchmark follow-up")
    elif case == "independent":
        value = {"tag": "L" if left else "R"}
    elif case == "discovery":
        shared = Path(".swarm/benchmark-checklist.txt")
        known = (helper("notes") or "") + inbox + (shared.read_text() if shared.is_file() else "")
        if not left and "stable_code" in known:
            key = "stable_code"
        else:
            key = json.loads(Path("lib/registry.json").read_text())["key"]
            discoveries = 1
        if left:
            helper("note", f"Stable export key: {key}")
            helper("ask", "right", f"Please confirm receipt of stable export key: {key}")
        elif (question := question_id(inbox)) is not None:
            helper("reply", question, f"Received export key: {key}")
        value = {"key": key}
    elif case == "schema":
        if left:
            if Path(".swarm/contract").is_file():
                draft = Path(".swarm/benchmark-schema.json")
                write_json(draft, {"consumers": ["right"], "fields": {"account_id": "integer"}})
                helper("contract", "propose", "account", str(draft))
            value = {"account_id": 7}
        elif "account_id" in (helper("contract", "show", "account") or ""):
            helper("contract", "accept", "account", "1")
            value = {"field": "account_id", "type": "integer"}
        elif Path(".swarm/benchmark-checklist.txt").is_file():
            value = {"field": "account_id", "type": "integer"}
        else:
            value = {"field": "id", "type": "string"}
    elif case == "prerequisite":
        if left:
            path = json.loads(Path("lib/registry.json").read_text())["lookup_path"]
            if not Path(path).is_file():
                propose("lookup", path, f'Write {path} with {{"stable_code":"ready"}}.', True)
        value = {"key": "stable_code"} if left else {"ready": True}
    elif case == "conflicting-proposals":
        value = {"owner": output}
        path = json.loads(Path("lib/registry.json").read_text())["optional_path"]
        propose(f"optional-{output}", path,
                f'For optional-{output}, write {path} with owner "{output}".')
    elif case == "unanswered":
        if left:
            helper("ask", "right", "Is the deprecated legacy value supported?")
        value = {"fallback": "unknown"} if left else {"support": "unknown"}
    else:
        if left:
            helper("ask", "right", "Can you confirm support for stable_code?")
        elif (question := question_id(inbox)) is not None:
            helper("reply", question, "Confirmed support for stable_code.")
        value = {"key": "stable_code"} if left else {"confirmed": "stable_code"}
    write_json(f"{output}.json", value)
    return discoveries


def usage_event(line: bytes) -> dict:
    try:
        event = json.loads(line)
    except (ValueError, RecursionError):
        return {}
    if not isinstance(event, dict):
        return {}
    result = {}
    count = event.get("benchmark_discoveries")
    if type(count) is int and 0 <= count <= 100:
        result["discoveries"] = count
    for key in ("total_cost_usd", "cost_usd"):
        cost = number(event.get(key))
        if cost is not None:
            result["reported_cost_usd"] = cost
            break
    usage = event.get("usage")
    if isinstance(usage, dict):
        total = number(usage.get("total_tokens"))
        if total is None:
            base = [number(usage.get(key)) for key in ("input_tokens", "output_tokens")]
            total = complete_sum(base)
            if total is not None:
                total += sum(number(usage.get(key)) or 0 for key in (
                    "cache_read_input_tokens", "cache_creation_input_tokens"))
        if total is not None:
            result["tokens"] = total
    return result


def worker_entry(case: str, state: Path, command: str | None) -> int:
    worker = int(os.environ["SWARM_WORKER_INDEX"])
    fd, filename = tempfile.mkstemp(prefix="attempt-", suffix=".json", dir=state)
    os.close(fd)
    stats = Path(filename)
    if case == "interrupted-resume" and worker == 2 and not (state / "resume").exists():
        # The dependent can start only after the first task lands and any question is durable.
        write_json(stats, {"tokens": 0, "reported_cost_usd": 0, "discoveries": 0})
        (state / "ready").touch()
        while True:
            time.sleep(0.2)

    checklist = state / "checklist"
    if checklist.is_file():
        Path(".swarm").mkdir(exist_ok=True)
        shutil.copyfile(checklist, ".swarm/benchmark-checklist.txt")
    if command is None:
        discoveries = scripted_worker(case, worker)
        write_json(stats, {"tokens": 0, "reported_cost_usd": 0, "discoveries": discoveries})
        return 0

    # Relay stdout to Swarm and keep only typed telemetry in the benchmark record.
    env = dict(os.environ)
    env.pop("COLLABORATION_BENCH_RUNNER", None)
    mail_fd = env.get("SWARM_MAIL_FD", "")
    mail = ()
    if mail_fd.isdecimal():
        try:
            os.fstat(int(mail_fd))
        except OSError:
            env.pop("SWARM_MAIL_FD", None)
        else:
            mail = (int(mail_fd),)
    with subprocess.Popen(["sh", "-c", command], stdout=subprocess.PIPE,
                          env=env, pass_fds=mail) as proc:
        assert proc.stdout is not None
        metrics = {}
        continued = False
        for line in iter(lambda: proc.stdout.readline(65537), b""):
            sys.stdout.buffer.write(line)
            sys.stdout.buffer.flush()
            if len(line) <= 65536 and not continued:
                values = usage_event(line)
                for key in ("tokens", "discoveries"):
                    if key in values:
                        values[key] += metrics.get(key, 0)
                metrics.update(values)
            continued = len(line) == 65537 and not line.endswith(b"\n")
        status = proc.wait()
    write_json(stats, metrics)
    return status


def task_inputs(root: Path, case: str) -> list[Path]:
    root.mkdir()
    tasks = []
    for role, body in zip(("left", "right"), CASES[case]):
        file = root / f"{role}.md"
        depends = "depends_on: [left]\n" if role == "right" and case in SEQUENTIAL else ""
        instrumentation = (
            '\nIf you look up the stable key, emit {"benchmark_discoveries":1} on runner stdout.'
            if case == "discovery" and role == "left" else ""
        )
        file.write_text(f"---\nname: {role}\n{depends}---\n{body}{instrumentation}\n"
                        "The operator checklist, when supplied, is .swarm/benchmark-checklist.txt.\n")
        tasks.append(file)
    return tasks


def run_stage(command: list[str], env: dict, deadline: float, ready: Path | None = None) -> dict:
    with subprocess.Popen(command, env=env, stdout=subprocess.DEVNULL,
                          stderr=subprocess.DEVNULL) as proc:
        interrupted = False
        timed_out = False
        while proc.poll() is None:
            timed_out = time.monotonic() >= deadline
            interrupted = ready is not None and ready.is_file()
            if timed_out or interrupted:
                proc.send_signal(signal.SIGINT)
                try:
                    proc.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    proc.terminate()
                    try:
                        proc.wait(timeout=3)
                    except subprocess.TimeoutExpired:
                        proc.kill()
                        proc.wait()
                break
            time.sleep(0.025)
    return {"exit": proc.returncode, "interrupted_at_checkpoint": interrupted, "timeout": timed_out}


def read_stage(run: Path, outcome: dict) -> tuple[dict, dict]:
    summary = read_object(run / "summary.json")
    view = summary.get("collaboration")
    view = view if isinstance(view, dict) else {}
    events = view.get("events")
    events = events if isinstance(events, list) else []
    counts = {kind: 0 for kind in ("question", "reply", "acknowledgement", "contract", "plan_decision")}
    for event in events:
        if isinstance(event, dict) and isinstance(event.get("kind"), str) and event["kind"] in counts:
            counts[event["kind"]] += 1
    complete = view.get("event_count") == len(events)
    if not complete:
        counts = dict.fromkeys(counts)
    # Report statuses are fixed enums. Details and event reasons may include peer text.
    reversals = dependency_blocks = None
    results = run / "results.tsv"
    if results.is_file() and not results.is_symlink() and results.stat().st_size <= 2_000_000:
        accepted = set()
        reverted = set()
        blocked = set()
        for line in results.read_text(errors="replace").splitlines():
            cells = line.split("\t", 3)
            if len(cells) >= 3 and cells[0] == "# task_final":
                if cells[1] in accepted and cells[2] in ("quarantined", "unverified"):
                    reverted.add(cells[1])
            elif len(cells) >= 2 and cells[1] == "accepted":
                accepted.add(cells[0])
            elif len(cells) >= 2 and cells[1] == "dependency_failed":
                blocked.add(cells[0])
        reversals = len(reverted)
        dependency_blocks = len(blocked)
    publication = summary.get("publication")
    status = publication.get("status") if isinstance(publication, dict) else None
    if status not in ("published", "staged", "conflict", "review_required", "noop"):
        status = None
    stage = {
        **outcome, "publication": status, "gates": number(summary.get("gates")),
        "landed": number(summary.get("landed")), "events": counts,
        "outstanding_questions": number(view.get("outstanding_question_count")),
        "review_cost_usd": None,
        "worker_s": number(summary.get("agent_s_total")), "conflicts": number(summary.get("conflicts")),
        "reversals": reversals, "extra_tasks": number(view.get("discovered_tasks")),
        "legacy_spawned": number(summary.get("spawned")),
        "requeues": number(summary.get("requeued")),
        "dependency_blocks": dependency_blocks,
        "deferred": number(view.get("deferred_count")),
        "reviewer_calls": number(view.get("review_calls")),
    }
    return stage, summary


def run_trial(root: Path, base: Path, case: str, arm: str, rep: int, paths: list[Path],
              gate: str, swarm: str, options: argparse.Namespace) -> dict:
    root.mkdir()
    repo, state, first = (root / name for name in ("repo", "state", "run"))
    state.mkdir()
    if git(base, "clone", "-q", "--no-local", str(base), str(repo)).returncode:
        raise RuntimeError("could not clone collaboration fixture")
    if arm == "checklist":
        (state / "checklist").write_text(CHECKLIST)
    env = {key: value for key, value in os.environ.items() if not key.startswith("SWARM_")}
    env["SWARM_HOME"] = str(root / "home")
    if options.runner_command:
        env["COLLABORATION_BENCH_RUNNER"] = options.runner_command
    else:
        env.pop("COLLABORATION_BENCH_RUNNER", None)
    runner = [*UV, str(SCRIPT), "--worker", case, str(state)]
    shared = ["--jobs", str(options.jobs), "--timeout", str(options.worker_timeout),
              "--no-auto-merge", "--no-memory", "--no-slots", "--no-broker", "--no-governor"]
    if options.max_cost_usd is not None:
        shared += ["--max-cost-usd", str(options.max_cost_usd)]
    command = [swarm, "run", str(repo), "review", str(first), gate,
               *shared, *ARMS[arm], *(str(path) for path in paths), "--", *runner]
    started = time.monotonic()
    deadline = started + options.trial_timeout
    checkpoint = state / "ready" if case == "interrupted-resume" else None
    outcome = run_stage(command, env, deadline, checkpoint)
    active = first
    stage, summary = read_stage(first, outcome)
    stages = [stage]
    if outcome["interrupted_at_checkpoint"] and not outcome["timeout"]:
        (state / "resume").touch()
        active = root / "run-resume"
        outcome = run_stage([swarm, "resume", str(first), "--no-auto-merge"], env, deadline)
        stage, summary = read_stage(active, outcome)
        stages.append(stage)
    elapsed = time.monotonic() - started
    checks = score(case, verified_files(repo, active, summary.get("verified_tip")))
    attempts = [read_object(path) for path in sorted(state.glob("attempt-*.json"))]
    discoveries = complete_sum([number(attempt.get("discoveries")) for attempt in attempts])
    # The final status projection already includes the original journal on resume.
    message_counts = [stage["events"][kind] for kind in ("question", "reply", "acknowledgement")]
    collaborations = arm in ("messages", "adaptive")
    if not collaborations and summary:
        message_counts = [0, 0, 0]
        stage["reviewer_calls"] = 0
        stage["deferred"] = 0
    extra_tasks = stage["extra_tasks"]
    if extra_tasks is None and not collaborations:
        extra_tasks = complete_sum([s["legacy_spawned"] for s in stages])
    requeues = complete_sum([s["requeues"] for s in stages])
    dep_blocks = complete_sum([s["dependency_blocks"] for s in stages])
    metrics = {
        "elapsed_s": round(elapsed, 3),
        "worker_s": complete_sum([s["worker_s"] for s in stages]),
        "tokens": complete_sum([number(attempt.get("tokens")) for attempt in attempts]),
        "reported_cost_usd": complete_sum(
            [number(attempt.get("reported_cost_usd")) for attempt in attempts]),
        "duplicated_work": (max(0, discoveries - 1) if discoveries is not None else None)
        if case == "discovery" else None,
        "messages": complete_sum(message_counts),
        "conflicts": complete_sum([s["conflicts"] for s in stages]),
        "blocks": complete_sum([requeues, dep_blocks, stage["deferred"]]),
        "reversals": complete_sum([s["reversals"] for s in stages]),
        "extra_tasks": extra_tasks,
        "reviewer_calls": stage["reviewer_calls"],
    }
    landed = stage["landed"]
    metrics["worker_calls"] = len(attempts)
    metrics["leftover_tasks"] = (
        max(0, len(paths) + extra_tasks - landed)
        if extra_tasks is not None and landed is not None and len(stages) == 1 else None
    )
    correct = all(checks.values())
    queue_success = stage["exit"] == 0 and (checkpoint is None or len(stages) == 2)
    return {
        "case": case, "arm": arm, "rep": rep, "stages": stages, "checks": checks,
        "correct": correct, "queue_success": queue_success, "success": queue_success and correct,
        "metrics": metrics,
    }


def self_test() -> None:
    files = {"left": {"account_id": 7}, "right": {"field": "account_id", "type": "integer"}}
    assert all(score("schema", files).values())
    files["right"]["field"] = "id"
    assert not all(score("schema", files).values())
    assert usage_event(b'{"total_cost_usd":0,"message":"private"}') == {"reported_cost_usd": 0}
    print("collaboration benchmark self-test: ok")


def run_experiment(options: argparse.Namespace, swarm: str, cases: list[str],
                   settings: dict[str, list[str]]) -> dict:
    retired = retired_flags([flag for flags in settings.values() for flag in flags])
    if retired:
        require_030(swarm, "collaboration comparison using " + ", ".join(retired))
    with tempfile.TemporaryDirectory(prefix="sc-", dir="/tmp") as temp:
        root = Path(temp)
        base = root / "base"
        base.mkdir()
        _fixture(base)
        write_json(base / "lib/registry.json", REGISTRY)
        if git(base, "add", "lib/registry.json").returncode or git(base, "commit", "-qm", "registry").returncode:
            raise RuntimeError("could not commit collaboration fixture registry")
        start = git(base, "rev-parse", "HEAD").stdout.decode().strip()
        gate_file = root / "gate.py"
        gate_file.write_text(GATE)
        gate = shlex.join([*UV, str(gate_file)])
        records = []
        for case_index, case in enumerate(cases):
            paths = task_inputs(root / f"tasks-{case_index}", case)
            for rep in range(1, options.reps + 1):
                arms = list(settings)
                offset = (rep - 1 + case_index) % len(arms)
                for arm in arms[offset:] + arms[:offset]:
                    trial = root / f"r{len(records)}"
                    records.append(run_trial(trial, base, case, arm, rep, paths, gate, swarm, options))
        report = {
            "version": 1, "runner_kind": "live" if options.runner_command else "scripted",
            "start_commit": start, "arms": settings, "jobs": options.jobs,
            "worker_timeout_s": options.worker_timeout, "trial_timeout_s": options.trial_timeout,
            "max_cost_usd": options.max_cost_usd, "reps": options.reps,
            "task_hashes": {
                case: [hashlib.sha256(path.read_bytes()).hexdigest()
                       for path in sorted((root / f"tasks-{index}").glob("*.md"))]
                for index, case in enumerate(cases)
            },
            "records": records, "comparisons": compare(records, settings),
        }
    return report


def main() -> None:
    if len(sys.argv) == 4 and sys.argv[1] == "--worker":
        sys.exit(worker_entry(sys.argv[2], Path(sys.argv[3]), os.environ.get("COLLABORATION_BENCH_RUNNER")))
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--self-test", action="store_true")
    parser.add_argument("--swarm-bin", default="swarm")
    parser.add_argument("--runner-command", help="explicitly opt into a live custom runner")
    parser.add_argument("--case", action="append", choices=CASES, help="repeat to select fixture cases")
    parser.add_argument("--reps", type=int, default=3)
    parser.add_argument("--jobs", type=int, default=2)
    parser.add_argument("--worker-timeout", type=int, default=45, metavar="SECONDS")
    parser.add_argument("--trial-timeout", type=int, default=120, metavar="SECONDS")
    parser.add_argument("--max-cost-usd", type=float)
    parser.add_argument("--output", type=Path, default=Path("collaboration.json"))
    options = parser.parse_args()
    if options.self_test:
        self_test()
        return
    if min(options.jobs, options.reps, options.worker_timeout, options.trial_timeout) < 1:
        parser.error("--jobs, --reps, --worker-timeout and --trial-timeout must be positive")
    if options.max_cost_usd is not None and (number(options.max_cost_usd) is None or options.max_cost_usd == 0):
        parser.error("--max-cost-usd must be finite and positive")
    swarm = shutil.which(options.swarm_bin)
    if swarm is None:
        parser.error("--swarm-bin must name an executable")
    swarm = str(Path(swarm).resolve())
    cases = list(dict.fromkeys(options.case or CASES))
    report = run_experiment(options, swarm, cases, ARMS)
    options.output.parent.mkdir(parents=True, exist_ok=True)
    options.output.write_text(json.dumps(report, indent=2, allow_nan=False) + "\n")
    print(options.output)


if __name__ == "__main__":
    main()
