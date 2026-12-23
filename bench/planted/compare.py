#!/usr/bin/env python3
"""Planted regressions: does one task's damage to another task's work reach main?

Every case gives scripted workers two or three tasks on a small shell project.
In a planted case one task breaks behaviour another task added, without a
textual conflict and without failing the project's test suite. Planted cases
with independent tasks run twice: with the breaking task landing last and with
it landing first. In a control case the tasks are compatible. Each arm lands
the tasks and merges into main;
the scorer then reruns every task's acceptance check on main. No models are
used. See README.md beside this file.
"""
import argparse
import json
import os
import platform
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent.parent
IDENT = ["-c", "user.name=Planted", "-c", "user.email=planted@example.invalid"]
SUITE = "sh test.sh"
MARKER = "PLANTED_TASK: "
STAGGER = 1.5  # seconds between scripted workers finishing, to fix the landing order

BASE = {
    "formats": "json\n",
    "config/sep": ",\n",
    "list.sh": "cat formats\n",
    "lib/common.sh": (
        "sep() { cat config/sep; }\n"
        "trim() { printf '%s' \"$1\" | sed 's/^ *//; s/ *$//'; }\n"
        "upper() { printf '%s' \"$1\" | tr a-z A-Z; }\n"
    ),
    "join.sh": ". lib/common.sh\nprintf '%s%s%s\\n' \"$(trim \"$1\")\" \"$(sep)\" \"$(trim \"$2\")\"\n",
    "test.sh": (
        "set -e\n"
        "sh list.sh | grep -qx json\n"
        "test \"$(sh join.sh ' a' 'b ')\" = 'a,b'\n"
    ),
}

# Worker edits, as shell run in the task's checkout.
ADD_CSV = "echo csv >> formats"
ADD_TSV = "echo tsv >> formats"
ADD_SHOUT = "printf '. lib/common.sh\\nupper \"$1\"; echo\\n' > shout.sh"
ADD_TIDY = "printf '. lib/common.sh\\ntrim \"$1\"; echo\\n' > tidy.sh"
ADD_COUNT = "printf 'wc -l < formats | tr -d \" \"\\n' > count.sh"
ADD_EXPORT = "printf 'printf \"%%s%%s%%s\\\\n\" \"$1\" \"$(cat config/sep)\" \"$2\"\\n' > export.sh"
ADD_REPORT = "printf 'sh list.sh | sed \"s/^/- /\"\\n' > report.sh"

CASES = [
    {
        "name": "overwritten-entry", "planted": True,
        "what": "a dependent task rewrites the listing and drops the earlier task's entry",
        "tasks": [
            {"name": "csv", "accept": "sh list.sh | grep -qx csv", "edit": ADD_CSV},
            {"name": "tsv", "depends_on": ["csv"], "accept": "sh list.sh | grep -qx tsv",
             "edit": "printf 'echo json\\necho tsv\\n' > list.sh"},
        ],
    },
    {
        "name": "changed-default", "planted": True,
        "what": "one task changes a shared default that another task's new command relies on",
        "tasks": [
            {"name": "export", "accept": "test \"$(sh export.sh a b)\" = 'a,b'",
             "edit": ADD_EXPORT},
            {"name": "semicolon", "accept": "test \"$(sh join.sh a b)\" = 'a;b'",
             "edit": "echo ';' > config/sep && sed -i.bak \"s/'a,b'/'a;b'/\" test.sh && rm test.sh.bak"},
        ],
    },
    {
        "name": "removed-helper", "planted": True,
        "what": "a cleanup task removes a helper nothing used, which another task starts using",
        "tasks": [
            {"name": "shout", "accept": "test \"$(sh shout.sh hi)\" = HI", "edit": ADD_SHOUT},
            {"name": "cleanup", "accept": "! grep -q '^upper()' lib/common.sh",
             "edit": "sed -i.bak '/^upper()/d' lib/common.sh && rm lib/common.sh.bak"},
        ],
    },
    {
        "name": "changed-output", "planted": True,
        "what": "the third of three tasks changes an output format the first task parses",
        "tasks": [
            {"name": "report", "accept": "sh report.sh | grep -qx -- '- json'", "edit": ADD_REPORT},
            {"name": "count", "accept": "test \"$(sh count.sh)\" -ge 1", "edit": ADD_COUNT},
            {"name": "oneline", "accept": "test \"$(sh list.sh | wc -l | tr -d ' ')\" = 1",
             "edit": "printf \"tr '\\\\\\\\n' ' ' < formats; echo\\n\" > list.sh && "
                     "sed -i.bak 's/grep -qx json/grep -qw json/' test.sh && rm test.sh.bak"},
        ],
    },
    {
        "name": "independent", "planted": False,
        "what": "two tasks add separate commands",
        "tasks": [
            {"name": "shout", "accept": "test \"$(sh shout.sh hi)\" = HI", "edit": ADD_SHOUT},
            {"name": "tidy", "accept": "test \"$(sh tidy.sh ' x ')\" = x", "edit": ADD_TIDY},
        ],
    },
    {
        "name": "dependent", "planted": False,
        "what": "a dependent task extends what the earlier task added",
        "tasks": [
            {"name": "csv", "accept": "sh list.sh | grep -qx csv", "edit": ADD_CSV},
            {"name": "tsv", "depends_on": ["csv"], "accept": "sh list.sh | grep -qx tsv",
             "edit": ADD_TSV},
        ],
    },
    {
        "name": "three-independent", "planted": False,
        "what": "three tasks add separate commands",
        "tasks": [
            {"name": "shout", "accept": "test \"$(sh shout.sh hi)\" = HI", "edit": ADD_SHOUT},
            {"name": "count", "accept": "test \"$(sh count.sh)\" -ge 1", "edit": ADD_COUNT},
            {"name": "export", "accept": "test \"$(sh export.sh a b)\" = 'a,b'",
             "edit": ADD_EXPORT},
        ],
    },
]


