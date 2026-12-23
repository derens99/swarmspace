#!/usr/bin/env python3
"""Serial landing against gate trains on Swarmspace's own self-hosted tasks.

Replays the nine tasks that landed in the two self-hosted batches from their
original base commit, once per arm, with either scripted workers that apply
the landed change after the recorded agent time (`--workers replay`) or live
Claude Code workers (`--workers live`). See README.md beside this file.
"""
import argparse
import difflib
import hashlib
import json
import os
import platform
import re
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parent.parent
BRANCH = "selfhost-compare"
COMMON = ["--union=append-only", "--warm-workers", "--no-broker", "--timeout", "2400"]
ARMS = {
    "serial": {"landing_mode": "land", "flags": []},
    "train": {"landing_mode": "train", "flags": ["--train", "--max-train-size", "4"]},
}
MARKER = "SWARM_REPLAY_TASK"
LIVE_TOOLS = ["Read", "Edit", "Write", "Glob", "Grep", "Bash(cargo *)", "Bash(sh .swarm/*)",
              "Bash(sh scripts/*)", "Bash(sh -n *)", "Bash(git *)", "Bash(grep *)",
              "Bash(ls *)", "Bash(mktemp *)"]
IDENT = ["-c", "user.name=Swarm Replay", "-c", "user.email=swarm-replay@example.invalid"]


def command(args, cwd=None, *, env=None, data=None, check=True, timeout=600):
    return subprocess.run(args, cwd=cwd, env=env, input=data, capture_output=True,
                          check=check, timeout=timeout, text=True)


def git(path, *args, **kwargs):
    kwargs.setdefault("env", clean_env())
    return command(["git", "-C", str(path), *IDENT, *args], **kwargs)


def clean_env(drop=("GIT_", "SWARM_")):
    return {key: value for key, value in os.environ.items() if not key.startswith(drop)}


def write_json(path, value):
    path.write_text(json.dumps(value, indent=2) + "\n")


def frontmatter(text):
    """Split a task file into its frontmatter lines and its body."""
    lines = text.split("\n")
    if lines[0] != "---" or "---" not in lines[1:]:
        raise ValueError("task file has no frontmatter")
    end = lines.index("---", 1)
    return lines[1:end], "\n".join(lines[end + 1:])


def accept_command(text):
    r"""Strip a wrapping quote pair only when Swarm would treat it as frontmatter.

    >>> task = "---\naccept: {}\n---\n"
    >>> accept_command(task.format("'test -f \"a b.txt\"'"))
    'test -f "a b.txt"'
    >>> accept_command(task.format('"echo \'a b\'"'))
    "echo 'a b'"
    >>> accept_command(task.format('"first" && "second"'))
    '"first" && "second"'
    >>> accept_command(task.format('echo "a b"'))
    'echo "a b"'
    """
    for line in frontmatter(text)[0]:
        if line.startswith("accept:"):
            value = line[len("accept:"):].strip()
            if len(value) >= 2 and value[0] == value[-1] and value[0] in ("'", '"'):
                if value[0] not in value[1:-1]:
                    return value[1:-1]
            return value
    raise ValueError("task file has no accept: command")


def resolve_keep_new(text):
    r"""Resolve diff3 conflicts by keeping our side plus the lines the change adds.

    A new release can repeat a heading from the previous release.

    >>> previous = "## Previous\n### Added\n- old\n"
    >>> incoming = "## New\n### Added\n- new\n"
    >>> conflict = ("<<<<<<< HEAD\n- local\n||||||| parent\n" + previous
    ...             + "=======\n" + incoming + previous + ">>>>>>> change\n")
    >>> resolve_keep_new(conflict) == incoming + "- local\n"
    True
    """
    out, ours, base, theirs, state = [], [], [], [], None
    for line in text.split("\n"):
        if line.startswith("<<<<<<< "):
            ours, base, theirs, state = [], [], [], "ours"
        elif state == "ours" and line.startswith("||||||| "):
            state = "base"
        elif state in ("ours", "base") and line == "=======":
            state = "theirs"
        elif state == "theirs" and line.startswith(">>>>>>> "):
            diff = difflib.SequenceMatcher(None, base, theirs, autojunk=False)
            for tag, _, _, start, end in diff.get_opcodes():
                if tag in ("insert", "replace"):
                    out.extend(theirs[start:end])
            out.extend(ours)
            state = None
        elif state:
            {"ours": ours, "base": base, "theirs": theirs}[state].append(line)
        else:
            out.append(line)
    if state:
        raise ValueError("unterminated conflict marker")
    return "\n".join(out)


