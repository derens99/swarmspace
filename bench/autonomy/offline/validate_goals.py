"""Check every live ablation goal against its pinned commit and a private reference patch.

For each goal: at the base commit the gate passes and the public example and
the hidden check fail; with <references>/<key>.patch applied all three pass;
the patch touches exactly the goal's files; and with only one group's half of
the patch applied the hidden check fails. Calls no model.
"""
import argparse
from pathlib import Path
import subprocess
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from goals import BASES, LIVE, problems
from run import HERE, WRAPPER, checkout, git


def run_check(goal, kind, tree, scratch):
    file = scratch/(kind + ".sh")
    file.write_text(goal.checks[kind])
    with (scratch/(kind + ".log")).open("ab") as log:
        return subprocess.run(["sh", str(WRAPPER), "sh", str(file)], cwd=tree,
                              stdout=log, stderr=log, timeout=120).returncode


def apply(tree, patch, files=None):
    include = [f"--include={name}" for name in files or []]
    git(tree, "apply", *include, str(patch))


def validate(key, goal, source, patch, root):
    found = []
    scratch = root/"scratch"
    scratch.mkdir()

    def expect(label, tree, want):
        for kind, ok in want.items():
            code = run_check(goal, kind, tree, scratch)
            # A check may only pass (0) or report a mismatch (1).
            if code not in (0, 1) or (code == 0) != ok:
                found.append(f"{label}: {kind} exited {code}, expected {'0' if ok else '1'}")

    base = root/"base"
    checkout(source, base, BASES[goal.source])
    expect("base", base, dict(gate=True, example=False, hidden=False))
    if not patch.is_file():
        return found + [f"no reference patch at {patch}"]

    full = root/"full"
    checkout(source, full, BASES[goal.source])
    apply(full, patch)
    changed = set(git(full, "diff", "--name-only").decode().split())
    if changed != set(goal.files):
        found.append(f"the reference changes {sorted(changed)}, not exactly the goal's files")
    expect("reference", full, dict(gate=True, example=True, hidden=True))

    for index, group in enumerate(goal.groups, 1):
        half = root/f"half{index}"
        checkout(source, half, BASES[goal.source])
        apply(half, patch, group)
        expect(f"group {index} alone", half, dict(hidden=False))
    return found


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("references", type=Path, help="private directory holding <key>.patch files")
    p.add_argument("--swift-app", type=Path, help="the Swift/Xcode app checkout")
    p.add_argument("keys", nargs="*", help="goals to check (default: all)")
    args = p.parse_args()
    if HERE.parents[1] in args.references.resolve().parents:
        p.error(f"{args.references} is inside the repository; reference solutions must stay outside it")
    failures = problems(LIVE)
    for key in args.keys or sorted(LIVE):
        goal = LIVE[key]
        source = HERE.parents[1] if goal.source == "swarmspace" else args.swift_app
        if source is None:
            p.error(f"{key} needs --swift-app")
        with tempfile.TemporaryDirectory(dir="/private/tmp", prefix="swarm-goal-") as tmp:
            found = validate(key, goal, source.resolve(), args.references/f"{key}.patch", Path(tmp))
        print(key, goal.category, "ok" if not found else "FAILED", flush=True)
        failures += [f"{key}: {text}" for text in found]
    for text in failures:
        print(" ", text)
    sys.exit(1 if failures else 0)


if __name__ == "__main__":
    main()
