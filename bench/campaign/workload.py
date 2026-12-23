"""Trusted source preparation, controls and independent grading."""

import ast
import os
import shlex
import signal
import subprocess as sp
import sys
import sysconfig

from scale import Seed, substitute
from complex_cases import Fixture
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
BIN = ROOT / "target/release"
HELPER = BIN / "examples/campaign_checkout"
SWARM = BIN / "swarm"
WRAPPER = shlex.join(["sh", str(ROOT / "scripts/gate-sandbox.sh")])


def call(cmd, *, timeout=90, input_data=None, **options):
    with sp.Popen(cmd, start_new_session=True, stdout=sp.PIPE, stderr=sp.STDOUT, **options) as proc:
        try:
            data = proc.communicate(input_data, timeout=timeout)[0]
        except (sp.TimeoutExpired, KeyboardInterrupt):
            os.killpg(proc.pid, signal.SIGKILL)
            proc.wait()
            raise
    return proc.returncode, data


def helper(action, repo, *args):
    return sp.check_output([HELPER, action, repo, *args], timeout=120)


def git(repo, *args):
    return helper("git", repo, *args).decode().strip()


def checkout(repo, directory, revision="HEAD"):
    tree = directory / "tree"
    directory.mkdir(parents=True)
    helper("checkout", repo, tree, revision)
    return tree


def fetch(cache, project):
    cache.mkdir(parents=True)
    if isinstance(project, Fixture):
        (cache / "fingerprint").write_text(project.base)
        return
    git(cache, "init", "--bare", "-q")
    git(
        cache,
        "fetch",
        "--quiet",
        "--no-tags",
        "--depth=2",
        f"https://github.com/{project.upstream}.git",
        project.base,
        *(issue.revision for issue in project.issues if issue.revision != project.base),
    )
    # Keep the pinned objects reachable even when the cache is repacked.
    git(cache, "update-ref", "refs/heads/base", project.base)
    for issue in project.issues:
        git(cache, "update-ref", f"refs/heads/{issue.name}", issue.revision)


def prepare(cache, repo, project):
    # Export the complete base tree into a new repository with no future commits.
    repo.mkdir(parents=True)
    if isinstance(project, Fixture):
        if (cache / "fingerprint").read_text() != project.base:
            raise ValueError(f"stale fixture at {cache}")
        for path, body in project.files.items():
            target = repo / path
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_text(body)
    else:
        git(cache, "read-tree", project.base)
        git(cache, f"--git-dir={cache}", f"--work-tree={repo}", "checkout-index", "--all")
    git(repo, "init", "-qb", "main")
    if project.upstream == "platformdirs/platformdirs":
        (repo / "src/platformdirs/version.py").write_text(
            "__version__ = '0+fixture'\n__version_tuple__ = (0,)\n"
        )
    for issue in project.issues:
        if isinstance(issue, Seed):
            substitute(repo, issue)
    git(repo, "add", "-f", ".")
    git(repo, "commit", "-qm", "Campaign base " + project.base)


def python_command():
    # uv's venv symlink can traverse aliases the checkout sandbox cannot
    # follow. Use the physical interpreter and the locked packages explicitly.
    packages = shlex.quote("src" + os.pathsep + sysconfig.get_path("purelib"))
    return f"PYTHONPATH={packages} PYTHONNOUSERSITE=1 PYTHONOPTIMIZE=0 UV_NO_CONFIG=1 " + shlex.join(
        [
            "uv",
            "run",
            "--offline",
            "--no-project",
            "--no-cache",
            "--python",
            str(Path(sys.executable).resolve()),
            "python",
            "-B",
        ]
    )


def suite(project):
    if project.upstream == "jashkenas/underscore":
        from maintenance import qunit
        return qunit(project.tests)
    return pytest_command(project.tests)


def pytest_command(tests):
    # Swarm normally asks pytest for JUnit in its run directory. The common
    # wrapper permits writes only to the checkout and isolated temp space.
    return (
        "PYTEST_ADDOPTS= "
        + python_command()
        + " -m pytest --rootdir=. --confcutdir=. -c /dev/null -p no:cacheprovider -q "
        + tests
    )