def apply_patch(repo, diff):
    """Apply a change as an agent would: directly, by three-way merge, or keeping both sides."""
    if not diff.strip():
        return "empty"
    plain = git(repo, "apply", "--whitespace=nowarn", "-", data=diff, check=False)
    if plain.returncode == 0:
        return "clean"
    # A three-way apply needs the index to match the files on disk.
    git(repo, "add", "-A")
    merge = git(repo, "apply", "--3way", "--whitespace=nowarn", "-", data=diff, check=False)
    unmerged = git(repo, "diff", "--name-only", "--diff-filter=U").stdout.split("\n")
    unmerged = [path for path in unmerged if path]
    if merge.returncode and not unmerged:
        git(repo, "reset", "-q")
        raise RuntimeError(f"patch did not apply: {merge.stderr.strip()}")
    method = "3way"
    for path in unmerged:
        sides = []
        for stage in (2, 1, 3):
            blob = git(repo, "show", f":{stage}:{path}", check=False)
            side = Path(repo) / f".replay-stage-{stage}"
            side.write_text(blob.stdout if blob.returncode == 0 else "")
            sides.append(side)
        merged = command(["git", "merge-file", "-p", "--union", *map(str, sides)], check=False)
        (Path(repo) / path).write_text(merged.stdout)
        for side in sides:
            side.unlink()
        method = "union"
    git(repo, "reset", "-q")
    return method


def task_text(seed, task):
    path = f'selfhost/backlog/{task["id"]}.md'
    return git(seed, "show", f'{task["task_revision"]}:{path}').stdout


def prepare(source, profile, session, arms):
    """Build one base branch per arm, the task files and the replay patches."""
    seed, inputs = session / "seed", session / "inputs"
    command(["git", "clone", "--quiet", "--no-hardlinks", str(source), str(seed)],
            env=clean_env())
    inputs.mkdir()
    texts = {task["id"]: task_text(seed, task) for task in profile["tasks"]}
    config = git(seed, "show", f'{profile["config_revision"]}:swarm.toml').stdout
    bases = {}
    for arm in arms:
        git(seed, "switch", "--quiet", "-C", f"base-{arm}", profile["base"])
        mode = ARMS[arm]["landing_mode"]
        toml, count = re.subn(r'(?m)^landing_mode = ".*"$', f'landing_mode = "{mode}"', config)
        if count != 1:
            raise ValueError("swarm.toml has no single [profile] landing_mode line")
        (seed / "swarm.toml").write_text(toml)
        for name, text in texts.items():
            (seed / "selfhost" / "backlog" / f"{name}.md").write_text(text)
        git(seed, "add", "-A")
        git(seed, "commit", "--quiet", "-m", f"Benchmark base for the {arm} arm")
        bases[arm] = git(seed, "rev-parse", "HEAD").stdout.strip()
    patches = {}
    first = bases[arms[0]]
    for task in profile["tasks"]:
        git(seed, "switch", "--quiet", "-C", "patch-work", first)
        for dep in task["depends_on"]:
            git(seed, "apply", "--index", "--whitespace=nowarn", "-", data=patches[dep])
        if task["depends_on"]:
            git(seed, "commit", "--quiet", "-m", "dependencies")
        git(seed, "-c", "merge.conflictStyle=diff3", "cherry-pick", "--no-commit",
            task["revision"], check=False)
        for path in git(seed, "diff", "--name-only", "--diff-filter=U").stdout.split():
            if path not in profile["union_paths"]:
                raise RuntimeError(f'{task["id"]}: {path} conflicts on the benchmark base')
            target = seed / path
            target.write_text(resolve_keep_new(target.read_text()))
        git(seed, "add", "-A")
        diff = git(seed, "diff", "--cached", "--binary", "--no-renames", "HEAD").stdout
        if not diff.strip():
            raise RuntimeError(f'{task["id"]}: the landed commit changes nothing on the base')
        patches[task["id"]] = diff
        git(seed, "reset", "--quiet", "--hard")
        (inputs / f'{task["id"]}.patch').write_text(diff)
        write_json(inputs / f'{task["id"]}.json', {"agent_s": task["agent_s"]})
    for task in profile["tasks"]:
        head, body = frontmatter(texts[task["id"]])
        if task["depends_on"]:
            head.append("depends_on: [" + ", ".join(task["depends_on"]) + "]")
        base_text = "---\n" + "\n".join(head) + "\n---\n" + body
        (inputs / f'{task["id"]}.live.md').write_text(base_text)
        (inputs / f'{task["id"]}.replay.md').write_text(
            base_text.rstrip("\n") + f'\n\n{MARKER}={task["id"]}\n')
    return seed, inputs, bases, texts, config


