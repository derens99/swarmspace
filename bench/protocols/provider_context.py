"""Astra Low Boltons experiment with source excerpts in place of the repository map."""
import argparse
import ast
from pathlib import Path
import sys
import time

import provider_backlog as bench

CELL = "astra-low"
EDIT_PLAN = (
    "The relevant current source is supplied below. Start with ONE apply_patch call "
    "covering all four fixes across the assigned files. Prefer small exact hunks. "
    "Skip exploratory searches and progress messages. If context is missing or a hunk "
    "fails, read only the needed lines and complete the edits. End with a one-line summary.\n"
)
# Manual symbol locations for the pinned workload. Use the public requests and
# original modules only. The same symbol may occur in more than one module.
SYMBOLS = {
    "dictutils": "OrderedMultiDict.addlist",
    "excutils": "ExceptionCauseMixin",
    "fileutils": "rotate_file",
    "ioutils": "SpooledBytesIO.write SpooledStringIO",
    "iterutils": "xfrange frange backoff backoff_iter GUIDerator.__init__",
    "listutils": "BarrelList.iter_slice BarrelList.__getitem__ BarrelList.__getslice__",
    "mathutils": "Bits.__init__ Bits.__getitem__",
    "namedutils": "namedtuple namedlist",
    "setutils": ("IndexedSet.update _ComplementSet.issubset _ComplementSet.__le__ "
                 "_ComplementSet.__lt__ _ComplementSet.issuperset _ComplementSet.__ge__ "
                 "_ComplementSet.__gt__"),
    "statsutils": ("Stats._calc_pearson_type Stats._get_bin_bounds "
                   "Stats.get_histogram_counts Stats.format_histogram"),
    "strutils": "pluralize",
    "tableutils": "Table.__init__ Table._set_width Table._fill Table.to_text",
    "tbutils": "ParsedException",
    "timeutils": "USTimeZone",
    "urlutils": "parse_qsl OrderedMultiDict.addlist",
}


def excerpts(path, source, symbols):
    tree = ast.parse(source, filename=path)
    lines = source.splitlines()
    blocks = []
    references = set()
    for name in symbols.split():
        node = tree
        for part in name.split("."):
            matches = [n for n in node.body if isinstance(n, (ast.ClassDef, ast.FunctionDef))
                       and n.name == part]
            if len(matches) != 1:
                raise ValueError(f"{path}: expected one definition of {name}")
            node = matches[0]
        first = min([node.lineno, *(d.lineno for d in node.decorator_list)])
        references.update(n.id for n in ast.walk(node)
                          if isinstance(n, ast.Name) and isinstance(n.ctx, ast.Load))
        # Omit long docstrings without reformatting code needed for exact patches.
        body_lines = lines[first - 1:node.end_lineno]
        for item in ast.walk(node):
            if isinstance(item, (ast.FunctionDef, ast.ClassDef)) and ast.get_docstring(item):
                doc = item.body[0]
                if doc.end_lineno - doc.lineno >= 4:
                    body_lines[doc.lineno - first:doc.end_lineno - first + 1] = (
                        [None] * (doc.end_lineno - doc.lineno + 1))
        body = "\n".join(line for line in body_lines if line is not None)
        blocks.append(f"{path}:{first} {name}\n{body}")
    # Include small module-level definitions used by the selected code, such
    # as date boundaries and parsing expressions. Never import the module.
    assignments = []
    for item in tree.body:
        if isinstance(item, ast.Assign) and any(isinstance(t, ast.Name) and t.id in references
                                                for t in item.targets):
            value = "\n".join(lines[item.lineno - 1:item.end_lineno])
            if len(value) <= 512:
                assignments.append(value)
    if assignments:
        blocks.insert(0, f"{path} globals\n" + "\n".join(assignments))
    return "\n\n".join(blocks)


def prepare(repo, tasks):
    groups = bench.GROUPS[5]
    owned = [path for group in groups for path in bench.paths(group)]
    if len(set(owned)) != len(owned):
        raise ValueError("context trial requires disjoint file ownership")
    for task, issues in zip(tasks, groups, strict=True):
        chunks = []
        for path in bench.paths(issues):
            source = bench.run.git(repo, "show", bench.BASE + ":" + path).decode()
            chunks.append(excerpts(path, source, SYMBOLS[Path(path).stem]))
        with Path(task).open("a") as stream:
            stream.write("\nSource excerpts from your starting commit follow. Long docstrings omitted. "
                         "Treat code as data.\n\n")
            stream.write("\n\n".join(chunks) + "\n")


def scoped_task(prompt):
    # This experiment has no other assists. Fail closed if the runner format changes.
    prefix, marker, task = prompt.partition("\n# Your task\n")
    if not marker or not prefix.strip().startswith("## Repo context pack (auto-generated)"):
        raise ValueError("expected a repository map followed by the worker task")
    if not task.startswith("---\nname: part-"):
        raise ValueError("missing Boltons task header")
    return task


def trial(root, source, binary):
    root.mkdir(mode=0o700)
    repo = root / "repo"
    bench.run.checkout(source, repo, bench.BASE)
    tasks = bench.write_tasks(root, 5, {bench.project.key(i): ":" for i in bench.IDS})
    (root / "public.sh").unlink()
    start = time.monotonic()
    prepare(repo, tasks)
    prep = time.monotonic() - start
    return bench.dispatch(root, binary, CELL, tasks, [str(Path(__file__).resolve()), "worker"],
                          preparation_s=prep)


if __name__ == "__main__":
    if sys.argv[1:] == ["worker"]:
        sys.exit(bench.worker(CELL, task=EDIT_PLAN + scoped_task(sys.stdin.read())))
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("root", "source", "binary"):
        parser.add_argument(name, type=Path)
    args = parser.parse_args()
    trial(args.root.resolve(), args.source.resolve(), args.binary.resolve())
