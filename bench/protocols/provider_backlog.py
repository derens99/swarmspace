"""Run one fixed five-worker Boltons backlog. Grade frozen tips separately."""
import argparse
import json
import os
import re
from pathlib import Path
import shlex
import shutil
import subprocess
import sys
import time

from luna_width import BASE, GROUPS, IDS, checks, paths, project, run, save, write_tasks

SCRIPT = Path(__file__).resolve()
LEVELS = ("low", "medium", "high", "xhigh", "max")
FAMILIES = {
    "helium": ("gemini-helium", LEVELS[:4]),
    "neon": ("gemini-4-neon", LEVELS[:4]),
    "carbon": ("gemini-4-carbon", LEVELS[:3]),
    "sonnet": ("claude-sonnet-5-5", LEVELS[:3]),
    "terra": ("gpt-6.1-terra", LEVELS),
    "sol": ("gpt-6.2-sol", LEVELS),
    "luna": ("gpt-6-luna", LEVELS[:5]),
}


def cell_id(family, level):
    # Retain the original on-disk identifiers, including luna-medium.
    return family if level == "medium" and family != "luna" else f"{family}-{level}"


CELLS = [cell_id(family, level) for family, (_, levels) in FAMILIES.items() for level in levels]
AGY = {cell_id(family, level): f"{model}-{level}" for family, (model, levels) in FAMILIES.items()
       for level in levels if not model.startswith("gpt-")}
MODELS = {cell: AGY.get(cell, FAMILIES[cell.split("-")[0]][0]) for cell in CELLS}
MODELS["astra"] = MODELS["astra-low"] = "gpt-6.3-astra"  # standalone trials only


def effort(provider):
    return provider.partition("-")[2] or "medium"


def worker(provider, *, task=None):
    index = int(os.environ["SWARM_WORKER_INDEX"])
    files = paths(GROUPS[5][index - 1])
    if provider.startswith("sonnet"):
        # In headless Antigravity, Bash commands are denied even for search.
        prompt = ("You have Read and Edit tools only. First call Read for each file listed below, "
                  "use the absolute paths. If too large, use Read offset and limit. Never use Bash, "
                  "including for grep, find or wc. Use only Read and Edit, no shell, git, delegation, "
                  "network or tests. The coordinator runs tests. Make all changes via Edit and then finish.\n"
                  + "\n".join(str(Path.cwd() / file) for file in files) + "\n")
    else:
        prompt = ("Edit only these existing files in this checkout: " + ", ".join(files)
                  + ". Use local file reading and editing only. No network, git, delegation, "
                  "tests or external resources. The coordinator tests your changes. "
                  "Implement every assigned requirement. Finish after editing.\n")
    prompt += sys.stdin.read() if task is None else task
    return invoke(provider, prompt, files)


def invoke(provider, prompt, files, *, audit=False):
    if provider in AGY:
        allow = [f"{op}({Path.cwd() / file})" for file in files
                 for op in ("read_file", "write_file", "edit_file")]
        cmd = ["agy", "--no-server", "--sandbox", "--mode", "accept-edits",
               "--settings", json.dumps({"permissions": {"allow": allow}}),
               "--model", MODELS[provider], "--effort", effort(provider), "--print-timeout", "350s",
               "--output-format", "json", "-p", prompt]
    else:
        cmd = [os.environ.get("CODEX_APP_RUNTIME_CLI_PATH", "codex"), "-a", "never", "exec",
               "--ephemeral", "--ignore-user-config", "--ignore-rules", "--disable", "multi_agent",
               "--disable", "multi_agent_v2", "-m", MODELS[provider], "-c", 'web_search="disabled"',
               "-c", f'model_reasoning_effort="{effort(provider)}"', "--sandbox", "workspace-write", "--json", "-"]
    proc = subprocess.run(cmd, input="" if provider in AGY else prompt,
                          stdout=subprocess.PIPE, text=True)
    if proc.returncode:
        return proc.returncode
    if provider in AGY:
        result = json.loads(proc.stdout)
        if result.get("status") != "SUCCESS":
            print("Antigravity turn failed", file=sys.stderr)
            return 1
        print(proc.stdout, end="")
    else:
        turns = [json.loads(line) for line in proc.stdout.splitlines() if line.strip()]
        if provider == "astra-low":
            items = [e["item"]["type"] for e in turns if e.get("type") == "item.completed"]
            print("SWARM_BENCH_ACTIONS " + json.dumps({
                key: items.count(key) for key in ("command_execution", "file_change")
            }), file=sys.stderr)
        if audit:
            # Private audit trail, excluded from the dashboard and exported results.
            print("LAB_PROMPT " + json.dumps(prompt), file=sys.stderr)
            for event in turns:
                if event.get("type") != "item.completed":
                    continue
                item = event.get("item", {})
                if item.get("type") == "command_execution":
                    print("LAB_COMMAND " + json.dumps(item["command"]), file=sys.stderr)
                    if ".swarm/accept" in item["command"]:
                        print("LAB_ACCEPT " + json.dumps(item.get("exit_code")), file=sys.stderr)
        if not turns or turns[-1].get("type") != "turn.completed":
            raise ValueError("missing completed Codex turn")
        # Keep the final message usable by property and assessment callers.
        messages = [e["item"]["text"] for e in turns if e.get("type") == "item.completed"
                    and e["item"]["type"] == "agent_message"]
        print(messages[-1] if messages else "")
        print("SWARM_BENCH_USAGE " + json.dumps(turns[-1]["usage"]), file=sys.stderr)
    return 0