def gate_from(config):
    found = re.search(r'(?m)^full_cmd = "(.*)"$', config)
    if not found:
        raise ValueError("swarm.toml has no [gate] full_cmd")
    return found.group(1)


def score(checkout, tasks, texts, gate, target, log_dir):
    """Run the gate and every task's acceptance command in a checkout of our own."""
    env = clean_env()
    env["CARGO_TARGET_DIR"] = str(target)
    log_dir.mkdir(parents=True, exist_ok=True)
    result = command(["sh", "-c", gate], checkout, env=env, check=False, timeout=1800)
    (log_dir / "gate.log").write_text(result.stdout + result.stderr)
    verified = {}
    for task in tasks:
        check = command(["sh", "-c", accept_command(texts[task["id"]])], checkout, env=env,
                        check=False, timeout=1800)
        (log_dir / f'accept-{task["id"]}.log').write_text(check.stdout + check.stderr)
        verified[task["id"]] = check.returncode == 0
    return result.returncode == 0, verified


def checkout_at(seed, revision, dest):
    command(["git", "clone", "--quiet", "--no-hardlinks", str(seed), str(dest)], env=clean_env())
    git(dest, "switch", "--quiet", "-C", "main", revision)
    git(dest, "remote", "remove", "origin")


def qualify(seed, base, tasks, texts, gate, inputs, work, output):
    """Positive control: every replay patch together passes the gate and each check."""
    checkout = work / "qualify"
    checkout_at(seed, base, checkout)
    methods = {}
    for task in tasks:
        diff = (inputs / f'{task["id"]}.patch').read_text()
        methods[task["id"]] = apply_patch(checkout, diff)
    gate_ok, verified = score(checkout, tasks, texts, gate, work / "qualify-target", output)
    report = {"gate": gate_ok, "accept": verified, "apply": methods}
    write_json(output / "qualify.json", report)
    if not gate_ok or not all(verified.values()):
        raise RuntimeError(f"qualification failed: {report}; see {output}")
    shutil.rmtree(checkout)
    shutil.rmtree(work / "qualify-target", ignore_errors=True)
    return report


