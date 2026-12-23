"""Matched small-team benchmark. See README.md for prerequisites and protocol."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shlex
import stat
import subprocess
import sys
import tempfile
from concurrent.futures import ThreadPoolExecutor, as_completed
from time import monotonic

from worker import EFFORT, MODEL

HERE = Path(__file__).resolve().parent
FIX = HERE.parent / "protocols/fixture-scale"
CHECK = HERE / "check.sh"
SCORE = FIX / "scoring/score_scale.py"
GATE = 'python -IB -m unittest discover -s tests -t .'
WORKER = ["uv", "run", "--offline", "--no-project", "python", str(HERE / "worker.py")]
TASKS = {2: ["01", "02"], 5: ["03", "04", "05", "06", "07"]}
ARMS = ["swarm", "worktrees", "gastown"]


def digest(data):
    return hashlib.sha256(data).hexdigest()


def write_json(path, value):
    tmp = path.with_suffix(".tmp")
    tmp.write_text(json.dumps(value, indent=2) + "\n")
    tmp.replace(path)


def command(cwd, *args, allow_failure=False, env=None, timeout=60, data=None):
    proc = subprocess.run(args, cwd=cwd, input=data, capture_output=True, timeout=timeout, env=env)
    if proc.returncode and not allow_failure:
        raise RuntimeError((str(cwd), args, proc.returncode, proc.stdout[-600:], proc.stderr[-900:]))
    return proc


def git(repo, *args):
    return command(repo, "git", "-c", "core.hooksPath=/dev/null", *args).stdout.decode().strip()


def prompt(case):
    path, = (FIX / "tasks").glob(case + "-*.md")
    text = path.read_text().split("Run `python3 -m unittest", 1)[0].strip()
    return (text + "\n\nKeep existing behavior, including any rules already implemented. "
            "Work only in this checkout. Leave the changes on disk. Do not commit, use git, "
            "search outside this directory or run commands to test the code. "
            "The coordinator runs the tests. Finish with a one-sentence summary.\n")


def read_record(path):
    with os.fdopen(os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK), "rb") as f:
        st = os.fstat(f.fileno())
        if not stat.S_ISREG(st.st_mode) or st.st_size > 32_000_000:
            raise ValueError(f"invalid record {path}")
        return f.read()


def usage(path):
    events = []
    log = read_record(path)
    for line in log.splitlines():
        if line.startswith(b"{"):
            event = json.loads(line)
            if event.get("type") == "turn.completed":
                events.append(event["usage"])
    if len(events) != 1:
        raise RuntimeError(f"Expected one completed Codex turn in {path}, saw {len(events)}")
    counts = {key: events[0][key] for key in ("input_tokens", "cached_input_tokens", "output_tokens")}
    if any(type(n) is not int or n < 0 for n in counts.values()):
        raise ValueError("invalid token count")
    return dict(counts, log_sha256=digest(log))


def estimate(rows):
    # Standard API equivalent, USD per million tokens. ChatGPT doesn't report a dollar charge.
    cached = sum(r["cached_input_tokens"] for r in rows)
    fresh = sum(r["input_tokens"] for r in rows) - cached
    out = sum(r["output_tokens"] for r in rows)
    if fresh < 0:
        raise ValueError("cached tokens cannot exceed input")
    return round((fresh * .1 + cached * .01 + out * .5) / 1e6, 8)


def export(repo, revision, dest):
    """Export only plain, bounded fixture blobs. No Git metadata or worker symlinks."""
    records = git(repo, "ls-tree", "-rz", revision).rstrip("\0").split("\0")
    if not 1 <= len(records) <= 40:
        raise ValueError("unexpected tree size")
    for rec in records:
        meta, name = rec.split("\t", 1)
        mode, kind, oid = meta.split()
        if mode != "100644" or kind != "blob" or not re.fullmatch(
                r"(?:\.gitignore|SPEC\.md|(?:tests|storefront)/[a-zA-Z0-9_]+\.py)", name):
            raise ValueError(f"unexpected entry {name!r}")
        if int(git(repo, "cat-file", "-s", oid)) > 128_000:
            raise ValueError(f"oversized entry {name!r}")
        path = dest / name
        path.parent.mkdir(exist_ok=True)
        with path.open("xb") as out:
            out.write(command(repo, "git", "cat-file", "blob", oid).stdout)


def gate(repo, rev):
    with tempfile.TemporaryDirectory() as tmp:
        export(repo, rev, Path(tmp))
        return command(tmp, "sh", CHECK, "sh", "-c", GATE, allow_failure=True).returncode == 0


def score(repo, rev, cases):
    result = {}
    for case in ["base", *cases] + (["joint"] if "07" in cases else []):
        with tempfile.TemporaryDirectory() as tmp:
            export(repo, rev, Path(tmp))
            if case == "joint":
                probe = ("import sys; sys.path.insert(0,'.'); from storefront.pricing import calculate_price as p; "
                         "assert p(dict(items=[dict(price=1001,qty=10)],member_tier='gold'))==8559")
                result[case] = command(tmp, "sh", CHECK, "python", "-IB", "-c", probe,
                                       allow_failure=True).returncode == 0
            else:
                line = command(tmp, "sh", CHECK, "python", "-IB", SCORE, case).stdout
                record = json.loads(line)
                if record.get("case") != case or record.get("status") not in ("passed", "failed"):
                    raise ValueError(f"bad score for {case}")
                result[case] = record["status"] == "passed"
    return result


def swarm_run(folder, repo, tasks, previous=None):
    rows_before = previous["workers"] if previous else []
    # Swarm treats an empty patch without a task-specific check as complete.
    # If one occurs, resubmit all pending tasks together from the first tip.
    restart = any(w["status"] == "no_changes" for w in rows_before)
    inputs = tasks
    start = monotonic()
    if restart:
        git(repo, "switch", "--detach", previous["tip"])
        inputs = {w["task"]: tasks[w["task"]] for w in rows_before if w["status"] != "accepted"}
    run = folder / ("run-resume" if previous else "run")
    branch = "codex/resubmitted" if restart else "codex/verified"
    args = ["swarm", "resume", folder / "run", "--no-auto-merge"] if previous and not restart else [
        "swarm", "run", repo, branch, run, GATE, "--jobs", str(len(inputs)),
        "--no-memory", "--no-auto-merge", "--no-broker", "--no-slots", "--timeout", "300",
        "--test-timeout", "60", "--gate-wrapper", shlex.join(["sh", str(CHECK)]),
        *inputs.values(), "--", *WORKER]
    proc = command(folder, *args, allow_failure=True, timeout=650)
    elapsed = monotonic() - start
    (folder / (run.name + ".log")).write_bytes(proc.stdout + proc.stderr)
    if proc.returncode not in [0, 1] or not (run / "summary.json").exists():
        raise RuntimeError(f"Swarm failed, see {run}.log")
    summary = json.loads(read_record(run / "summary.json"))
    rows = []
    for line in read_record(run / "results.tsv").decode().splitlines():
        if line.startswith("agent-"):
            parts = line.split("\t")
            index = int(parts[0].split("-")[1]) - 1
            rows.append(dict(task=list(inputs)[index], status=parts[1], worker_s=float(parts[3]),
                             **usage(run / parts[0] / "agent.log")))
    if (not previous and len(rows) != len(tasks)) or not rows:
        raise ValueError("incomplete Swarm worker records")
    tip = summary["verified_tip"]
    if summary["publication"]["status"] != "noop" and git(
            repo, "rev-parse", "refs/heads/" + summary["branch"]) != tip:
        raise ValueError("Swarm branch differs from verified commit")
    record = phase(repo, tip, rows, elapsed, summary["gates"], tasks)
    if restart:
        record["resubmitted"] = list(inputs)
    return record


def phase(repo, tip, rows, elapsed, gates, tasks):
    started = monotonic()
    visible = gate(repo, tip)
    grades = score(repo, tip, list(tasks))
    return dict(tip=tip, tree=git(repo, "rev-parse", tip + "^{tree}"),
                wall_s=round(elapsed, 3), scoring_s=round(monotonic()-started, 3),
                gates=gates, visible=visible, held_out=grades, workers=rows,
                estimated_usd=estimate(rows))


def setup(args):
    lab = args.lab.resolve()
    os.environ.update(SWARM_HOME=str(lab / "swarm_home"), MATCH_PYTHON=sys.executable,
                      GIT_CONFIG_GLOBAL="/dev/null", GIT_CONFIG_NOSYSTEM="1",
                      GIT_AUTHOR_NAME="Test Operator", GIT_AUTHOR_EMAIL="bench@example.invalid",
                      GIT_COMMITTER_NAME="Test Operator", GIT_COMMITTER_EMAIL="bench@example.invalid")
    cli = os.environ.get("MATCH_CODEX") or os.environ["CODEX_APP_RUNTIME_CLI_PATH"]
    os.environ["MATCH_CODEX"] = cli
    login = command(lab, cli, "login", "status")
    if b"Logged in using ChatGPT" not in login.stderr + login.stdout:
        raise ValueError("ChatGPT login required")
    name = f"{args.arm}-{args.workers}-{args.rep}"
    folder = lab / name
    folder.mkdir()
    tasks = {}
    for case in TASKS[args.workers]:
        path = folder / (case + ".md")
        path.write_text(prompt(case))
        tasks[case] = path
    repo = folder / "repo"
    git(lab, "init", "-q", "-b", "main", str(repo))
    git(repo, "fetch", "-q", str(lab / "trial"), "refs/heads/main")
    git(repo, "checkout", "-q", "-B", "main", "FETCH_HEAD")
    result = dict(arm=args.arm, size=args.workers, rep=args.rep, model=MODEL, effort=EFFORT,
                  version=command(lab, cli, "--version").stdout.decode().strip(),
                  base=git(repo, "rev-parse", "HEAD"),
                  prompts={k: digest(p.read_bytes()) for k, p in tasks.items()}, phases=[])
    return lab, folder, repo, tasks, result


def gt(cwd, *args):
    """Run Gas Town against the benchmark's own HQ and local file remotes."""
    env = dict(os.environ, HOME=str(LAB/"home"), GIT_CONFIG_GLOBAL=str(LAB/"home/.gitconfig"),
               GIT_TERMINAL_PROMPT="0", DOLT_CLI_DISABLE_METRICS="1", GT_TELEMETRY_DISABLED="1",
               BEADS_NO_DAEMON="1")
    proc = command(cwd, *args, env=env, timeout=120)
    with (LAB/"operations.log").open("ab") as f:
        f.write((str(cwd) + " " + shlex.join(args) + "\n").encode() + proc.stdout + proc.stderr)
    return proc.stdout.decode().strip()


