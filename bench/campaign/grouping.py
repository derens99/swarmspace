"""Model-free comparison of one queue submission per issue vs per file."""

import json
from types import SimpleNamespace

from cases import PROJECTS
from report import correct
from trials import trial


def bundles(issues):
    """Keep issue order within a file. Collapse edges only if the result is a DAG."""
    by_file = {}
    for issue in issues:
        by_file.setdefault(issue.path, []).append(issue)
    owner = {i.name: group[0].name for group in by_file.values() for i in group}
    todo = {
        group[0].name: {owner[d] for i in group for d in i.needs} - {group[0].name}
        for group in by_file.values()
    }
    while todo:
        ready = {name for name, deps in todo.items() if not deps}
        if not ready:
            return [[i] for i in issues]
        todo = {name: deps - ready for name, deps in todo.items() if name not in ready}
    return list(by_file.values())


def compare(root, output, references, save):
    args = SimpleNamespace(mode="replay", model="reference", effort="medium")
    rows = []
    for n, (name, reference) in enumerate(references.items()):
        project = PROJECTS[name]
        for policy in ("issue", "file") if n % 2 == 0 else ("file", "issue"):
            work = output / f"{name}-{policy}"
            print(name, policy, flush=True)
            groups = bundles(project.issues) if policy == "file" else [[i] for i in project.issues]
            result = trial(root, name, "swarm", project, work, args, groups=groups)
            save(work / "result.json", result)
            passes = [
                json.loads((work / folder / "summary.json").read_text())
                for folder in ("queue", "queue-resume")
                if (work / folder).exists()
            ]
            if result["tree"] != reference or correct(result) != 4 or len(passes) != 2:
                raise RuntimeError(f"expected retry and exact verified tree in {work}")
            rows.append(
                {
                    "project": name,
                    "policy": policy,
                    "groups": [[i.name for i in group] for group in groups],
                    "first_calls": sum(c["attempt"] == 1 for c in result["calls"]),
                    "retry_calls": sum(c["attempt"] == 2 for c in result["calls"]),
                    "gates": sum(s["gates"] for s in passes),
                    "total_s": result["total_s"],
                    "correct": correct(result),
                    "tree": result["tree"],
                }
            )
    save(output / "summary.json", {"references": references, "trials": rows})
