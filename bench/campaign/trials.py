"""Matched solo, scripted parallel and Swarmspace treatments."""

import concurrent.futures as cf
import json
import os
import re
import shlex
import stat
import subprocess as sp
import sys
from pathlib import Path
from time import monotonic

from workload import (
    HELPER,
    SWARM,
    WRAPPER,
    call,
    checkout,
    gate,
    git,
    grade,
    helper,
    prepare,
    probe,
    suite,
)

ARMS = ("solo", "script", "swarm")
TOKENS = ("input_tokens", "cached_input_tokens", "output_tokens")
TIMEOUT = 180


def prompt(issue):
    language = "javascript" if issue.path.endswith(".js") else "python"
    return (
        f"Campaign issue: {issue.name}\nChange only {issue.path} for this issue. {issue.request}\n"
        f"Public example:\n```{language}\n{issue.setup}\n{issue.public}\n```\n"
    )


def usage(data):
    turns = []
    for line in data.splitlines():
        if not line.startswith(b"{"):
            continue
        try:
            event = json.loads(line)
        except (ValueError, UnicodeError):
            continue
        if isinstance(event, dict) and event.get("type") == "turn.completed":
            turns.append(event.get("usage"))
    return checked_usage(turns[0]) if len(turns) == 1 else None


def checked_usage(entry):
    if not isinstance(entry, dict):
        return None
    if any(type(entry.get(k)) is not int or entry[k] < 0 for k in TOKENS):
        return None
    if entry["cached_input_tokens"] > entry["input_tokens"]:
        return None
    return {k: entry[k] for k in TOKENS}


def agent_usage(path):
    with os.fdopen(os.open(path, os.O_NOFOLLOW | os.O_RDONLY | os.O_NONBLOCK), "rb") as f:
        if not stat.S_ISREG(os.fstat(f.fileno()).st_mode):
            raise ValueError(f"invalid agent log {path}")
        return usage(f.read(8 << 20))


def plan_groups(repo, tasks, work, project, binary=SWARM):
    code, data = call([binary, "plan", repo, *tasks, "--group-checked", work / "groups", "--json"])
    if code:
        raise RuntimeError(f"grouping failed for {repo}: {data[-800:]!r}")
    groups = json.loads(data)
    members = [m for g in groups for m in g["members"]]
    if sorted(members) != sorted(i.name for i in project.issues) or any(not g["members"] for g in groups):
        raise ValueError(f"invalid group membership for {repo}")
    (work / "groups.json").write_bytes(data)
    return [g["file"] for g in groups]


def run_swarm(repo, work, project, runner, calls, *, live, groups=None, binary=SWARM,
              sessions=False, dynamic=False, timeout=TIMEOUT, pair_modules=False, planner=None, retry_failed=True):
    if live and groups is not None:
        raise ValueError("grouping is only supported in reference replay")
    adaptive = groups is None
    if pair_modules:
        from hybrid import chains

        groups = chains(project)
        members = [{"members": [i.name for i in group]} for group in groups]
        (work / "groups.json").write_text(json.dumps(members))
    groups = groups or [[i] for i in project.issues]
    owner = {i.name: group[0].name for group in groups for i in group}
    tasks = []
    for group in groups:
        name = group[0].name
        deps = list(dict.fromkeys(owner[d] for i in group for d in i.needs if owner[d] != name))
        needs = "depends_on: [" + ", ".join(deps) + "]\n" if deps else ""
        task = work / f"{name}.md"
        check = " && ".join(probe(i) for i in group)
        request = "\n".join(map(prompt, group))
        task.write_text(f"---\nname: {name}\n{needs}accept: {check}\n---\n{request}")
        tasks.append(task)
    if adaptive and not pair_modules:
        tasks = plan_groups(repo, tasks, work, project, planner or binary)
    run = work / "queue"
    options = [
        suite(project),
        *(["--worker-sessions"] if sessions else []),
        *(["--dynamic-jobs"] if sessions or dynamic else []),
        "--jobs",
        "4",
        "--gate-wrapper",
        WRAPPER,
        # On macOS Swarm skips nested Seatbelt for direct Codex invocations.
        # Our uv launcher hides the self-sandboxing runner from that detection.
        *(["--no-sandbox"] if live and sys.platform == "darwin" else []),
        "--no-auto-merge",
        "--timeout",
        str(timeout),
    ]
    cmd = [binary, "run", repo, "review", run, *options, *tasks]
    attempts = (1, 2) if retry_failed else (1,)
    for attempt in attempts:
        code, data = call([*cmd, "--", *runner(attempt)], timeout=4 * timeout + 300)
        (work / f"swarm-{attempt}.log").write_bytes(data)
        current = run if attempt == 1 else work / "queue-resume"
        if code not in (0, 1) or not (current / "run-manifest.tsv").is_file():
            raise RuntimeError(f"swarm failed in {work}: {data[-800:]!r}")
        for log in sorted(current.glob("agent-*/agent.log")):
            calls.append({"attempt": attempt, "worker": log.parent.name, "usage": agent_usage(log)})
        if code == 0 or attempt == attempts[-1]:
            break
        if not adaptive:
            cmd = [binary, "resume", run]
            continue
        # Recheck the actual accepted tip. A failed group is atomic, so
        # individual members may still need work even after a partial run.
        tip = (
            "review"
            if "review" in git(repo, "branch", "--format=%(refname:short)").splitlines()
            else "main"
        )
        folder = work / "check-1"
        tree = checkout(repo, folder, tip)
        pending = [i for i in project.issues if not gate(tree, probe(i), folder / f"{i.name}.log")]
        if not pending:
            break
        git(repo, "checkout", "-q", tip)
        cmd = [binary, "run", repo, "review-resume", work / "queue-resume", *options]
        for issue in pending:
            deps = ", ".join(i.name for i in pending if i.name in issue.needs)
            task = work / f"retry-{issue.name}.md"
            task.write_text(
                f"---\nname: {issue.name}\ndepends_on: [{deps}]\naccept: {probe(issue)}\n---\n"
                + retry_context(folder, [issue])
                + prompt(issue)
            )
            cmd.append(task)
    branches = git(repo, "branch", "--format=%(refname:short)").splitlines()
    return next((b for b in ("review-resume", "review") if b in branches), "main")


