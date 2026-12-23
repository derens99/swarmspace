"""Protocol lab: compare ways of integrating concurrent agents' work.

  init   <dir>                      create the fixture Git repository
  pave   <repo> <runner...>         one agent restructures the repo for the task set
  stage  <repo> <run>               private clones for agents started by hand
  collect <run>                     package those clones as submissions
  replay <run> <repo> <out> ...     integrate a run's submissions under a protocol
  accept <repo> <rev>               held-out per-task checks on a revision
  arms                              list registered benchmark protocol arms

See README.md in this directory.
"""
import argparse
import json
import pathlib
import re
import shutil
import subprocess
import sys
import tempfile
import time

HERE = pathlib.Path(__file__).resolve().parent
FIXTURE = HERE / "fixture"
FIXTURES = ["fixture", "fixture-hard", "fixture-scale", "fixture-sabotage"]
DEFAULT_FIXTURES = ["fixture", "fixture-hard"]
DEFAULT_ARMS = ["union-repair", "land", "batch", "land-union"]
ARMS = {
    # Existing baseline arms (kept intact)
    "union-repair": ["--union", "--repair"],
    "land": ["--land"],
    "batch": ["--batch", "--union", "--repair"],
    "land-union": ["--land", "--union"],
    # New mechanism arms
    "union-append-only": ["--union=append-only", "--repair"],
    "land-append-only": ["--land", "--union=append-only"],
    "gate-lanes": ["--land", "--gate-lanes", "4"],
    "protect-semantic": ["--union", "--repair", "--protect", "tests", "--protect-mode", "semantic"],
    "protect-strict": ["--union", "--repair", "--protect", "tests", "--protect-mode", "strict"],
    "hedge": ["--land", "--hedge"],
    "warm-workers": ["--land", "--warm-workers"],
}

TEST = "python3 -m unittest discover -s tests -t ."
GIT = ["git", "-c", "user.name=Swarmspace", "-c", "user.email=swarmspace@localhost",
       "-c", "commit.gpgsign=false", "-c", "core.hooksPath=/dev/null"]


def git(cwd, *args, check=True):
    done = subprocess.run([*GIT, *args], cwd=cwd, capture_output=True, text=True)
    if check and done.returncode:
        sys.exit(f"git {' '.join(args)} failed in {cwd}:\n{done.stderr}")
    return done.stdout.strip() if check else done


def tests_pass(tree, log=None):
    done = subprocess.run(TEST, shell=True, cwd=tree, capture_output=True, text=True)
    for cache in pathlib.Path(tree).rglob("__pycache__"):
        shutil.rmtree(cache, ignore_errors=True)
    if log:
        pathlib.Path(log).write_text(done.stdout + done.stderr)
    return done.returncode == 0, (done.stdout + done.stderr)[-3000:]


def agent(runner, cwd, prompt, log):
    """Run one agent; return (seconds, cost in USD or None)."""
    started = time.time()
    done = subprocess.run(runner, cwd=cwd, input=prompt, capture_output=True, text=True)
    pathlib.Path(log).write_text(done.stdout + done.stderr)
    return time.time() - started, cost_of(done.stdout)


def cost_of(text):
    try:
        return json.loads(text.strip().splitlines()[-1]).get("total_cost_usd")
    except (ValueError, IndexError, AttributeError):
        return None


def init(args):
    target = pathlib.Path(args.dir)
    shutil.copytree(FIXTURE / "repo", target)
    git(target, "init", "--quiet", "-b", "main")
    git(target, "add", "--all")
    git(target, "commit", "--quiet", "-m", "fixture")
    print(git(target, "rev-parse", "HEAD"))


def pave(args):
    tasks = "\n\n".join(f"## Task {i}\n{p.read_text()}"
                        for i, p in enumerate(sorted((FIXTURE / "tasks").glob("*.md")), 1))
    seconds, cost = agent(args.runner, args.repo, (HERE / args.prompt).read_text() + tasks,
                          pathlib.Path(args.repo).with_suffix(".pave.log"))
    ok, tail = tests_pass(args.repo)
    if not ok:
        sys.exit(f"paved repository fails its tests:\n{tail}")
    git(args.repo, "add", "--all")
    git(args.repo, "commit", "--quiet", "-m", "Pave: separate the task set's collision points")
    print(json.dumps({"commit": git(args.repo, "rev-parse", "HEAD"),
                      "pave_s": round(seconds, 1), "pave_usd": cost}))


