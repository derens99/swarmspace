#!/usr/bin/env python3
"""Score a published live pilot branch against the offline pilot's test oracles."""
import argparse
import json
import tempfile
from pathlib import Path

from pilot import TEST_ARGS, command, fresh_env, gate_command, git, oracle_checks, patch, write_json


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("profile", type=Path)
    parser.add_argument("upstream_history", type=Path)
    parser.add_argument("repo", type=Path)
    parser.add_argument("branch")
    parser.add_argument("output", type=Path)
    parser.add_argument("--tasks", type=int, required=True)
    args = parser.parse_args()

    profile = json.loads(args.profile.read_text())
    tasks = profile["tasks"][:args.tasks]
    if args.tasks < 1 or len(tasks) != args.tasks:
        parser.error("--tasks must select a nonempty prefix of the profile")
    for task in tasks:
        task["oracle"] = patch(args.upstream_history, task["revision"], "tests",
                               profile["patch_context"])
        task["implementation"] = patch(args.upstream_history, task["revision"],
                                       profile["source_path"], profile["patch_context"])
    base = profile["base"]
    tip = git(args.repo, "rev-parse", "--verify", args.branch).stdout.strip()
    git(args.repo, "merge-base", "--is-ancestor", base, tip)
    output = args.output.resolve()
    output.mkdir(parents=True)

    with tempfile.TemporaryDirectory(prefix="sw-score-", dir=output) as directory:
        root = Path(directory)
        checkout = root / "checkout"
        env = fresh_env(root)
        command(["git", "clone", "--quiet", "--no-hardlinks", str(args.repo.resolve()),
                 str(checkout)], env=env)
        git(checkout, "checkout", "--quiet", "--detach", tip, env=env)
        git(checkout, "remote", "remove", "origin", env=env)
        visible = command(gate_command(profile, tasks), checkout, env=env, check=False)
        (output / "visible.log").write_text(visible.stdout + visible.stderr)
        unmodified = command([*TEST_ARGS, "tests"], checkout, env=env, check=False)
        (output / "published-full.log").write_text(unmodified.stdout + unmodified.stderr)

        # Preserve the worker-written tests above and isolate the independent
        # upstream assertions from any edits to the same test files.
        git(checkout, "restore", "--source", base, "--staged", "--worktree", "--", "tests",
            env=env)
        oracle_code, verified = oracle_checks(checkout, tasks, output / "held-out.log", env, profile,
                                              full=profile["full_oracle"])

        git(checkout, "checkout", "--quiet", "--force", "--detach", base, env=env)
        git(checkout, "clean", "-fd", env=env)
        negative_code, negative = oracle_checks(checkout, tasks, output / "negative.log", env,
                                                profile)
        git(checkout, "reset", "--hard", base, env=env)
        git(checkout, "clean", "-fd", env=env)
        for task in tasks:
            git(checkout, "apply", "--whitespace=nowarn", "-", data=task["implementation"], env=env)
        positive_code, positive = oracle_checks(checkout, tasks, output / "positive.log", env,
                                                 profile,
                                                 full=profile["full_oracle"])

    qualified = (negative_code != 0 and not any(negative.values())
                 and positive_code == 0 and all(positive.values()))
    write_json(output / "score.json", {
        "repo": profile["name"], "base": base, "tip": tip,
        "visible_gate_passed": visible.returncode == 0,
        "published_full_suite_passed": unmodified.returncode == 0,
        "held_out_full_suite_passed": oracle_code == 0,
        "qualified": qualified, "held_out": verified,
        "negative_control": negative, "positive_control": positive,
    })
    if not qualified:
        raise RuntimeError(f"Scorer controls failed. See {output}")


if __name__ == "__main__":
    main()
