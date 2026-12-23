"""Separate diagnostic for a public NetworkX regression missed by the original examples."""

import hashlib
import json
import os
import sys
from dataclasses import replace
from pathlib import Path
from time import monotonic

from effort import CREDITS, POLICIES
from hybrid import LIMIT, parallel_grade
from preflight import check_worker
from report import correct, usage_cost
from run import fingerprint, save
from session_report import inspect_call, read
from trials import edit, integrate
from upstream_cases import project
from workload import HELPER, checkout, gate, git, prepare, probe


REGRESSION = """
import pytest
with pytest.raises(nx.NetworkXPointlessConcept, match='Connectivity is undefined'):
    nx.is_eulerian(nx.Graph())
"""


def recover(root, failed_round):
    cache = root / "upstream/networkx"
    p = project(cache, "networkx")
    plan = json.loads(read(root / "live/plan.json"))
    key = f"{failed_round}-networkx-paired"
    source = root / "live" / key
    row = json.loads(read(source / "result.json"))
    patch = read(source / "review.diff")
    if (fingerprint(p) != plan["qualification"]["networkx"] or row["base"] != p.base
            or not row["scope"] or row["score"]["controls"]
            or hashlib.sha256(patch).hexdigest() != row["diff_sha256"]):
        raise ValueError(f"expected a failed, in-scope submission at {source}")
    checks = root / "live/checks/networkx"
    for issue in p.issues:
        path = checks / f"{issue.name}.md"
        if hashlib.sha256(read(path)).hexdigest() != plan["independent_sha256"]["networkx/" + path.name]:
            raise ValueError(f"changed check at {path}")
    check_worker(root, "networkx", p)
    model, effort = POLICIES["hybrid"][1]
    work = root / f"recovery-{failed_round}"
    work.mkdir(mode=0o700)
    os.environ["SWARM_HOME"] = str(work / "home")
    repo = work / "source"
    start = monotonic()
    prepare(cache, repo, p)
    git(repo, "checkout", "-qb", "review")
    (work / "submitted.diff").write_bytes(patch)
    git(repo, "apply", "--index", *(f"--include={i.path}" for i in p.issues), str(work / "submitted.diff"))
    if git(repo, "write-tree") != row["tree"]:
        raise ValueError(f"could not restore submitted tree for {key}")
    git(repo, "commit", "-qm", "Original paired submission")
    euler = next(i for i in p.issues if i.name == "euler")
    retry = replace(euler, public=euler.public + REGRESSION)
    tree = checkout(repo, work / "check-1")
    if gate(tree, probe(retry), work / "check-1/euler.log"):
        raise ValueError(f"empty graph regression did not reproduce for {key}")

    def runner(attempt):
        return ["uv", "run", "--offline", "--no-project", "--no-cache", "--python", sys.executable,
                "python", "-B", Path(__file__).with_name("worker.py").resolve(), "live", str(attempt),
                root / "qualification/networkx", p.issues[0].name, HELPER, model, effort, "plain"]

    base = git(repo, "rev-parse", "review")
    tree, call = edit(repo, work / "retry", base, [retry], runner, 2, LIMIT)
    call.update(model=model, effort=effort)
    inspect_call(read(work / "retry/runner.log"), call)
    call["result"] = "failed" if call["code"] else integrate(repo, tree, base, [retry], p)
    if set(git(repo, "diff", "--name-only", base, "review").splitlines()) - {euler.path}:
        raise ValueError("unexpected files in Euler repair")
    score, timing = parallel_grade(repo, "review", work / "regrade", p, checks)
    result = dict(source=key, before=row["tree"], tree=git(repo, "rev-parse", "review^{tree}"),
                  score=score, scope=True, calls=[call], verification=timing, total_s=monotonic()-start,
                  credits=usage_cost([call], CREDITS[model])[1])
    save(work / "result.json", result)
    print(correct(result), "correct after Terra high retry,", result["credits"], "additional credits")