def replay(inputs):
    """Scripted worker: wait the recorded agent time, then apply the landed change."""
    prompt = sys.stdin.read()
    found = re.findall(rf"^{MARKER}=([a-z0-9-]+)$", prompt, re.MULTILINE)
    if len(found) != 1:
        raise ValueError(f"expected one {MARKER} line on stdin")
    item = found[0]
    started = time.time()
    delay = json.loads((inputs / f"{item}.json").read_text())["agent_s"]
    time.sleep(delay * float(os.environ.get("SELFHOST_REPLAY_SCALE", "1")))
    method = apply_patch(Path.cwd(), (inputs / f"{item}.patch").read_text())
    trace = Path(os.environ["SELFHOST_REPLAY_TRACE"])
    write_json(trace / f"{item}.json", {"start": started, "end": time.time(), "apply": method})
    print(json.dumps({"total_cost_usd": 0.0, "replay_task": item, "apply": method}))


def runner(args, inputs):
    if args.workers == "replay":
        return [sys.executable, "-B", str(Path(__file__).resolve()), "--worker", str(inputs)]
    return ["env", "DISABLE_AUTOUPDATER=1", str(args.claude), "-p", "--model", args.model,
            "--effort", args.effort, "--permission-mode", "acceptEdits", "--strict-mcp-config",
            "--max-budget-usd", "1.5", "--output-format", "json", "--allowedTools", *LIVE_TOOLS]


def run_cost(run_dir):
    """Sum the last reported cost per agent and repair log, or None if absent.

    >>> with tempfile.TemporaryDirectory() as root:
    ...     worker = Path(root) / "agent-1"
    ...     worker.mkdir()
    ...     _ = (worker / "agent.log").write_text('{"total_cost_usd": 0.25}')
    ...     run_cost(Path(root))
    ...     _ = (worker / "repair.log").write_text('{"total_cost_usd": 0.50}')
    ...     run_cost(Path(root))
    ...     _ = (worker / "agent.log").write_text(
    ...         '{"total_cost_usd": 0.25}\\n{"total_cost_usd": 7.5e-2}')
    ...     run_cost(Path(root))
    0.25
    0.75
    0.575
    """
    total, seen = 0.0, False
    logs = [*run_dir.glob("agent-*/agent.log"), *run_dir.glob("agent-*/repair.log")]
    for log in sorted(logs):
        values = re.findall(r'"total_cost_usd":\s*([0-9.]+(?:[eE][+-]?[0-9]+)?)',
                            log.read_text(errors="replace"))
        if values:
            total, seen = total + float(values[-1]), True
    return round(total, 4) if seen else None


def run_trial(args, seed, inputs, bases, tasks, texts, gate, arm, output):
    output.mkdir(parents=True)
    root = args.work / f"{args.workers}-{arm}"
    root.mkdir()
    repo, run_dir, trace = root / "repo", root / "run", root / "trace"
    checkout_at(seed, bases[arm], repo)
    trace.mkdir()
    drop = ("GIT_", "SWARM_", "CLAUDE") if args.workers == "live" else ("GIT_", "SWARM_")
    env = clean_env(drop)
    env.update(SWARM_HOME=str(root / "home"), SELFHOST_REPLAY_TRACE=str(trace),
               SELFHOST_REPLAY_SCALE=str(args.replay_scale))
    request = [str(args.swarm), "run", str(repo), BRANCH, str(run_dir)]
    if args.gate:
        request.append(args.gate)
    request += [*COMMON, "--jobs", str(args.jobs), *ARMS[arm]["flags"]]
    if args.workers == "live":
        request += ["--repair", "--max-cost-usd", str(args.max_cost)]
    request += [str(inputs / f'{task["id"]}.{args.workers}.md') for task in tasks]
    request += ["--", *runner(args, inputs)]
    (output / "command.txt").write_text(" ".join(request) + "\n")
    started = time.monotonic()
    with open(output / "swarm.log", "w") as log:
        try:
            code = subprocess.run(request, env=env, stdout=log, stderr=subprocess.STDOUT,
                                  timeout=args.timeout).returncode
        except subprocess.TimeoutExpired:
            code = -1
            log.write(f"\nswarm run exceeded {args.timeout}s\n")
    wall = time.monotonic() - started
    for name in ("summary.json", "results.tsv", "watermark.tsv"):
        if (run_dir / name).exists():
            shutil.copyfile(run_dir / name, output / name)
    for trace_file in sorted(trace.glob("*.json")):
        shutil.copyfile(trace_file, output / f"trace-{trace_file.name}")
    report = json.loads((output / "summary.json").read_text()) \
        if (output / "summary.json").exists() else {}
    tip = report.get("tip")
    branch_tip = git(repo, "rev-parse", "--verify", "--quiet", BRANCH, check=False).stdout.strip()
    check_started = time.monotonic()
    gate_ok, verified = None, {}
    if tip and tip == branch_tip:
        audit = root / "audit"
        checkout_at(repo, tip, audit)
        gate_ok, verified = score(audit, tasks, texts, args.gate or gate,
                                  root / "audit-target", output / "audit")
    audit_wall = time.monotonic() - check_started
    count = sum(verified.values())
    row = {
        "workers": args.workers, "arm": arm, "code": code, "requested": len(tasks),
        "landed": report.get("landed", 0), "verified": count, "verified_by_task": verified,
        "audit_gate": gate_ok, "gates": report.get("gates"),
        "conflicts": report.get("conflicts"), "rejected": report.get("rejected"),
        "unioned": report.get("unioned"), "repaired": report.get("repaired"),
        "wall_s": round(wall, 1), "audit_s": round(audit_wall, 1),
        "agent_s_total": report.get("agent_s_total"),
        "queue_s_max": report.get("queue_s_max"),
        "cost_usd": run_cost(run_dir), "tip": tip,
    }
    write_json(output / "trial.json", row)
    passed = code == 0 and gate_ok and count == len(tasks)
    if passed and not args.keep:
        shutil.rmtree(root)
    else:
        print(f"kept {root} for inspection", flush=True)
    return row


