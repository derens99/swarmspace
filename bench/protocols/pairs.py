"""Pairwise checks on a run's submissions, with no agent.

For every pair of submissions, merge both onto the base and run the tests
(Crystal-style), and separately flag a pair when one removes a definition
that the other's added lines use (a read-write edge at symbol level).

  uv run --no-project python bench/protocols/pairs.py <run> <repo> [--union]
"""
import argparse
import itertools
import pathlib
import re
import subprocess
import tempfile

import lab


def added_removed(tree, commit):
    diff = lab.git(tree, "diff", "--unified=0", f"{commit}~1", commit, "--", "*.py")
    added = [l[1:] for l in diff.splitlines() if l.startswith("+") and not l.startswith("+++")]
    removed = [l[1:] for l in diff.splitlines() if l.startswith("-") and not l.startswith("---")]
    return added, removed


def names(lines, pattern):
    return {name for line in lines for name in re.findall(pattern, line)}


def main():
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("run")
    parser.add_argument("repo")
    parser.add_argument("--union", action="store_true")
    args = parser.parse_args()
    run, repo = pathlib.Path(args.run).resolve(), pathlib.Path(args.repo).resolve()
    subs = sorted(lab.submissions(run), key=lambda s: int(s[0].split("-")[1]))
    removed_defs, uses = {}, {}
    for name, commit, _ in subs:
        added, removed = added_removed(run / name / "tree", commit)
        gone = names(removed, r"^\s*(?:def|class)\s+(\w+)") - names(added, r"^\s*(?:def|class)\s+(\w+)")
        removed_defs[name] = gone
        uses[name] = names(added, r"\b([A-Za-z_]\w*)\b")
    print("pair\tmerge\ttests\tsymbol_edge")
    with tempfile.TemporaryDirectory() as scratch:
        tree = pathlib.Path(scratch, "tree")
        lab.git(scratch, "clone", "--quiet", str(repo), str(tree))
        base = lab.git(tree, "rev-parse", "HEAD")
        for name, _, _ in subs:
            lab.git(tree, "fetch", "--quiet", str(run / name / "tree"),
                    f"refs/swarm/submission:refs/sub/{name}")
        for (a, ca, _), (b, cb, _) in itertools.combinations(subs, 2):
            lab.git(tree, "reset", "--quiet", "--hard", base)
            lab.git(tree, "clean", "-ffdxq")
            merge = "clean"
            for commit in (ca, cb):
                if lab.git(tree, "cherry-pick", "--no-commit", commit, check=False).returncode:
                    merge = "union" if args.union and lab.union(tree) else "conflict"
            tests = "-" if merge == "conflict" else ("pass" if lab.tests_pass(tree)[0] else "FAIL")
            edge = sorted((removed_defs[a] & uses[b]) | (removed_defs[b] & uses[a]))
            print(f"{a[6:]}+{b[6:]}\t{merge}\t{tests}\t{','.join(edge) or '-'}")


if __name__ == "__main__":
    main()