def retry_context(folder, issues):
    # Only the public checks of the prior accepted tree are eligible. Never
    # feed arbitrary process output or withheld examples back to workers.
    lines = ["Retry unfinished issues on the accepted tree. Check intermediate values before editing."]
    for issue in issues:
        path = folder / f"{issue.name}.log"
        with os.fdopen(os.open(path, os.O_NOFOLLOW | os.O_RDONLY | os.O_NONBLOCK), "rb") as f:
            if not stat.S_ISREG(os.fstat(f.fileno()).st_mode):
                raise ValueError(f"invalid public check log {path}")
            log = f.read(256 * 1024).splitlines()
        if getattr(issue, "public_test", "") and b"public-upstream-failed" in log:
            lines.append(f"{issue.name}: public upstream test failed: {issue.public_test}")
        for line in reversed(log):
            scalar = rb"(?:True|False|None|-?[0-9]{1,4})"
            if re.fullmatch(rb"AssertionError: expected " + scalar + rb", got " + scalar, line):
                lines.append(f"{issue.name}: {line.decode()}")
                break
    return "\n".join(lines) + "\n"


def edit(repo, folder, base, issues, runner, attempt, timeout=TIMEOUT):
    tree = checkout(repo, folder, base)
    helper("accept", tree, " && ".join("sh -c " + shlex.quote(probe(i)) for i in issues))
    request = "\n".join(map(prompt, issues))
    if attempt == 2:
        request = retry_context(folder.parent / "check-1", issues) + request
    try:
        code, data = call(
            runner(attempt),
            cwd=tree,
            timeout=timeout,
            stdin=sp.PIPE,
            input_data=request.encode(),
        )
    except sp.TimeoutExpired:
        code, data = 124, b"timeout"
    (folder / "runner.log").write_bytes(data)
    return tree, {"worker": folder.name, "attempt": attempt, "code": code, "usage": usage(data)}


def integrate(repo, tree, base, issues, project):
    # The model never runs in repo. Materialize only its assigned regular
    # files, then ask Git to merge that change onto the already accepted tip.
    tip = git(repo, "rev-parse", "HEAD")
    git(repo, "checkout", "-q", "--detach", base)
    try:
        for path in sorted({i.path for i in issues}):
            (repo / path).write_bytes(helper("read", tree, path))
        git(repo, "add", "-u")
        if not git(repo, "diff", "--cached", "--name-only"):
            return "empty"
        git(repo, "commit", "-qm", "Worker submission")
        submission = git(repo, "rev-parse", "HEAD")
    except sp.CalledProcessError:
        return "invalid"
    finally:
        git(repo, "checkout", "-qf", "review")
    code, _ = call([HELPER, "git", repo, "cherry-pick", submission])
    if code:
        git(repo, "reset", "--hard", tip)
        return "conflict"
    log = tree.parent
    check_tree = checkout(repo, log / "gate")
    if not gate(check_tree, suite(project), log / "suite.log"):
        git(repo, "reset", "--hard", tip)
        return "regression"
    if len(issues) == 1 and not gate(check_tree, probe(issues[0]), log / "public.log"):
        git(repo, "reset", "--hard", tip)
        return "rejected"
    return "accepted"


