"""Local, post-grading queue controls. Replay immutable edits with no model calls."""
import argparse
import json
import os
from pathlib import Path
import re
import shlex
import subprocess
import time

from provider_backlog import BASE, GROUPS, IDS, checks, grade, paths, project, run, save
from provider_replay import groups

PROFILES = ("suite", "scoped")
SOURCES = ("1-helium", "1-luna-medium")


def validated_modules(trial, dest):
    record = json.loads((trial / "results.json").read_text())
    tip = record["tip"]
    if record["base"] != BASE or not re.fullmatch("[0-9a-f]{40}", tip):
        raise ValueError("expected a frozen Boltons commit")
    dest.mkdir()
    for path in paths(IDS):
        repo = trial / "repo"
        if not run.git(repo, "ls-tree", tip, "--", path).startswith(b"100644 blob "):
            raise ValueError(f"unexpected mode for {path}")
        if int(run.git(repo, "cat-file", "-s", tip + ":" + path)) > 1048576:
            raise ValueError(f"oversized blob for {path}")
        module = dest / path
        module.parent.mkdir(exist_ok=True)
        module.write_bytes(run.git(repo, "show", tip + ":" + path))
    return record


def replay(root, source, profile, binary, controls):
    os.environ["UV_NO_CACHE"] = "1"
    trial = root / source
    out = root / f"replay-{source}-{profile}"
    out.mkdir(mode=0o700)
    repo, frozen = out / "repo", out / "frozen"
    original = validated_modules(trial, frozen)
    run.checkout(trial / "repo", repo, BASE)
    scripts = checks(controls)
    for key, body in scripts.items():
        (out / (key + ".sh")).write_text(body)

    def command(key):
        return shlex.join(["sh", str(out / (key + ".sh"))])

    tasks = []
    lines = ["set -eu", 'case "$SWARM_WORKER_INDEX" in']
    partition = GROUPS[5] if profile == "suite" else list(groups())
    for idx, group in enumerate(partition, 1):
        files = paths(group)
        task = out / f"part-{idx}.md"
        header = ["---", f"name: part-{idx}"]
        if profile == "scoped":
            checks_for_group = [command(prefix + project.key(i)) for i in group
                                for prefix in ("", "private-")]
            header.append("accept: " + " && ".join(checks_for_group))
        task.write_text("\n".join([*header, "---", "Replay " + ", ".join(files), ""]))
        tasks.append(str(task))
        lines.append(f"{idx})")
        for path in files:
            lines.append("cat " + shlex.quote(str(frozen / path)) + " > " + shlex.quote(path))
        lines.append(";;")
    runner = out / "replay.sh"
    runner.write_text("\n".join([*lines, "*) exit 2 ;;", "esac", ""]))
    cmd = [str(binary), "run", str(repo), "review", str(out / "run"), command("gate"),
           "--jobs", "5", "--profile", "safe", "--train", "--no-auto-merge", "--no-memory",
           "--no-broker", "--no-slots", "--no-governor", "--no-sandbox", "--gate-wrapper",
           shlex.join(["sh", str(run.WRAPPER)]), "--timeout", "360", "--max-spawn", "0",
           *tasks, "--", "sh", str(runner)]
    start = time.monotonic()
    with (out / "run.log").open("w") as log:
        proc = subprocess.run(cmd, env=dict(os.environ, SWARM_HOME=str(out / "home"), UV_NO_CACHE="1"),
                              stdout=log, stderr=subprocess.STDOUT)
    elapsed = round(time.monotonic() - start, 2)
    summary = json.loads((out / "run/summary.json").read_text())
    tip = summary["verified_tip"]
    if not re.fullmatch("[0-9a-f]{40}", tip) or run.git(repo, "rev-parse", "review").decode().strip() != tip:
        raise ValueError("replay tip differs from run record")
    changed = run.git(repo, "diff", "--name-only", "--no-renames", "-z", BASE, tip).decode().split("\0")[:-1]
    for path in changed:
        if (path not in paths(IDS) or not run.git(repo, "ls-tree", tip, "--", path).startswith(b"100644 blob ")
                or run.git(repo, "show", tip + ":" + path) != (frozen / path).read_bytes()):
            raise ValueError(f"unexpected replay edit {path}")
    save(out / "frozen.json", dict(base=BASE, model=original["model"], effort="medium",
         source_tip=original["tip"], tip=tip, profile=profile, seconds=elapsed, status=proc.returncode,
         landed=summary["landed"], tasks=len(tasks), changed=changed))
    grade(out, controls)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for arg in ("root", "swarm", "controls"):
        parser.add_argument(arg, type=lambda s: Path(s).resolve())
    parser.add_argument("--source", choices=SOURCES, required=True)
    parser.add_argument("--profile", choices=PROFILES, required=True)
    args = parser.parse_args()
    replay(args.root, args.source, args.profile, args.swarm, args.controls)