def prepare(args, folder, repo, tasks):
    if args.arm == "gastown":
        rig = "market" + str(args.workers) + str(args.rep)
        remote = folder / "store.git"
        git(folder, "init", "--bare", "-q", "-b", "main", str(remote))
        git(repo, "push", "-q", str(remote), "main")
        gt(LAB/"hq", "gt", "rig", "add", rig, remote.as_uri(), "--prefix", "m" + rig[6:],
           "--branch", "main")
        names = ["build" + case for case in tasks]
        gt(LAB/"hq", "gt", "crew", "add", *names, "--rig", rig, "--branch")
        root = LAB / "hq" / rig
        return rig, root / "refinery/rig", [root/"crew"/name for name in names]
    pool = os.environ["MATCH_POOL"]
    trees = [Path(f"{pool}-{n}/storefront") for n in range(1, len(tasks) + 1)]
    for tree in trees:
        if not tree.is_dir() or not git(tree, "rev-parse", "--path-format=absolute",
                                          "--git-common-dir") == str(LAB / "trial/.git"):
            raise ValueError(f"unexpected worktree {tree}")
        if git(tree, "status", "--porcelain"):
            raise ValueError(f"refusing to reuse dirty worktree {tree}")
        git(tree, "switch", "--detach", "main")
    return None, repo, trees