def public_example(source):
    """Show the observed value on failure without evaluating a call twice."""
    module = ast.parse(source)
    for stmt in module.body:
        if not isinstance(stmt, ast.Assert) or stmt.msg is not None:
            continue
        test = stmt.test
        if isinstance(test, ast.Compare) and len(test.ops) == 1:
            target, field = test, "left"
            expected = ast.unparse(test.comparators[0])
        elif isinstance(test, ast.UnaryOp) and isinstance(test.op, ast.Not):
            target, field, expected = test, "operand", "False"
        elif isinstance(test, ast.Call):
            target, field, expected = stmt, "test", "True"
        else:
            continue
        value = ast.NamedExpr(ast.Name("_observed", ast.Store()), getattr(target, field))
        setattr(target, field, value)
        stmt.msg = ast.JoinedStr(
            [
                ast.Constant(f"expected {expected}, got "),
                ast.FormattedValue(ast.Name("_observed", ast.Load()), ord("r")),
            ]
        )
    return ast.unparse(ast.fix_missing_locations(module))


def example_command(issue, example):
    if issue.path.endswith(".js"):
        from maintenance import node
        return node(issue.setup + " " + example)
    body = issue.setup + "\n" + example
    return python_command() + " -c " + shlex.quote(f"exec({body!r})")


def probe(issue, hidden=False):
    if hidden:
        return example_command(issue, issue.hidden)
    js = issue.path.endswith(".js")
    command = example_command(issue, issue.public if js else public_example(issue.public))
    if selector := getattr(issue, "public_test", None):
        from maintenance import qunit
        test = qunit(selector) if js else pytest_command(selector)
        # Emit one fixed marker. Only the trusted selector and this outcome
        # are passed to the retry, never arbitrary test output.
        command += " && { " + test + " || { echo public-upstream-failed; exit 1; }; }"
    return command


def gate(tree, command, log):
    code, data = call([HELPER, "gate", tree, WRAPPER, command])
    log.write_bytes(data)
    if code not in (0, 1):
        raise RuntimeError(f"gate error {code} in {log}: {data[-500:]!r}")
    return code == 0


def grade(repo, revision, directory, project, *, final=False):
    tree = checkout(repo, directory, revision)
    result = {"controls": gate(tree, suite(project), directory / "suite.log")}
    if final and isinstance(project, Fixture):
        command = python_command() + " -c " + shlex.quote(project.integration)
        result["controls"] &= gate(tree, command, directory / "final.log")
    elif final and isinstance(project.issues[0], Seed):
        # Some upstream tests exercise the seeded failures. Require them on
        # the complete submission, never on intermediate partial repairs.
        from dataclasses import replace

        tests = getattr(project, "final_tests", None)
        if not tests:
            tests = (project.tests.split(" -k ")[0] if project.upstream == "Suor/funcy" else
                     "toolz/tests/test_itertoolz.py toolz/tests/test_dicttoolz.py toolz/tests/test_functoolz.py")
        result["controls"] &= gate(tree, suite(replace(project, tests=tests)), directory / "final.log")
    for label in ("public", "hidden"):
        tree = checkout(repo, directory / label, revision)
        result[label] = {
            i.name: gate(tree, probe(i, label == "hidden"), directory / f"{i.name}-{label}.log")
            for i in project.issues
        }
    return result


def qualify(cache, directory, project):
    repo = directory / "source"
    prepare(cache, repo, project)
    before = grade(repo, "HEAD", directory / "before", project)
    for issue in project.issues:
        if isinstance(issue, Seed):
            substitute(repo, issue, restore=True)
            patch = helper("git", repo, "diff", "--", issue.path)
            git(repo, "restore", "--", issue.path)
        else:
            patch = helper("git", cache, "diff", issue.revision + "^", issue.revision, "--", issue.path)
        if not patch:
            raise ValueError(f"missing source change at {issue.revision} for {issue.path}")
        path = directory / f"{issue.name}.patch"
        path.write_bytes(patch)
        git(repo, "apply", "--index", str(path))
    git(repo, "commit", "-qm", "Combined upstream reference")
    after = grade(repo, "HEAD", directory / "after", project, final=True)
    failures = [
        f"{i.name}-{label}"
        for i in project.issues
        for label in ("public", "hidden")
        if before[label][i.name] or not after[label][i.name]
    ]
    if failures or not before["controls"] or not after["controls"]:
        raise ValueError(
            f"qualification failed in {directory}: {failures}, "
            f"controls {before['controls']} -> {after['controls']}"
        )
    return {
        "base": project.base,
        "reference": git(repo, "rev-parse", "HEAD^{tree}"),
        "before": before,
        "after": after,
    }