def summarize(output, rows, metadata):
    write_json(output / "results.json", {"metadata": metadata, "trials": rows})
    lines = ["| Workers | Arm | Landed | Verified | Gates | Wall s | Agent s | Rejected | Cost $ |",
             "| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |"]
    for row in rows:
        cost = "—" if row["cost_usd"] is None else f'{row["cost_usd"]:.2f}'
        lines.append(f'| {row["workers"]} | {row["arm"]} | {row["landed"]}/{row["requested"]} '
                     f'| {row["verified"]}/{row["requested"]} | {row["gates"]} '
                     f'| {row["wall_s"]} | {row["agent_s_total"]} | {row["rejected"]} | {cost} |')
    (output / "summary.md").write_text("\n".join(lines) + "\n")


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("--source", type=Path, default=REPO,
                        help="clone of this repository that has the task history")
    parser.add_argument("--swarm", type=Path, help="swarm executable to measure")
    parser.add_argument("--out", type=Path, help="new directory for results")
    parser.add_argument("--work", type=Path, help="new scratch directory outside the repository")
    parser.add_argument("--workers", choices=("replay", "live"), default="replay")
    parser.add_argument("--arms", nargs="+", choices=ARMS, default=list(ARMS))
    parser.add_argument("--jobs", type=int, default=4)
    parser.add_argument("--only", nargs="+", help="task ids to run (dependencies must be listed)")
    parser.add_argument("--gate", help="gate command instead of [gate] full_cmd (smoke runs)")
    parser.add_argument("--replay-scale", type=float, default=1.0,
                        help="multiply the recorded agent times of replay workers")
    parser.add_argument("--timeout", type=int, default=7200, help="seconds per swarm run")
    parser.add_argument("--max-cost", type=float, default=6.0, help="USD cap per live run")
    parser.add_argument("--model", default="haiku")
    parser.add_argument("--effort", default="medium")
    parser.add_argument("--claude", type=Path, default=Path.home() / ".claude/local/claude")
    parser.add_argument("--skip-qualify", action="store_true")
    parser.add_argument("--qualify-only", action="store_true")
    parser.add_argument("--keep", action="store_true", help="keep every trial's scratch files")
    parser.add_argument("--worker", type=Path, help=argparse.SUPPRESS)
    args = parser.parse_args()
    if args.worker:
        replay(args.worker)
        return 0
    if not (args.out and args.work and (args.swarm or args.qualify_only)):
        parser.error("--out, --work and --swarm are required; --qualify-only skips --swarm")
    if args.jobs < 1 or args.replay_scale < 0:
        parser.error("--jobs must be positive and --replay-scale must not be negative")
    args.out, args.work = args.out.resolve(), args.work.resolve()
    args.swarm = args.swarm.resolve() if args.swarm else None
    if REPO in args.work.parents or args.work == REPO:
        parser.error(f"--work {args.work} is inside the repository; use a directory outside it")
    # scripts/gate-sandbox.sh always lets a gate write under these, and one of the
    # project's tests needs its build directory to be outside the sandbox.
    for temp in {Path("/tmp").resolve(), Path(tempfile.gettempdir()).resolve()}:
        if temp == args.work or temp in args.work.parents:
            parser.error(f"--work {args.work} is under the temporary directory {temp}, where "
                         "the gate sandbox test cannot pass; use a directory under your home")
    profile = json.loads((HERE / "profile.json").read_text())
    if args.only:
        known = {task["id"] for task in profile["tasks"]}
        missing = [name for name in args.only if name not in known]
        if missing:
            parser.error(f"--only names unknown task ids: {missing}")
        profile["tasks"] = [task for task in profile["tasks"] if task["id"] in args.only]
        for task in profile["tasks"]:
            absent = [dep for dep in task["depends_on"] if dep not in args.only]
            if absent:
                parser.error(f'--only {task["id"]} also needs its dependencies: {absent}')
    args.out.mkdir(parents=True, exist_ok=False)
    args.work.mkdir(parents=True, exist_ok=False)
    tasks = profile["tasks"]
    seed, inputs, bases, texts, config = prepare(args.source.resolve(), profile, args.work,
                                                 args.arms)
    gate = gate_from(config)
    metadata = {
        "platform": platform.platform(), "logical_cpus": os.cpu_count(),
        "swarm": command([str(args.swarm), "--version"]).stdout.strip() if args.swarm else None,
        "swarm_sha256": hashlib.sha256(args.swarm.read_bytes()).hexdigest() if args.swarm else None,
        "source_head": git(args.source, "rev-parse", "HEAD").stdout.strip(),
        "base": profile["base"], "bases": bases, "workers": args.workers, "jobs": args.jobs,
        "gate": args.gate or gate, "common_flags": COMMON,
        "arms": {arm: ARMS[arm]["flags"] for arm in args.arms},
        "model": f"{args.model}@{args.effort}" if args.workers == "live" else None,
        "replay_scale": args.replay_scale if args.workers == "replay" else None,
        "tasks": [task["id"] for task in tasks],
    }
    rows = []
    if not args.skip_qualify:
        metadata["qualification"] = qualify(seed, bases[args.arms[0]], tasks, texts,
                                            args.gate or gate, inputs, args.work,
                                            args.out / "qualify")
        print(f"qualified {len(tasks)} replay patches", flush=True)
    summarize(args.out, rows, metadata)
    if args.qualify_only:
        return 0
    for arm in args.arms:
        row = run_trial(args, seed, inputs, bases, tasks, texts, gate, arm,
                        args.out / f"{args.workers}-{arm}")
        rows.append(row)
        summarize(args.out, rows, metadata)
        print(f'{args.workers} {arm}: {row["landed"]}/{row["requested"]} landed, '
              f'{row["verified"]} verified, {row["gates"]} gates, {row["wall_s"]} s', flush=True)
    failed = [row["arm"] for row in rows
              if row["code"] or not row["audit_gate"] or row["verified"] != row["requested"]]
    if failed:
        print(f"arms that missed a landing or a check: {failed}", file=sys.stderr)
    return int(bool(failed))


if __name__ == "__main__":
    sys.exit(main())