def submissions(run):
    """(agent id, commit, agent seconds) in the order the run integrated them."""
    for line in (run / "results.tsv").read_text().splitlines():
        if line.startswith("agent-"):
            fields = line.split("\t")
            tree = run / fields[0] / "tree"
            found = git(tree, "rev-parse", "--verify", "--quiet", "refs/swarm/submission",
                        check=False)
            if found.returncode == 0:
                yield fields[0], found.stdout.strip(), float(fields[3])


def unmerged(tree):
    return [p for p in git(tree, "diff", "--name-only", "--diff-filter=U").splitlines() if p]


def union(tree, append_only=False):
    """Resolve each conflicted file by keeping both sides' lines.

    When append_only=True, only pure insert-insert hunks (empty base section
    in diff3) are auto-unioned; in-place rewrites keep diff3 conflict markers.
    """
    all_resolved = True
    for path in unmerged(tree):
        with tempfile.TemporaryDirectory() as scratch:
            stages = []
            for stage in (2, 1, 3):  # ours, base, theirs
                blob = git(tree, "show", f":{stage}:{path}", check=False)
                if blob.returncode:
                    return False
                stages.append(pathlib.Path(scratch, str(stage)))
                stages[-1].write_text(blob.stdout)
            if not append_only:
                merged = subprocess.run(["git", "merge-file", "--union", "-p", *map(str, stages)],
                                        capture_output=True, text=True)
                if merged.returncode:  # a binary file, or another failure: leave the conflict
                    return False
                pathlib.Path(tree, path).write_text(merged.stdout)
                git(tree, "add", "--", path)
            else:
                merged = subprocess.run(["git", "merge-file", "--diff3", "-p", *map(str, stages)],
                                        capture_output=True, text=True)
                if merged.returncode < 0:
                    return False
                out_lines, file_clean = _resolve_diff3_append_only(merged.stdout)
                pathlib.Path(tree, path).write_text("".join(out_lines))
                if file_clean:
                    git(tree, "add", "--", path)
                else:
                    all_resolved = False
    return all_resolved


def _resolve_diff3_append_only(text):
    r"""Auto-union only diff3 conflict hunks whose base section is empty.

    >>> start = "<<<<<<< ours\nFirst\n||||||| base\n"
    >>> end = "=======\nSecond\n>>>>>>> theirs\n"
    >>> _resolve_diff3_append_only(start + end)
    (['First\n', 'Second\n'], True)
    >>> rewrite = start + "==========\n" + end
    >>> _resolve_diff3_append_only(rewrite) == (rewrite.splitlines(keepends=True), False)
    True
    """
    lines = text.splitlines(keepends=True)
    out = []
    i = 0
    clean = True
    while i < len(lines):
        if lines[i].startswith("<<<<<<<"):
            ours_start = i + 1
            j = ours_start
            base_idx = sep_idx = end_idx = None
            while j < len(lines):
                if base_idx is None and lines[j].startswith("|||||||"):
                    base_idx = j
                elif base_idx is not None and sep_idx is None and lines[j].rstrip("\r\n") == "=======":
                    sep_idx = j
                elif lines[j].startswith(">>>>>>>"):
                    end_idx = j
                    break
                j += 1
            if base_idx is not None and sep_idx is not None and end_idx is not None:
                base_lines = lines[base_idx + 1:sep_idx]
                if not base_lines:
                    out.extend(lines[ours_start:base_idx])
                    out.extend(lines[sep_idx + 1:end_idx])
                else:
                    clean = False
                    out.extend(lines[i:end_idx + 1])
                i = end_idx + 1
                continue
        out.append(lines[i])
        i += 1
    return out, clean


def has_markers(tree):
    return bool(git(tree, "grep", "-lE", "^(<<<<<<<|>>>>>>>) ", check=False).stdout.strip())


def stage(args):
    """Create one private clone per task for agents that are started by hand."""
    run = pathlib.Path(args.run).resolve()
    run.mkdir(parents=True)
    repo = pathlib.Path(args.repo).resolve()
    for index, task in enumerate(sorted((FIXTURE / "tasks").glob("*.md")), 1):
        home = run / f"agent-{index}"
        home.mkdir()
        git(run, "clone", "--quiet", str(repo), str(home / "tree"))
        git(home / "tree", "checkout", "--quiet", "--detach")
        shutil.copy(task, home / "task.md")
        print(home / "tree")


