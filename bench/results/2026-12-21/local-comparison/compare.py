"""Two trial pairs on fresh local Git repositories. Invocation in README."""
import concurrent.futures as cf
import json
import os
import shlex
import shutil
import stat
import subprocess as sp
import sys
import time
from pathlib import Path

D = Path(__file__).resolve().parent
SWARM = Path("target/debug/swarm").resolve()
HELPER = D / "checkouts"
CODEX = os.environ.get("BENCH_CODEX", "codex")
GATE = "sh " + shlex.quote(str(Path("scripts/gate-sandbox.sh").resolve()))
PREFIX = "UV_CACHE_DIR=\"$PWD/.uv-cache\" uv run --no-project --offline python -B -c "
RUNNER = [CODEX, "-a", "never", "exec", "--skip-git-repo-check", "--ignore-user-config",
          "--ignore-rules", "--ephemeral", "--json", "--disable", "multi_agent",
          "--disable", "multi_agent_v2", "-m", "gpt-6.1-terra", "-c",
          'model_reasoning_effort="xhigh"', "-c", "allow_login_shell=false",
          "--sandbox", "workspace-write", "-"]
CASES = {
    "humanize": [
        ("number.py", "value % 100 in (11, 12, 13)", "value % 100 in (11, 12)",
         "Fix ordinal so the English teen exception applies to 13, including compound numbers. Preserve the other suffixes.",
         "m.ordinal(13)=='13th'", "all(m.ordinal(x)==v for x,v in [(113,'113th'),(23,'23rd'),(12,'12th'),(213,'213th')])",
         "m.ordinal(1)=='1st'"),
        ("filesize.py", "1024 if (gnu or binary) else 1000", "1024 if binary else 1000",
         "Fix naturalsize so GNU short units use a binary base. Leave SI and binary modes alone.",
         "m.naturalsize(1000,gnu=True)=='1000B'", "m.naturalsize(2048,gnu=True)=='2.0K' and m.naturalsize(1024,binary=True)=='1.0 KiB' and m.naturalsize(1000)=='1.0 kB'",
         "m.naturalsize(2000)=='2.0 kB'"),
    ],
    "more_itertools": [
        ("recipes.py", "return list(islice(iterable, n))", "return list(islice(iterable, n + 1))",
         "Fix take(n, iterable) to consume at most n items and return those items in order.",
         "m.take(2,range(4))==[0,1]", "m.take(0,[1])==[] and m.take(5,[1])==[1] and (lambda it: m.take(1,it)==[3] and next(it)==4)(iter([3,4]))",
         "m.take(1,[])==[]"),
        ("more.py", "    for item in iterable:\n        return item\n    if default is _marker:",
         "    for item in iterable:\n        if item:\n            return item\n    if default is _marker:",
         "Fix first() to return the first item even when falsey, preserving the empty iterator and default behavior.",
         "m.first([0,1])==0", "m.first(iter([None,1])) is None and m.first(['',2])=='' and m.first([],7)==7",
         "m.first([1,2])==1"),
    ]
}


def helper(action, tree, *args):
    return sp.check_output([HELPER, action, tree, *args], text=True, timeout=30)


def git(tree, *args):
    return helper("git", tree, *args)


def check(tree, expr):
    return sp.run([HELPER, "check", tree, GATE, expr], timeout=30).returncode == 0


def read_agent_log(path):
    # Only read bounded, regular coordinator logs. Never follow a worker link.
    with os.fdopen(os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK), "rb") as f:
        if not stat.S_ISREG(os.fstat(f.fileno()).st_mode):
            raise ValueError(f"expected a regular log at {path}")
        data = f.read(8_388_609)
        if len(data) > 8_388_608:
            raise ValueError(f"oversize log at {path}")
        return data.decode()


def usage(log):
    for line in reversed(log.splitlines()):
        if line.startswith('{"type":"turn.completed"'):
            data = json.loads(line)["usage"]
            for key in ("input_tokens", "cached_input_tokens", "output_tokens"):
                if type(data[key]) is not int or data[key] < 0:
                    raise ValueError(f"invalid {key}")
            if data["cached_input_tokens"] > data["input_tokens"]:
                raise ValueError("cached usage exceeds input usage")
            return data
    raise ValueError("missing runner usage")