def run_baseline(repo, work, project, runner, calls, solo, timeout=TIMEOUT, *, retry_failed=True):
    git(repo, "checkout", "-qb", "review")
    if not gate(checkout(repo, work / "base"), suite(project), work / "base.log"):
        raise RuntimeError(f"baseline failed in {work}")
    passed = set()
    attempts = (1, 2) if retry_failed else (1,)
    for attempt in attempts:
        pending = [i for i in project.issues if i.name not in passed]
        if not pending:
            break
        while pending:
            ready = pending if solo else [i for i in pending if passed.issuperset(i.needs)]
            if not ready:
                break
            groups = [ready] if solo else [[i] for i in ready]
            base = git(repo, "rev-parse", "HEAD")
            with cf.ThreadPoolExecutor(max_workers=4) as pool:
                jobs = {
                    pool.submit(edit, repo, work / f"{attempt}-{g[0].name}", base, g, runner, attempt, timeout): g
                    for g in groups
                }
                for job in cf.as_completed(jobs):
                    group = jobs[job]
                    tree, record = job.result()
                    record["result"] = (
                        "failed" if record["code"] else integrate(repo, tree, base, group, project)
                    )
                    calls.append(record)
                    if record["result"] == "accepted":
                        passed.update(i.name for i in group)
            pending = [i for i in pending if i not in ready]
        folder = work / f"check-{attempt}"
        tree = checkout(repo, folder)
        passed = {i.name for i in project.issues if gate(tree, probe(i), folder / f"{i.name}.log")}
    return "review"


def trial(root, name, arm, project, work, args, *, groups=None, retry=None, experiment=None, retry_failed=True):
    start = monotonic()
    repo = work / "source"
    os.environ["SWARM_HOME"] = str(work / "home")
    prepare(root / "upstream" / name, repo, project)
    calls = []
    timeout = experiment.timeout if experiment else TIMEOUT

    def runner(attempt):
        return [
            "uv",
            "run",
            "--offline",
            "--no-project",
            "--no-cache",
            "--python",
            sys.executable,
            "python",
            "-B",
            Path(__file__).with_name("worker.py").resolve(),
            args.mode,
            str(attempt),
            root / "qualification" / name,
            project.issues[0].name,
            HELPER,
            *(retry if attempt == 2 and retry else (args.model, args.effort)),
            *([experiment.context] if experiment else []),
        ]

    ready = monotonic()
    queued = arm in ("swarm", "previous")
    if queued:
        binary = args.baseline if arm == "previous" else SWARM
        # Hold grouping constant across the two queues. Newer planners can
        # collapse a dependency pair and eliminate the resume we want to test.
        planner = getattr(args, "baseline", None) if getattr(args, "complex", False) else None
        ref = run_swarm(repo, work, project, runner, calls, live=args.mode == "live", groups=groups,
                        planner=planner, retry_failed=retry_failed,
                        binary=binary, sessions=False,
                        dynamic=getattr(experiment, "dynamic", False), timeout=timeout,
                        pair_modules=bool(experiment and experiment.chains))
    else:
        ref = run_baseline(repo, work, project, runner, calls, arm == "solo", timeout=timeout,
                           retry_failed=retry_failed)
    done = monotonic()
    diff = helper("git", repo, "diff", "main", ref)
    (work / "review.diff").write_bytes(diff)
    changed = set(git(repo, "diff", "--name-only", "main", ref).splitlines())
    scope = changed <= {i.path for i in project.issues}
    timing = {}
    if scope and experiment:
        from hybrid import parallel_grade

        score, timing = parallel_grade(repo, ref, work, project, work.parent / "checks" / name)
    else:
        score = grade(repo, ref, work / "grade", project, final=True) if scope else None
    if scope and groups is None and not experiment:
        from verification import verify

        score["independent"] = verify(repo, "main", ref, project, work.parent / "checks" / name)
    return {
        **({"verification": timing, "revision": ref} if experiment else {}),
        "groups": [g["members"] for g in json.loads((work / "groups.json").read_bytes())]
        if queued and groups is None
        else None,
        "project": name,
        "arm": arm,
        "base": project.base,
        "mode": args.mode,
        "calls": calls,
        "score": score,
        "scope": scope,
        "tree": git(repo, "rev-parse", ref + "^{tree}"),
        "setup_s": ready - start,
        "run_s": done - ready,
        "grading_s": monotonic() - done,
        "total_s": monotonic() - start,
    }