# Parse source only, without importing candidate modules or following redirects.
SYNTAX = """import ast, os, stat
root = os.open('boltons', os.O_DIRECTORY | os.O_NOFOLLOW)
for name in os.listdir(root):
    if name.endswith('.py'):
        flags = os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK
        with os.fdopen(os.open(name, flags, dir_fd=root), 'rb') as f:
            if not stat.S_ISREG(os.fstat(f.fileno()).st_mode):
                raise ValueError(name)
            source = f.read(1048577)
            if len(source) > 1048576:
                raise ValueError(name)
            ast.parse(source, filename=name)
"""


def trial(root, source, binary, provider):
    root.mkdir(mode=0o700)
    repo = root / "repo"
    run.checkout(source, repo, BASE)
    tasks = write_tasks(root, 5, {project.key(i): ":" for i in IDS})
    (root / "public.sh").unlink()  # public examples are in the prompts
    return dispatch(root, binary, provider, tasks, [str(SCRIPT), "worker", provider])


def dispatch(root, binary, provider, tasks, runner, *, collaboration=None, jobs=5, preparation_s=None):
    repo = root / "repo"
    gate = shlex.join([*run.UV, "-c", SYNTAX])
    cmd = [str(binary), "run", str(repo), "review", str(root / "run"), gate, "--jobs", str(jobs),
           "--train", "--no-auto-merge", "--no-memory", "--no-broker", "--no-slots",
           "--no-governor", "--no-sandbox", "--gate-wrapper", shlex.join(["sh", str(run.WRAPPER)]),
           "--timeout", "360", "--max-spawn", "0"]
    if collaboration:
        cmd.extend(["--collaboration", collaboration])
    cmd.extend([*tasks, "--", *run.UV, *runner])
    start = time.monotonic()
    with (root / "run.log").open("w") as log:
        proc = subprocess.run(cmd, env=dict(os.environ, SWARM_HOME=str(root / "home")),
                              stdout=log, stderr=subprocess.STDOUT)
    elapsed = round(time.monotonic() - start, 2)
    summary = json.loads((root / "run/summary.json").read_text())
    tip = summary["verified_tip"]
    if not re.fullmatch("[0-9a-f]{40}", tip) or run.git(repo, "rev-parse", "review").decode().strip() != tip:
        raise ValueError("review tip differs from run record")
    changed = run.git(repo, "diff", "--name-only", "--no-renames", "-z", BASE, tip).decode().split("\0")[:-1]
    if not set(changed) <= set(paths(IDS)):
        raise ValueError(f"unexpected files in {tip}")
    for path in changed:
        if (not run.git(repo, "ls-tree", tip, "--", path).startswith(b"100644 blob ")
                or int(run.git(repo, "cat-file", "-s", tip + ":" + path)) > 1024 * 1024):
            raise ValueError(f"invalid file in {tip}")
    result = dict(model=MODELS[provider], base=BASE, effort=effort(provider), seconds=elapsed,
                  tip=tip, status=proc.returncode, landed=summary["landed"], changed=changed)
    if preparation_s is not None:
        result.update(preparation_s=round(preparation_s, 4), dispatch_s=elapsed,
                      seconds=round(elapsed + preparation_s, 2))
    save(root / "frozen.json", result)
    print(result, flush=True)
    return result


def materialize(root, controls, name):
    result = json.loads((root / "frozen.json").read_text())
    tree = root / name
    tree.mkdir()
    for path in paths(IDS):
        dest = tree / path
        dest.parent.mkdir(exist_ok=True)
        dest.write_bytes(run.git(root / "repo", "show", result["tip"] + ":" + path))
    for path in (controls / "base/boltons").glob("*.py"):
        if not (tree / "boltons" / path.name).exists():
            shutil.copyfile(path, tree / "boltons" / path.name)
    return result, tree


def grade(root, controls, issues=IDS):
    result, tree = materialize(root, controls, "submission")
    # Use temporary storage for uv's lock files inside each wrapped probe.
    selected = {prefix + project.key(i) for i in issues for prefix in ("", "private-")}
    scripts = {name: "export UV_NO_CACHE=1\n" + script
               for name, script in checks(controls).items() if name == "gate" or name in selected}
    scores = {}
    for check in scripts:
        code = project.probe(root, tree, scripts, check, "grade")
        if code not in (0, 1):
            raise RuntimeError(f"{check} exited {code}")
        scores[check] = code == 0
    result["checks"] = scores
    result["complete"] = [k for i in issues if scores["gate"] and scores[k := project.key(i)]
                          and scores["private-" + k]]
    save(root / "results.json", result)
    print(result["model"], result["complete"])


if __name__ == "__main__":
    if sys.argv[1:2] == ["worker"]:
        sys.exit(worker(sys.argv[2]))
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path)
    group = parser.add_mutually_exclusive_group(required=True)
    group.add_argument("--grade", type=Path)
    group.add_argument("--provider", choices=MODELS)
    parser.add_argument("--source", type=Path)
    parser.add_argument("--swarm", type=Path)
    args = parser.parse_args()
    if args.grade:
        grade(args.root.resolve(), args.grade.resolve())
    elif args.source and args.swarm:
        trial(args.root.resolve(), args.source.resolve(), args.swarm.resolve(), args.provider)
    else:
        parser.error("trial requires --source and --swarm")