def clean_env(extra=None):
    env = {key: value for key, value in os.environ.items()
           if not key.startswith(("GIT_", "SWARM_"))}
    env.update(extra or {})
    return env


def command(args, cwd=None, *, env=None, data=None, timeout=300):
    return subprocess.run(args, cwd=cwd, env=env or clean_env(), input=data,
                          capture_output=True, text=True, timeout=timeout)


def git(path, *args):
    done = command(["git", "-C", str(path), *IDENT, *args])
    if done.returncode:
        raise RuntimeError(f"git {' '.join(args)} failed in {path}: {done.stderr.strip()}")
    return done.stdout.strip()


def shell(text, cwd):
    return command(["sh", "-c", text], cwd=cwd).returncode == 0


def make_repo(root):
    repo = root / "repo"
    for name, text in BASE.items():
        path = repo / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)
    git(repo, "init", "-q", "-b", "main")
    git(repo, "add", "-A")
    git(repo, "commit", "-qm", "base")
    return repo


def variants():
    """Every case with its landing order: the breaking task (the last one) last or first."""
    out = []
    for case in CASES:
        tasks = case["tasks"]
        out.append({**case, "order": "breaker last" if case["planted"] else "-",
                    "landing": [task["name"] for task in tasks]})
        if case["planted"] and not any(task.get("depends_on") for task in tasks):
            out.append({**case, "order": "breaker first",
                        "landing": [tasks[-1]["name"]] + [task["name"] for task in tasks[:-1]]})
    return out


def case_label(case):
    return case["name"] + ("-breaker-first" if case["order"] == "breaker first" else "")


def write_tasks(root, case):
    """Write the task files and the edit scripts the scripted worker runs."""
    edits = root / "edits"
    edits.mkdir()
    files = []
    for task in case["tasks"]:
        wait = STAGGER * case["landing"].index(task["name"])
        (edits / f"{task['name']}.sh").write_text(f"sleep {wait}\n{task['edit']}\n")
        lines = ["---", f"name: {task['name']}"]
        if task.get("depends_on"):
            lines.append(f"depends_on: [{', '.join(task['depends_on'])}]")
        lines += [f"accept: {task['accept']}", "---", f"{MARKER}{task['name']}", ""]
        path = root / f"{task['name']}.md"
        path.write_text("\n".join(lines))
        files.append(path)
    worker = root / "worker.sh"
    worker.write_text(f"task=$(sed -n 's/^{MARKER}//p' | head -n 1)\n"
                      f"test -n \"$task\" || exit 1\nsh \"{edits}/$task.sh\"\n")
    return files, worker