def collect(args):
    """Package each staged clone's final tree as refs/swarm/submission."""
    run = pathlib.Path(args.run).resolve()
    lines = ["agent\toutcome\tcheckout_s\tagent_s\tqueue_s\tmerge_s\ttest_s\tcommit"]
    for home in sorted(run.glob("agent-*"), key=lambda h: int(h.name.split("-")[1])):
        tree = home / "tree"
        for cache in tree.rglob("__pycache__"):
            shutil.rmtree(cache, ignore_errors=True)
        base = git(tree, "rev-parse", "HEAD")
        git(tree, "add", "--all")
        tree_id = git(tree, "write-tree")
        if tree_id == git(tree, "rev-parse", "HEAD^{tree}"):
            lines.append(f"{home.name}\tno_changes\t0\t0\t0\t0\t0\t")
            continue
        commit = git(tree, "commit-tree", tree_id, "-p", base, "-m", f"Swarm task {home.name}")
        git(tree, "update-ref", "refs/swarm/submission", commit)
        lines.append(f"{home.name}\tsubmitted\t0\t0\t0\t0\t0\t{commit}")
    (run / "results.tsv").write_text("\n".join(lines) + "\n")
    print("\n".join(lines))


def replay(args):
    """Integrate submissions in order. Exit 3 when a hand-started repair agent is needed;
    run the same command again once that agent has finished."""
    run, out = pathlib.Path(args.run).resolve(), pathlib.Path(args.out).resolve()
    tree, state_path = out / "integration", out / "state.json"
    task_files = sorted((FIXTURE / "tasks").glob("*.md"))
    subs = list(submissions(run))
    if args.order == "reverse":
        subs.reverse()
    if state_path.exists():
        state = json.loads(state_path.read_text())
    else:
        out.mkdir(parents=True)
        git(out, "clone", "--quiet", str(pathlib.Path(args.repo).resolve()), str(tree))
        state = {"tip": git(tree, "rev-parse", "HEAD"), "rows": [], "pending": None}

    def check():
        for cache in tree.rglob("__pycache__"):
            shutil.rmtree(cache, ignore_errors=True)
        if unmerged(tree) or has_markers(tree):
            return "The cherry-pick left conflict markers in: " + ", ".join(unmerged(tree))
        ok, tail = tests_pass(tree, out / "last.test.log")
        return None if ok else "The change applied textually but the tests fail:\n" + tail

    for name, commit, _ in subs[len(state["rows"]):]:
        row = state["pending"]
        if row is None:
            git(tree, "fetch", "--quiet", str(run / name / "tree"), "refs/swarm/submission")
            row = {"agent": name, "textual": "clean", "repaired": False}
            if git(tree, "cherry-pick", "--no-commit", commit, check=False).returncode:
                row["textual"] = "conflict"
                if getattr(args, "union_append_only", False) and union(tree, append_only=True):
                    row["textual"] = "union-append-only"
                elif args.union and union(tree):
                    row["textual"] = "union"
            problem = check()
            row["first_problem"] = (problem or "").split(":")[0] or None
            if problem and args.repair:
                task = task_files[int(name.split("-")[1]) - 1].read_text()
                prompt = out / f"{name}.repair.md"
                prompt.write_text(f"{(HERE / 'repair.md').read_text()}\n# This agent's task\n"
                                  f"{task}\n# What went wrong\n{problem}\n")
                row["repaired"] = True
                state["pending"] = row
                state_path.write_text(json.dumps(state, indent=1))
                print(f"REPAIR NEEDED\ncheckout: {tree}\nprompt: {prompt}")
                sys.exit(3)
        else:
            git(tree, "add", "--all")
            problem = check()
        state["pending"] = None
        git(tree, "add", "--all")
        if problem:
            row["outcome"] = "rejected"
            git(tree, "reset", "--quiet", "--hard", state["tip"])
            git(tree, "clean", "-ffdxq")
        elif not git(tree, "status", "--porcelain"):
            row["outcome"] = "empty"
        else:
            git(tree, "commit", "--quiet", "--no-verify", "-m", f"Swarm task {name}")
            state["tip"] = git(tree, "rev-parse", "HEAD")
            row["outcome"] = "landed"
        state["rows"].append(row)
        state_path.write_text(json.dumps(state, indent=1))
        print(json.dumps(row), flush=True)
    rows = state["rows"]
    summary = {"tip": state["tip"], "landed": sum(r["outcome"] == "landed" for r in rows),
               "submitted": len(rows), "repairs": sum(r["repaired"] for r in rows),
               "accept": accept_rev(tree, state["tip"])}
    summary["tasks_correct"] = sum(v for k, v in summary["accept"].items() if k != "Base")
    behaviour = accept_rev(tree, state["tip"], readme=False)
    summary["tasks_correct_ignoring_readme"] = sum(v for k, v in behaviour.items() if k != "Base")
    (out / "replay.json").write_text(json.dumps({"rows": rows, "summary": summary}, indent=1))
    print(json.dumps(summary))


