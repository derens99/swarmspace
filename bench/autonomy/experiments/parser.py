"""Post-hoc S2 diagnostic. Separate from the four scored pairs and their hidden grader."""
import argparse
import itertools
import json
import os
from pathlib import Path
import shlex
import shutil
import sys
import time

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from cases import CASES, LIMIT, MODEL, REVS, SWARM
from probes import script
from run import HERE, UV, WRAPPER, checkout, digest, freeze, grade, probe, run_process
from worker import save, usage

ARCHIVE = HERE.parent / "results/2026-12-15/scoped-goals"
DESCRIPTION = (
    "Preserve literal brackets in unquoted names. Only remove a bracket pair "
    "enclosing the entire list. Check both fields with plain and bracketed "
    "lists, optional comments, and leading or trailing literal brackets in names. "
    "Round-trip both quote styles with significant whitespace and escaped text."
)


def matrix():
    """Combine features systematically, using no hidden inputs or reference patches."""
    for bracketed, comment in itertools.product((False, True), ("", " # note")):
        def wrap(value):
            return ("[" + value + "]" if bracketed else value) + comment

        for name in ("[build]", "[索引]", "file[2]", "x[y]z", "item.1", "τ"):
            for first, last in ((name, "tail"), ("head", name)):
                for sep in (",", " , "):
                    yield wrap(first + sep + last), [first, last], "literal"
        for name in (" a ", " ", "a,b", "文 # 2", "it's", 'a"b', "x\\n", "[job]"):
            for quote in ("'", '"'):
                escaped = name.replace("\\", "\\\\").replace(quote, "\\" + quote)
                yield wrap(quote + escaped + quote + ", end"), [name, "end"], "quoted"


def reviewed():
    return json.loads((ARCHIVE / "examples.json").read_text())["examples"]


def literal(value):
    # Only scalar escapes enter the source. Neither the shell nor the compiler
    # interprets model-authored text as code.
    return '"' + "".join("\\u{" + format(ord(c), "x") + "}" for c in value) + '"'


def build_probe():
    rows = [(r["value"], r["items"], "reviewed") for r in reviewed()] + list(matrix())
    lines = ["let cases: &[(&str,&[&str],&str)] = &["]
    for value, items, group in rows:
        expected = ",".join(map(literal, items))
        lines.append(f'({literal(value)}, &[{expected}], "{group}"),')
    lines.append(r'''];
let mut failures=0;
for (i,&(value,expected,group)) in cases.iter().enumerate() {
    let text=format!("---\ndepends_on: {value}\nallow_test_changes: {value}\n---\nbody");
    let (m,_)=parse_task_frontmatter(&text);
    if m.depends_on!=expected || m.allow_test_changes!=expected {
        eprintln!("case {} {group} failed",i+1);
        failures+=1;
    }
}
if failures>0 { std::process::exit(1); }
''')
    return script("S2", "example").replace(CASES["S2"].visible, "\n".join(lines))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("workspace", type=Path)
    parser.add_argument("--swarm", type=Path, default=HERE.parents[1]/"target/debug/swarm")
    parser.add_argument("--codex", default=os.environ.get("CODEX_APP_RUNTIME_CLI_PATH") or shutil.which("codex"))
    args = parser.parse_args()
    root = args.workspace.resolve()
    if not root.is_relative_to("/private/tmp") or not args.codex:
        parser.error("use a fresh private /private/tmp directory and specify --codex")
    os.umask(0o077)
    root.mkdir()
    for name in ("home", "calls"):
        (root/name).mkdir()
    os.environ.update(SWARM_HOME=str(root/"home"), UV_CACHE_DIR=str(root/"uv"))
    case = CASES["S2"]
    base = REVS[SWARM]
    checkout(HERE.parents[1], root/"repo", base)
    save(root/"config.json", dict(cli=args.codex, pair="S2", arm="scoped"))
    tool = root/"matrix.sh"
    tool.write_text(build_probe())
    checks = [
        dict(name="public", command=shlex.join(probe(root, "S2", "example")), preserve=False),
        dict(name="parser matrix", command=shlex.join(["sh", str(WRAPPER), "sh", str(tool)]),
             example=DESCRIPTION + " " + json.dumps(reviewed(), ensure_ascii=False), preserve=False),
    ]
    save(root/"policy.json", dict(repository=str(root/"repo"), timeout_s=LIMIT,
        work_paths=case.files, repair_paths=case.files, checks=checks))
    binary = args.swarm.resolve()
    args = [binary, "goal", case.goal(), ".", "--execute", "--json", "--policy", root/"policy.json",
            "--test", shlex.join(probe(root, "S2", "gate")), "--max-tasks", "1", "--",
            *UV, str(HERE/"worker.py"), str(root)]
    start = time.monotonic()
    rc = run_process(root, args, "goal", start+LIMIT)
    attempts = [dict(exit_code=rc, seconds=round(time.monotonic()-start, 2))]
    # One retry by ID is part of the goal workflow. Never use hidden output
    # to drive it. Grade only the final review branch.
    if rc and (root/"goal.out").stat().st_size:
        handoff = json.loads((root/"goal.out").read_text())
        if handoff.get("next_action") == "resume_pending":
            goal, = (root/"home"/"goals").glob("goal-*")
            resumed = time.monotonic()
            rc = run_process(root, [binary, "resume", goal.name], "resume", start+LIMIT)
            attempts.append(dict(exit_code=rc, seconds=round(time.monotonic()-resumed, 2)))
    finish(root, binary, attempts)


def finish(root, binary, attempts):
    base = REVS[SWARM]
    tip, valid, changed = freeze(root, CASES["S2"], "scoped", base)
    checks = grade(root, "S2", tip, valid, changed)
    record = dict(model=MODEL, effort="high", base=base, tip=tip, attempts=attempts, usage=usage(root),
        checks=checks, scope=valid, changed=changed, patch_sha256=digest(root/"submission.diff"),
        binary_sha256=digest(binary), protocol_sha256=digest(Path(__file__)))
    save(root/"diagnostic.json", record)
    print(json.dumps(record, indent=2))


if __name__ == "__main__":
    main()