def execute(tree, job, log):
    start = monotonic()
    p = command(tree, *WORKER, data=job.read_bytes(), allow_failure=True, timeout=300)
    elapsed = monotonic() - start
    log.write_bytes(p.stdout + p.stderr)
    stats = usage(log)
    return dict(task=job.stem, worker_s=round(elapsed, 3), **stats)


def submit(tree, folder, case, rig, ref, retry):
    git(tree, "add", "--", "SPEC.md", "storefront", "tests")
    if not git(tree, "diff", "--cached", "--name-only"):
        return None, None
    git(tree, "commit", "-qm", f"Task {case}")
    head = git(tree, "rev-parse", "HEAD")
    if not rig:
        saved = "codex/" + folder.name + "-" + case + ("-retry" if retry else "")
        git(tree, "branch", saved, head)
        git(ref, "fetch", "-q", str(LAB/"trial"), "refs/heads/" + saved)
        return head, None
    branch = git(tree, "branch", "--show-current")
    if not re.fullmatch("crew/build[0-9]+", branch):
        raise ValueError(f"unexpected branch {branch}")
    git(tree, "push", "-q", "origin", "HEAD")
    issue = gt(LAB/"hq", "bd", "create", f"{rig} task {case}", "-t", "task", "--silent")
    if not re.fullmatch(r"hq-[a-z0-9-]+", issue):
        raise ValueError(f"unexpected issue {issue}")
    gt(tree, "gt", "mq", "submit", "--issue", issue, "--no-cleanup")
    git(ref, "fetch", "-q", "origin")
    queue = json.loads(gt(ref, "gt", "refinery", "ready", rig, "--json"))
    mr, = [row for row in queue["ready"] if row["Branch"] == branch and row["SourceIssue"] == issue
           and row["Rig"] == rig and row["Target"] == "main"]
    if git(ref, "rev-parse", "origin/" + branch) != head:
        raise ValueError("queue tip changed")
    gt(ref, "gt", "refinery", "claim", mr["ID"])
    return head, mr["ID"]