def accept_rev(repo, rev, readme=True):
    """Run the held-out checks against a revision; return {task: passed}."""
    with tempfile.TemporaryDirectory() as scratch:
        archive = subprocess.run([*GIT, "archive", rev], cwd=repo, capture_output=True, check=True)
        subprocess.run(["tar", "-x", "-C", scratch], input=archive.stdout, check=True)
        done = subprocess.run(
            [sys.executable, "-B", str(FIXTURE / "acceptance" / "test_acceptance.py"), "-v"],
            cwd=scratch, capture_output=True, text=True, env={"PYTHONPATH": scratch, "PATH": "/usr/bin:/bin",
                                                         "ACCEPT_README": "1" if readme else "0"})
    verdicts = {}
    for case, verdict in re.findall(r"\(__main__\.(\w+)[.)][\s\S]*? \.\.\. (\w+)", done.stderr):
        if verdict != "skipped":
            verdicts[case] = verdicts.get(case, True) and (verdict == "ok")
    return verdicts


def accept(args):
    verdicts = accept_rev(args.repo, args.rev)
    print(json.dumps({"passed": sum(verdicts.values()), "of": len(verdicts), **verdicts}))


def list_arms(args):
    if args.json:
        print(json.dumps(ARMS, indent=2))
        return
    print("| Arm | Swarm flags |")
    print("| --- | --- |")
    for name, flags in ARMS.items():
        suffix = " (historical; requires swarm 0.3.0)" if name in ("batch", "hedge") else ""
        print(f"| {name}{suffix} | `{' '.join(flags)}` |")


def main():
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--fixture", default="fixture",
                        help="fixture directory here: " + ", ".join(FIXTURES))
    sub = parser.add_subparsers(required=True)
    p = sub.add_parser("init"); p.add_argument("dir"); p.set_defaults(func=init)
    p = sub.add_parser("pave"); p.add_argument("repo")
    p.add_argument("--prompt", default="pave.md", help="prompt file in this directory")
    p.add_argument("runner", nargs="+")
    p.set_defaults(func=pave)
    p = sub.add_parser("replay")
    p.add_argument("run"); p.add_argument("repo"); p.add_argument("out")
    p.add_argument("--union", action="store_true", help="resolve textual conflicts by union")
    p.add_argument("--union-append-only", action="store_true",
                   help="resolve only append-only (empty-base) diff3 conflict hunks")
    p.add_argument("--order", choices=["arrival", "reverse"], default="arrival")
    p.add_argument("--repair", action="store_true",
                   help="stop for a repair agent on a conflict or red tests")
    p.set_defaults(func=replay)
    p = sub.add_parser("stage"); p.add_argument("repo"); p.add_argument("run")
    p.set_defaults(func=stage)
    p = sub.add_parser("collect"); p.add_argument("run"); p.set_defaults(func=collect)
    p = sub.add_parser("accept"); p.add_argument("repo"); p.add_argument("rev")
    p.set_defaults(func=accept)
    p = sub.add_parser("arms", help="list registered benchmark arms and their swarm flags")
    p.add_argument("--json", action="store_true", help="output arms as JSON")
    p.set_defaults(func=list_arms)
    args = parser.parse_args()
    global FIXTURE
    FIXTURE = HERE / args.fixture
    args.func(args)


if __name__ == "__main__":
    main()