def trial(root, name, arm):
    start = time.monotonic()
    work = root / (name + "-" + arm)
    repo = work / "source"
    repo.mkdir(parents=True)
    os.environ["SWARM_HOME"] = str(work / "home")
    for f in (D / "packages" / name).glob("*.py"):
        (repo / name).mkdir(exist_ok=True)
        shutil.copyfile(f, repo / name / f.name)
    cases = CASES[name]
    prompts, tasks, public, hidden, controls, paths = [], [], [], [], [], []

    def test(expr):
        return PREFIX + shlex.quote(f"import {name} as m; assert {expr}")

    for i, (file, old, new, spec, example, withheld, control) in enumerate(cases):
        path = name + "/" + file
        paths.append(path)
        source = (repo / path).read_text()
        assert source.count(old) == 1
        (repo / path).write_text(source.replace(old, new))
        public.append(test(example))
        hidden.append(test(withheld))
        controls.append(control)
        prompts.append(f"Edit only {path}. {spec} Example: {example} where m is {name}. "
                       "Do not run tests, commit, delegate or read outside this checkout. "
                       "The coordinator checks your patch. Respond in one sentence.")
        tasks.append(work / f"task{i}.md")
        tasks[-1].write_text(f"---\nname: fix{i}\neffort: xhigh\naccept: {public[i]}\n---\n{prompts[i]}\n")
    git(repo, "init", "-q", "-b", "main")
    git(repo, "add", ".")
    git(repo, "commit", "-qm", "Seed two independent regressions")
    gate = test(" and ".join(controls))
    prepared = time.monotonic()
    if arm == "swarm":
        cmd = [SWARM, "run", repo, "integration", work / "run", gate, "--jobs", "2",
               "--gate-wrapper", GATE, "--no-auto-merge", "--timeout", "300", *tasks, "--", *RUNNER]
        result = sp.run(cmd, text=True, capture_output=True, timeout=650)
        (work / "trial.log").write_text(result.stdout + result.stderr)
        if result.returncode not in (0, 1):
            raise RuntimeError(result.stderr[-1000:])
        done = time.monotonic()
        logs = [read_agent_log(work / "run" / f"agent-{i}/agent.log") for i in (1, 2)]
        candidate = work / "grade"
        helper("checkout", repo, candidate, "integration")
        diff = git(repo, "diff", "main", "integration")
    else:
        candidate = work / "integration"
        helper("checkout", repo, candidate, "main")
        assert check(candidate, gate)
        trees = [work / f"edit{i}" for i in range(2)]
        for tree in trees:
            helper("checkout", repo, tree, "main")

        def edit(i):
            return sp.run(RUNNER, cwd=trees[i], text=True, capture_output=True,
                          timeout=300, input=prompts[i], check=True).stdout

        with cf.ThreadPoolExecutor(max_workers=2) as pool:
            logs = list(pool.map(edit, range(2)))
        for tree, path, example in zip(trees, paths, public):
            helper("accept", tree, candidate, path)
            if not (check(candidate, gate) and check(candidate, example)):
                git(candidate, "restore", "--", path)
        for example in public:
            check(candidate, example)
        done = time.monotonic()
        diff = git(candidate, "diff")
    assert diff
    (work / "result.diff").write_text(diff)
    tokens = [usage(log) for log in logs]
    passed = [check(candidate, example) and check(candidate, withheld)
              for example, withheld in zip(public, hidden)]
    verified = time.monotonic()
    return dict(repo=name, arm=arm, setup_s=round(prepared-start, 3), execution_s=round(done-prepared, 3),
                grading_s=round(verified-done, 3), total_s=round(verified-start, 3),
                fixes=passed, controls=check(candidate, gate),
                usage={key: sum(x[key] for x in tokens) for key in ("input_tokens", "cached_input_tokens", "output_tokens")})


if __name__ == "__main__":
    root = Path(sys.argv[1]).resolve()
    for name, order in zip(CASES, [("swarm", "script"), ("script", "swarm")]):
        for arm in order:
            if len(sys.argv) == 2 or arm + "-" + name in sys.argv[2:]:
                print(json.dumps(trial(root, name, arm)), flush=True)