def integrate(repo, head):
    previous = git(repo, "rev-parse", "HEAD")
    p = command(repo, "git", "-c", "core.hooksPath=/dev/null", "cherry-pick", head,
                allow_failure=True)
    if p.returncode:
        if not git(repo, "diff", "--name-only", "--diff-filter=U"):
            raise RuntimeError(p.stderr)
        git(repo, "cherry-pick", "--abort")
        return "conflict"
    if not gate(repo, "HEAD"):
        # Only undo the candidate we just committed in our private integration repository.
        git(repo, "reset", "--keep", previous)
        return "tests_failed"
    return "accepted"


def comparison_run(folder, ref, trees, rig, tasks, pending, retry):
    rows = []
    started = monotonic()
    if not gate(ref, "HEAD"):
        raise RuntimeError("baseline failed")
    tests = 1
    if retry:
        for case in pending:
            tree = trees[list(tasks).index(case)]
            if rig:
                git(tree, "fetch", "-q", "origin")
                git(tree, "switch", "-c", "crew/build9" + case, "--no-track", "origin/main")
            else:
                git(tree, "fetch", "-q", str(ref), "HEAD")
                git(tree, "switch", "--detach", "FETCH_HEAD")
    with ThreadPoolExecutor(max_workers=len(pending)) as workers:
        jobs = {}
        for case in pending:
            tree = trees[list(tasks).index(case)]
            log = folder / (case + ("-retry" if retry else "") + ".log")
            jobs[workers.submit(execute, tree, tasks[case], log)] = tree
        for future in as_completed(jobs):
            row = future.result()
            head, mr = submit(jobs[future], folder, row["task"], rig, ref, retry)
            row["status"] = integrate(ref, head) if head else "no_changes"
            if row["status"] in ["accepted", "tests_failed"]:
                tests += 1
            if rig and mr:
                row["mr"] = mr
                if row["status"] == "accepted":
                    git(ref, "push", "-q", "origin", "HEAD:main")
                    gt(ref, "gt", "mq", "post-merge", rig, mr, "--skip-branch-delete")
                else:
                    gt(ref, "gt", "mq", "reject", rig, mr, "--reason", row["status"])
            rows.append(row)
    tip = git(ref, "rev-parse", "HEAD")
    return phase(ref, tip, rows, monotonic() - started, tests, tasks)


def run(args):
    global LAB
    LAB, folder, repo, tasks, result = setup(args)
    if args.arm != "swarm":
        start = monotonic()
        rig, ref, trees = prepare(args, folder, repo, tasks)
        result["workspace_setup_s"] = round(monotonic()-start, 3)
        for tree in trees:
            if git(tree, "rev-parse", "HEAD") != result["base"]:
                raise RuntimeError("different initial commits")
    pending = list(tasks)
    for retry in (False, True):
        if not pending:
            break
        if args.arm == "swarm":
            record = swarm_run(folder, repo, tasks, result["phases"][0] if retry else None)
        else:
            record = comparison_run(folder, ref, trees, rig, tasks, pending, retry)
        if sorted(r["task"] for r in record["workers"]) != sorted(pending):
            raise ValueError("unexpected worker set")
        pending = [r["task"] for r in record["workers"] if r["status"] != "accepted"]
        result["phases"].append(record)
        write_json(folder / "result.json", result)
        print(folder.name, record["wall_s"], record["held_out"], pending, flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("lab", type=Path)
    parser.add_argument("arm", choices=ARMS)
    parser.add_argument("workers", type=int, choices=TASKS)
    parser.add_argument("rep", type=int, choices=range(1, 10))
    run(parser.parse_args())