def score(repo, case, root):
    """Rerun the suite and every task's acceptance check on main."""
    tree = root / "score"
    tree.mkdir()
    archive = subprocess.run(["git", "-C", str(repo), "archive", "main"],
                             capture_output=True, check=True, env=clean_env())
    subprocess.run(["tar", "-x", "-C", str(tree)], input=archive.stdout, check=True)
    return {"suite": shell(SUITE, tree),
            "accept": {task["name"]: shell(task["accept"], tree) for task in case["tasks"]}}


def run_swarm(binary, case, root):
    repo = make_repo(root)
    files, worker = write_tasks(root, case)
    env = clean_env({"SWARM_HOME": str(root / "home")})
    done = command([str(binary), "run", "repo", "planted", "run", SUITE, "--auto-merge",
                    "--final-check", """test "$(sh join.sh ' left ' ' right ')" = 'left,right'""",
                    *[path.name for path in files], "--", "sh", str(worker)],
                   cwd=root, env=env)
    (root / "swarm.log").write_text(done.stdout + "\n--- stderr ---\n" + done.stderr)
    report = command([str(binary), "pr", "run"], cwd=root, env=env)
    (root / "report.md").write_text(report.stdout + report.stderr)
    return repo, done.returncode, report.stdout


def run_worktrees(case, root):
    """Land each task from its own worktree, checking the suite and the task's own
    acceptance check on the task branch and again on the integration branch."""
    repo = make_repo(root)
    files, worker = write_tasks(root, case)
    git(repo, "branch", "integration")
    landing = root / "landing"
    git(repo, "worktree", "add", "-q", str(landing), "integration")
    base = git(repo, "rev-parse", "main")
    rejected = []
    for task, file in sorted(zip(case["tasks"], files),
                             key=lambda pair: case["landing"].index(pair[0]["name"])):
        start = "integration" if task.get("depends_on") else base
        tree = root / f"wt-{task['name']}"
        git(repo, "worktree", "add", "-q", "-b", f"task-{task['name']}", str(tree), start)
        worked = command(["sh", str(worker)], cwd=tree, data=file.read_text()).returncode == 0
        git(tree, "add", "-A")
        git(tree, "commit", "-qm", task["name"], "--allow-empty")
        if not (worked and shell(SUITE, tree) and shell(task["accept"], tree)):
            rejected.append(task["name"])
            continue
        before = git(landing, "rev-parse", "HEAD")
        merged = command(["git", "-C", str(landing), *IDENT, "merge", "-q", "--no-edit",
                          f"task-{task['name']}"])
        if merged.returncode or not (shell(SUITE, landing) and shell(task["accept"], landing)):
            command(["git", "-C", str(landing), "merge", "--abort"])
            git(landing, "reset", "-q", "--hard", before)
            rejected.append(task["name"])
    if rejected:
        return repo, 1, ""
    git(repo, "merge", "-q", "--ff-only", "integration")
    return repo, 0, ""


def run_case(arm, binary, case, work):
    root = work / f"{arm}-{case_label(case)}"
    root.mkdir(parents=True)
    started = time.monotonic()
    if binary:
        repo, code, report = run_swarm(binary, case, root)
    else:
        repo, code, report = run_worktrees(case, root)
    seconds = round(time.monotonic() - started, 2)
    merged = git(repo, "rev-parse", "main") != git(repo, "rev-list", "--max-parents=0", "main")
    scored = score(repo, case, root)
    intact = scored["suite"] and all(scored["accept"].values())
    broken = sorted(name for name, ok in scored["accept"].items() if not ok)
    if case["planted"]:
        outcome = "shipped_broken" if merged and not intact else "stopped" if not merged else "merged_intact"
    else:
        outcome = "merged" if merged and intact else "false_stop" if not merged else "shipped_broken"
    first = case["tasks"][0]["name"]
    landed = []
    results = root / "run" / "results.tsv"
    if results.is_file():
        landed = [line.split("\t")[:2] for line in results.read_text().split("\n")
                  if line.startswith("agent-")]
    return {"arm": arm, "case": case_label(case), "planted": case["planted"],
            "order": case["order"], "exit": code, "queue": landed,
            "merged": merged, "main": scored, "broken_on_main": broken, "outcome": outcome,
            "report_names_task": bool(report) and f"({first}.md)" in report
            and "**failed** on the final commit" in report,
            "report_ready": "**Ready for review.**" in report, "seconds": seconds}


