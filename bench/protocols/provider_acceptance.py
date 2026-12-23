"""Agent-authored checks. This file runs as a standalone gate inside the benchmark.

Only first submissions addressed to this run's editor can become tests.
The coordinator parses mail but never executes its contents. Execution is
restricted to the worker preflight and the wrapped gate/check processes.
"""
import ast
import hashlib
import json
import os
from pathlib import Path
import signal
import stat
import sys
import time


def submissions(root, agents):
    locked = root / "locked.json"
    if locked.exists():
        with os.fdopen(os.open(locked, os.O_RDONLY | os.O_NONBLOCK | os.O_NOFOLLOW), "rb") as stream:
            info = os.fstat(stream.fileno())
            if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1 or info.st_size > 262144:
                raise ValueError("invalid locked test bundle")
            bundle = json.loads(stream.read(262144))
        if set(bundle) != {f"agent-{i}" for i in range(1, agents)}:
            raise ValueError("unexpected locked test authors")
        return bundle
    editor = f"agent-{agents}"
    authors = {f"agent-{i}" for i in range(1, agents)}
    threads = {}
    found = {}
    for path in sorted((root / "run/communication/journal").glob("[0-9]*.json")):
        try:
            with os.fdopen(os.open(path, os.O_RDONLY | os.O_NONBLOCK | os.O_NOFOLLOW), "rb") as stream:
                info = os.fstat(stream.fileno())
                if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1 or info.st_size > 65536:
                    continue
                event = json.loads(stream.read(65536))
            actor, to, payload = event["task"], event["recipient"], event["payload"]
            if actor == editor and to in authors and payload["kind"] == "question":
                threads[str(event["id"])] = to
            if (actor in authors and actor not in found and to == editor and payload["kind"] == "reply"
                    and threads.get(str(payload["thread"])) == actor):
                body = payload["body"].strip()
                if body.startswith("```python\n") and body.endswith("```"):
                    body = body[10:-3].strip()
                found[actor] = body
        except (OSError, ValueError, TypeError, KeyError, RecursionError):
            continue
    return found


def digest(code):
    return hashlib.sha256(code.encode()).hexdigest()


def parse(code, modules):
    if not 0 < len(code) <= 2000:
        raise ValueError("test must be 1–2000 characters")
    tree = ast.parse(code)
    allowed = (ast.Module, ast.ImportFrom, ast.alias, ast.Assign, ast.Assert, ast.Name, ast.Load,
               ast.Store, ast.Constant, ast.Call, ast.Attribute, ast.List, ast.Tuple, ast.Dict, ast.Set,
               ast.keyword, ast.Subscript, ast.Slice, ast.Compare, ast.cmpop, ast.BoolOp, ast.boolop,
               ast.UnaryOp, ast.Not, ast.USub, ast.UAdd, ast.BinOp, ast.Add, ast.Sub, ast.Mult)
    for node in ast.walk(tree):
        if not isinstance(node, allowed):
            raise ValueError(f"unsupported test syntax: {type(node).__name__}")
        if isinstance(node, ast.ImportFrom) and (node.level or node.module not in modules):
            raise ValueError(f"unsupported test import: {node.module}")
        if isinstance(node, ast.alias) and (node.name.startswith("_") or node.name == "*"):
            raise ValueError("only public names may be imported")
        if isinstance(node, ast.Attribute) and node.attr.startswith("_"):
            raise ValueError("private attributes are unavailable")
        if isinstance(node, ast.Name) and node.id.startswith("__"):
            raise ValueError("reserved name")
        if isinstance(node, ast.Assign) and any(not isinstance(t, ast.Name) for t in node.targets):
            raise ValueError("assign only to local names")
    if not any(isinstance(n, ast.Assert) for n in tree.body):
        raise ValueError("test requires an assert")
    if not any(isinstance(n, ast.ImportFrom) for n in tree.body):
        raise ValueError("test must import the target module")
    return tree


def exercise(author, code, modules):
    # Never run this from the dashboard. The gate process has a fresh namespace per test.
    import builtins
    safe = {key: getattr(builtins, key) for key in
            ("len", "str", "int", "bool", "list", "tuple", "dict", "repr", "isinstance", "set")}

    def load(name, globals=None, locals=None, fromlist=(), level=0):
        if name not in modules or level:
            raise ImportError(name)
        return __import__(name, fromlist=fromlist)

    safe["__import__"] = load
    tree = parse(code, modules)
    # Report the agent's assertion expression if it omitted a custom message.
    for node in tree.body:
        if isinstance(node, ast.Assert) and node.msg is None:
            node.msg = ast.copy_location(ast.Constant(ast.get_source_segment(code, node.test)), node)
    exec(compile(tree, author, "exec", optimize=0), {"__builtins__": safe})


def gate(root, agents, modules):
    deadline = time.monotonic() + (100 if os.getenv("SWARM_ACCEPT_PREFLIGHT") == "1" else 0)
    while True:
        tests = submissions(root, agents)
        if len(tests) == agents - 1 or time.monotonic() >= deadline:
            break
        time.sleep(1)
    sys.path.insert(0, os.getcwd())
    failed = False
    for index in range(1, agents):
        author = f"agent-{index}"
        if author not in tests:
            print(f"{author} MISSING")
            failed = True
            continue
        code = tests[author]
        result = "PASS"
        try:
            signal.alarm(5)
            exercise(author, code, modules)
        except Exception as error:
            result = f"FAIL {type(error).__name__} {str(error)[:300]!r}"
            failed = True
        finally:
            signal.alarm(0)
        print(f"TEST {author} {digest(code)} {result}", flush=True)
    return int(failed)


if __name__ == "__main__":
    sys.exit(gate(Path(__file__).resolve().parent, int(sys.argv[1]), sys.argv[2:]))