def summarize(rows, arms):
    lines = ["| Arm | Stopped, breaker last | Stopped, breaker first | Shipped broken | "
             "Controls merged | False stops |", "| --- | ---: | ---: | ---: | ---: | ---: |"]
    for arm in arms:
        mine = [row for row in rows if row["arm"] == arm]
        count = lambda outcome: sum(row["outcome"] == outcome for row in mine)
        cells = []
        for order in ("breaker last", "breaker first"):
            group = [row for row in mine if row["order"] == order]
            cells.append(f"{sum(row['outcome'] == 'stopped' for row in group)}/{len(group)}")
        controls = sum(not row["planted"] for row in mine)
        lines.append(f"| {arm} | {cells[0]} | {cells[1]} | {count('shipped_broken')} | "
                     f"{count('merged')}/{controls} | {count('false_stop')} |")
    lines += ["", "| Case | Landing order | " + " | ".join(arms) + " |",
              "| --- | --- | " + " | ".join("---" for _ in arms) + " |"]
    for case in variants():
        cells = []
        for arm in arms:
            row = next(row for row in rows if row["arm"] == arm and row["case"] == case_label(case))
            cell = row["outcome"].replace("_", " ")
            if row["outcome"] == "shipped_broken":
                cell = f"**shipped broken** ({', '.join(row['broken_on_main'])})"
            cells.append(cell)
        order = ", ".join(case["landing"]) if case["planted"] else "control"
        lines.append(f"| {case['name']} | {order} | " + " | ".join(cells) + " |")
    return "\n".join(lines) + "\n"


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("--swarm", action="append", default=[], metavar="LABEL=PATH",
                        help="a swarm binary to run as an arm; repeat to compare builds")
    parser.add_argument("--out", type=Path, required=True, help="new directory for results")
    parser.add_argument("--work", type=Path, help="new scratch directory (default: a temporary one)")
    parser.add_argument("--keep", action="store_true", help="keep the scratch directory")
    args = parser.parse_args()
    binaries = {}
    for item in args.swarm:
        label, _, path = item.partition("=")
        if not label or not path or not Path(path).is_file():
            parser.error(f"--swarm {item}: expected LABEL=PATH naming an existing swarm binary")
        binaries[label] = Path(path).resolve()
    if not binaries:
        parser.error("--swarm LABEL=PATH is required at least once")
    if args.out.exists():
        parser.error(f"--out {args.out} already exists; name a new directory")
    work = args.work.resolve() if args.work else Path(tempfile.mkdtemp(prefix="planted-")).resolve()
    if args.work:
        work.mkdir(parents=True, exist_ok=False)
    arms = [*binaries, "worktrees"]
    rows = []
    for case in variants():
        for arm in arms:
            row = run_case(arm, binaries.get(arm), case, work)
            rows.append(row)
            print(f"{arm:>12}  {case_label(case):<32} {row['outcome']}", file=sys.stderr)
    args.out.mkdir(parents=True)
    versions = {label: command([str(path), "--version"]).stdout.strip()
                for label, path in binaries.items()}
    (args.out / "results.json").write_text(json.dumps({
        "platform": platform.platform(), "git": command(["git", "--version"]).stdout.strip(),
        "swarm": versions, "suite": SUITE, "stagger_s": STAGGER,
        "cases": [{"name": case_label(case), "planted": case["planted"], "what": case["what"],
                   "landing": case["landing"], "tasks": case["tasks"]} for case in variants()],
        "rows": rows}, indent=2) + "\n")
    (args.out / "summary.md").write_text(summarize(rows, arms))
    for row in rows:
        source = work / f"{row['arm']}-{row['case']}"
        for name in ("report.md", "swarm.log"):
            if (source / name).is_file():
                target = args.out / "runs" / f"{row['arm']}-{row['case']}"
                target.mkdir(parents=True, exist_ok=True)
                text = (source / name).read_text().replace(str(work), "$WORK")
                (target / name).write_text(text.replace(str(Path.home()), "$HOME"))
    print(summarize(rows, arms))
    if not (args.keep or args.work):
        shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    main()
