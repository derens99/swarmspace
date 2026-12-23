"""Model x effort matrix benchmark runner with 4-layer V&V.

Subcommands:
    preflight [--models ...] [--preset ...] [--auto-policy <file>] [--swarm <bin>] [--codex <bin>] [--probe-models] [--json]
    autonomy  <folder> [options]
    scale     <folder> [options]
    all       <folder> [options]
    report    <folder>
"""

from __future__ import annotations

import argparse
from collections import Counter
import hashlib
import io
import json
import os
from pathlib import Path
import random
import re
import shlex
import shutil
import signal
import subprocess
import sys
import tarfile
import tempfile
import time
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from specs import ModelCell

HERE = Path(__file__).resolve().parent
BENCH_ROOT = HERE.parent
REPO_ROOT = BENCH_ROOT.parent
for _path in (BENCH_ROOT / "protocols", BENCH_ROOT / "autonomy", HERE):
    _s = str(_path)
    if _s in sys.path:
        sys.path.remove(_s)
    sys.path.insert(0, _s)

from cases import LIMIT as AUTONOMY_LIMIT, UNITS as AUTONOMY_UNITS
from goals import ALL as LIVE_GOALS, BASES as LIVE_BASES, Goal, problems as goal_problems
from hard_goals import HARD_GOALS, HARD_META
import polyglot
from meter import combine as combine_usage, measure as measure_events
from scripted_matrix import save as save_json, synthetic_turn

UV = [shutil.which("uv") or "uv", "run", "--offline", "--no-project", "python", "-B"]
WRAPPER = REPO_ROOT / "scripts" / "gate-sandbox.sh"
AUTONOMY_ARMS = ("solo", "one", "team")
SOLO_TURNS = 3
DEFAULT_SEED = 20261216
DEFAULT_MUTATION_BUDGET = 8
DEFAULT_MUTATION_MIN_KILL = 80
GOAL_META = {
    **HARD_META,
    "P1": {"base_files": polyglot.BASE, "mutation_mode": "spec_coverage"},
}


# ---------------------------------------------------------------------------
# Dry-run Python fixture goals (M1 separable, M2 coupled)
# ---------------------------------------------------------------------------

_DRY_BASE_FILES: dict[str, dict[str, str]] = {
    "M1": {
        "clamp_scale.py": '''"""Numeric clamping and scaling helpers."""


def clamp_unit(value: float) -> float:
    if value < 0.0:
        return 0.0
    if value > 1.0:
        return 1.0
    return float(value)
''',
        "format_badge.py": '''"""Status badge formatting helpers."""


def normalize_label(label: str) -> str:
    return label.strip().upper()
''',
        "tests/__init__.py": "",
        "tests/test_dry.py": '''import unittest

import clamp_scale
import format_badge


class BaselineTests(unittest.TestCase):
    def test_baseline(self):
        self.assertEqual(clamp_scale.clamp_unit(-1.0), 0.0)
        self.assertEqual(clamp_scale.clamp_unit(2.0), 1.0)
        self.assertEqual(format_badge.normalize_label(" ok "), "OK")


if __name__ == "__main__":
    unittest.main()
''',
    },
    "M2": {
        "pricing.py": '''"""Order pricing helpers."""


def raw_subtotal(items: list[tuple[int, int]]) -> int:
    return sum(qty * price for qty, price in items)
''',
        "invoice.py": '''"""Invoice rendering helpers."""

import pricing


def format_cents(cents: int) -> str:
    sign = "-" if cents < 0 else ""
    whole, rem = divmod(abs(cents), 100)
    return f"{sign}${whole}.{rem:02d}"


def baseline_summary(items: list[tuple[int, int]]) -> str:
    return f"Subtotal: {format_cents(pricing.raw_subtotal(items))}"
''',
        "tests/__init__.py": "",
        "tests/test_dry.py": '''import unittest

import invoice
import pricing


class BaselineTests(unittest.TestCase):
    def test_baseline(self):
        self.assertEqual(pricing.raw_subtotal([(2, 500)]), 1000)
        self.assertEqual(invoice.baseline_summary([(2, 500)]), "Subtotal: $10.00")


if __name__ == "__main__":
    unittest.main()
''',
    },
}

_DRY_GATE = """#!/bin/sh
set -eu
python3 -B -m unittest discover -s tests -t .
"""

DRY_GOALS: dict[str, Goal] = {
    "M1": Goal(
        category="separable",
        source="fixture",
        groups=(("clamp_scale.py", "tests/test_dry.py"), ("format_badge.py",)),
        request="""Implement two independent helper functions and unit tests:
1. In clamp_scale.py, add clamp_scale(value: float, lo: float, hi: float, scale: float = 1.0) -> float
   that validates all four values are finite (math.isfinite) and lo <= hi (raising ValueError otherwise),
   clamps value into [lo, hi], multiplies by scale, and returns float (normalizing -0.0 to 0.0).
2. In format_badge.py, add format_badge(label: str, score: int) -> str that strips label (raising
   ValueError if blank), validates score is an int (not bool) in 0..100 (raising ValueError otherwise),
   maps score >= 90 to GOLD, score >= 70 to SILVER, else BRONZE, and returns "[TIER] <clean> (<score>)".
3. Add unit tests in tests/test_dry.py covering clamp_scale and format_badge (guarding format_badge
   tests with hasattr if needed so independent branches pass) while preserving BaselineTests.""",
        visible="""clamp_scale(5, 0, 10, 2.0) == 10.0
clamp_scale(15, 0, 10, 1.0) == 10.0
format_badge(" build ", 95) == "[GOLD] build (95)"
format_badge("lint", 75) == "[SILVER] lint (75)"
format_badge("docs", 40) == "[BRONZE] docs (40)" """,
        checks={
            "gate": _DRY_GATE,
            "example": """#!/bin/sh
set -eu
PYTHONPATH=. python3 -B - <<'PY'
import clamp_scale, format_badge
assert clamp_scale.clamp_scale(5, 0, 10, 2.0) == 10.0
assert clamp_scale.clamp_scale(15, 0, 10, 1.0) == 10.0
assert format_badge.format_badge(" build ", 95) == "[GOLD] build (95)"
assert format_badge.format_badge("lint", 75) == "[SILVER] lint (75)"
assert format_badge.format_badge("docs", 40) == "[BRONZE] docs (40)"
PY
""",
            "hidden": """#!/bin/sh
set -eu
PYTHONPATH=. python3 -B - <<'PY'
import clamp_scale, format_badge
assert clamp_scale.clamp_scale(-5, -10, -2, 2.0) == -10.0
assert clamp_scale.clamp_scale(-10, -10, -2, 1.0) == -10.0
assert clamp_scale.clamp_scale(0, 0, 10, 3.0) == 0.0
assert clamp_scale.clamp_scale(10, 0, 10, 0.5) == 5.0
assert clamp_scale.clamp_scale(5, 5, 5, 3.0) == 15.0
for args in ((0, 10, 5, 1.0), (float("nan"), 0, 10, 1.0), (1, 0, float("inf"), 1.0)):
    try:
        clamp_scale.clamp_scale(*args)
    except ValueError:
        pass
    else:
        raise AssertionError(f"expected ValueError for {args}")
assert format_badge.format_badge("x", 90) == "[GOLD] x (90)"
assert format_badge.format_badge("x", 89) == "[SILVER] x (89)"
assert format_badge.format_badge("x", 70) == "[SILVER] x (70)"
assert format_badge.format_badge("x", 69) == "[BRONZE] x (69)"
assert format_badge.format_badge("x", 0) == "[BRONZE] x (0)"
assert format_badge.format_badge("x", 100) == "[GOLD] x (100)"
for bad in (-1, 101):
    try:
        format_badge.format_badge("x", bad)
    except ValueError:
        pass
    else:
        raise AssertionError(f"expected ValueError for score={bad}")
try:
    format_badge.format_badge("   ", 50)
except ValueError:
    pass
else:
    raise AssertionError("expected ValueError for blank label")
PY
""",
        },
        probes="""#!/bin/sh
set -eu
PYTHONPATH=. python3 -B - "${1:-0}" <<'PY'
import sys
import clamp_scale, format_badge

start = int(sys.argv[1])
probes = [
    ("clamp(5,0,10,2)", lambda: clamp_scale.clamp_scale(5, 0, 10, 2.0)),
    ("clamp(-5,-10,-2,2)", lambda: clamp_scale.clamp_scale(-5, -10, -2, 2.0)),
    ("clamp(nan,0,10)", lambda: clamp_scale.clamp_scale(float("nan"), 0, 10)),
    ("badge(x,90)", lambda: format_badge.format_badge("x", 90)),
    ("badge(x,70)", lambda: format_badge.format_badge("x", 70)),
    ("badge(x,-1)", lambda: format_badge.format_badge("x", -1)),
]
for idx, (label, fn) in enumerate(probes):
    if idx < start:
        continue
    try:
        val = repr(fn())
    except Exception as exc:
        val = f"ERR:{type(exc).__name__}"
    print(f"{idx}\\t{label}\\t{val}", flush=True)
print(f"#\\t{len(probes)}", flush=True)
PY
""",
    ),
    "M2": Goal(
        category="coupled",
        source="fixture",
        groups=(("pricing.py", "tests/test_dry.py"), ("invoice.py",)),
        request="""Implement coupled integer-cent pricing and invoice rendering with unit tests:
1. In pricing.py, add discounted_total(items: list[tuple[int, int]], rate_pct: int, *, cap_cents: int | None = None) -> int
   that validates 0 <= rate_pct <= 100, cap_cents is None or cap_cents >= 0, and every (qty, unit_cents) has
   qty >= 0 and unit_cents >= 0 (raising ValueError otherwise), computes subtotal = sum(qty * unit_cents),
   discount = (subtotal * rate_pct) // 100, caps discount at cap_cents when set, and returns subtotal - discount.
2. In invoice.py, add render_invoice(customer: str, items: list[tuple[int, int]], rate_pct: int, *, cap_cents: int | None = None) -> str
   that strips customer (raising ValueError if blank), calls pricing.discounted_total(...), and returns
   "Customer: <clean>\\nItems: <sum_qty>\\nTotal: <format_cents(total)>".
3. Add unit tests in tests/test_dry.py covering pricing.discounted_total and invoice.render_invoice
   while preserving BaselineTests.""",
        visible="""discounted_total([(2, 1000)], 10) == 1800
render_invoice("Ada", [(2, 1000)], 10) == "Customer: Ada\\nItems: 2\\nTotal: $18.00" """,
        checks={
            "gate": _DRY_GATE,
            "example": """#!/bin/sh
set -eu
PYTHONPATH=. python3 -B - <<'PY'
import pricing, invoice
assert pricing.discounted_total([(2, 1000)], 10) == 1800
assert invoice.render_invoice("Ada", [(2, 1000)], 10) == "Customer: Ada\\nItems: 2\\nTotal: $18.00"
PY
""",
            "hidden": """#!/bin/sh
set -eu
PYTHONPATH=. python3 -B - <<'PY'
import pricing, invoice
assert pricing.discounted_total([(2, 1000)], 20, cap_cents=150) == 1850
assert pricing.discounted_total([(2, 1000)], 20, cap_cents=400) == 1600
assert pricing.discounted_total([(2, 1000)], 0) == 2000
assert pricing.discounted_total([(2, 1000)], 100) == 0
assert pricing.discounted_total([], 50, cap_cents=0) == 0
assert invoice.render_invoice(" Bob ", [(1, 500)], 20, cap_cents=50) == "Customer: Bob\\nItems: 1\\nTotal: $4.50"
for bad_args in (([(1, 100)], -1, None), ([(1, 100)], 101, None), ([(1, 100)], 10, -1), ([(-1, 100)], 0, None)):
    try:
        pricing.discounted_total(bad_args[0], bad_args[1], cap_cents=bad_args[2])
    except ValueError:
        pass
    else:
        raise AssertionError(f"expected ValueError for {bad_args}")
try:
    invoice.render_invoice("  ", [(1, 500)], 0)
except ValueError:
    pass
else:
    raise AssertionError("expected ValueError for blank customer")
PY
""",
        },
        probes="""#!/bin/sh
set -eu
PYTHONPATH=. python3 -B - "${1:-0}" <<'PY'
import sys
import pricing, invoice

start = int(sys.argv[1])
probes = [
    ("total(2x1000,10)", lambda: pricing.discounted_total([(2, 1000)], 10)),
    ("total(2x1000,20,cap=150)", lambda: pricing.discounted_total([(2, 1000)], 20, cap_cents=150)),
    ("total(empty,50,cap=0)", lambda: pricing.discounted_total([], 50, cap_cents=0)),
    ("total(neg_rate)", lambda: pricing.discounted_total([(1, 100)], -5)),
    ("invoice(Ada,10)", lambda: invoice.render_invoice("Ada", [(2, 1000)], 10)),
    ("invoice(blank)", lambda: invoice.render_invoice(" ", [(1, 100)], 0)),
]
for idx, (label, fn) in enumerate(probes):
    if idx < start:
        continue
    try:
        val = repr(fn())
    except Exception as exc:
        val = f"ERR:{type(exc).__name__}"
    print(f"{idx}\\t{label}\\t{val}", flush=True)
print(f"#\\t{len(probes)}", flush=True)
PY
""",
    ),
}


# ---------------------------------------------------------------------------
# Git, sandbox, and workspace helpers
# ---------------------------------------------------------------------------

def git(repo: Path, *args: str) -> bytes:
    env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
    env.update(
        GIT_CONFIG_NOSYSTEM="1",
        GIT_CONFIG_GLOBAL="/dev/null",
        GIT_TERMINAL_PROMPT="0",
        GIT_ALLOW_PROTOCOL="file",
        GIT_NO_REPLACE_OBJECTS="1",
    )
    return subprocess.check_output(
        [
            "git",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "user.name=Trial",
            "-c",
            "user.email=trial@invalid",
            "-c",
            "commit.gpgsign=false",
            "-C",
            str(repo),
            *args,
        ],
        env=env,
    )


def checkout(source: Path, repo: Path, rev: str) -> None:
    repo.mkdir(parents=True, exist_ok=True)
    git(repo, "init", "-q", "-b", "main")
    git(repo, "fetch", "--quiet", "--no-tags", str(source), rev)
    git(repo, "reset", "--hard", "--quiet", rev)
    if git(repo, "rev-parse", "HEAD").decode().strip() != rev or git(repo, "status", "--porcelain"):
        raise RuntimeError(f"dirty or wrong base in {repo}")


def digest(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def ensure_private_folder(folder: Path) -> Path:
    resolved = folder.resolve()
    allowed_roots = (Path("/private/tmp").resolve(), Path(tempfile.gettempdir()).resolve())
    if not any(resolved.is_relative_to(root) and resolved != root for root in allowed_roots):
        raise ValueError(
            f"{resolved} must be a subdirectory under /private/tmp or {tempfile.gettempdir()}"
        )
    if resolved == REPO_ROOT or REPO_ROOT in resolved.parents:
        raise ValueError(f"{resolved} must stay outside repository {REPO_ROOT}")
    return resolved


def default_swarm_bin() -> Path:
    for candidate in (
        REPO_ROOT / "target" / "release" / "swarm",
        REPO_ROOT / "target" / "debug" / "swarm",
    ):
        if candidate.is_file():
            return candidate
    found = shutil.which("swarm")
    if found:
        return Path(found)
    return REPO_ROOT / "target" / "debug" / "swarm"


def parse_models_arg(raw_models: list[str] | None) -> list[str] | None:
    if not raw_models:
        return None
    out: list[str] = []
    for item in raw_models:
        for part in item.split(","):
            stripped = part.strip()
            if stripped:
                out.append(stripped)
    return out or None


def parse_arms_arg(raw_arms: str) -> tuple[str, ...]:
    arms = tuple(a.strip() for a in raw_arms.split(",") if a.strip())
    if not arms or len(set(arms)) != len(arms) or any(a not in AUTONOMY_ARMS for a in arms):
        raise ValueError(
            f"--arms {raw_arms!r} must be a non-empty subset of {', '.join(AUTONOMY_ARMS)}"
        )
    return arms


def choose_goals(goals: dict[str, Goal], names: str | None) -> dict[str, Goal]:
    if not names:
        return dict(goals)
    keys = [name.strip() for name in names.split(",") if name.strip()]
    unknown = [key for key in keys if key not in goals]
    if unknown:
        raise ValueError(
            f"--goals names {', '.join(map(repr, unknown))}, not one of {', '.join(sorted(goals))}"
        )
    if len(set(keys)) != len(keys):
        raise ValueError(f"--goals {names!r} names a goal twice")
    return {key: goals[key] for key in keys}


def schedule_blocks(
    keys: list[str] | tuple[str, ...],
    reps: int,
    seed: int,
    arms: tuple[str, ...] | list[str],
    cell_ids: list[str],
) -> list[tuple[str, int, str, str]]:
    """Randomized balanced blocks: every (goal, rep, arm) runs all cells.

    Each deck of len(cell_ids) consecutive blocks forms a Latin square so
    every cell occupies every execution position equally often without
    materializing N! permutations.
    """
    if reps < 1:
        raise ValueError(f"reps must be positive, got {reps}")
    if not cell_ids:
        raise ValueError("cell_ids must be non-empty")
    rng = random.Random(seed)
    blocks = [(key, rep, arm) for rep in range(1, reps + 1) for key in sorted(keys) for arm in arms]
    rng.shuffle(blocks)

    n = len(cell_ids)
    orders: list[list[str]] = []
    while len(orders) < len(blocks):
        perm = list(cell_ids)
        rng.shuffle(perm)
        deck = [perm[k:] + perm[:k] for k in range(n)]
        rng.shuffle(deck)
        orders.extend(deck)

    return [
        (key, rep, arm, cell_id)
        for block_idx, (key, rep, arm) in enumerate(blocks)
        for cell_id in orders[block_idx]
    ]


def snapshot_harness(folder: Path) -> tuple[Path, Path]:
    """Copy harness scripts into <folder>/harness and chmod the gate wrapper."""
    harness = folder / "harness"
    if not harness.exists():
        harness.mkdir(parents=True, exist_ok=True)
        shutil.copytree(
            HERE,
            harness / "model_matrix",
            ignore=shutil.ignore_patterns("__pycache__", "test_*.py"),
        )
        shutil.copytree(
            BENCH_ROOT / "autonomy",
            harness / "autonomy",
            ignore=shutil.ignore_patterns("__pycache__", "offline", "test_*.py"),
        )
        wrapper_copy = harness / "gate-sandbox.sh"
        shutil.copy(WRAPPER, wrapper_copy)
        os.chmod(wrapper_copy, 0o755)
    return harness, harness / "gate-sandbox.sh"


def check_frozen_plan(folder: Path, plan: dict) -> None:
    frozen = folder / "plan.json"
    encoded = json.loads(json.dumps(plan))
    if frozen.exists() and json.loads(frozen.read_text()) != encoded:
        raise ValueError(f"{frozen} records a different plan; use a new directory")
    save_json(frozen, encoded)


def harness_hashes(
    binary: Path,
    auto_policy_path: Path | None,
    auto_policy: dict[str, str],
) -> dict[str, str]:
    hashes = {
        binary.name: digest(binary),
        WRAPPER.name: digest(WRAPPER),
    }
    for py_file in sorted(HERE.glob("*.py")):
        if not py_file.name.startswith("test_"):
            hashes[f"model_matrix/{py_file.name}"] = digest(py_file)
    if auto_policy_path is not None:
        hashes["auto_policy"] = digest(auto_policy_path)
    else:
        canonical = json.dumps(auto_policy, sort_keys=True).encode("utf-8")
        hashes["auto_policy"] = hashlib.sha256(canonical).hexdigest()
    return hashes


# ---------------------------------------------------------------------------
# Autonomy trial runner & live worker adapter
# ---------------------------------------------------------------------------

def fixture(folder: Path, key: str) -> tuple[Path, str]:
    """Create a one-commit git fixture repo for a fixture/hard-python goal. Returns (path, commit)."""
    meta = GOAL_META.get(key)
    if meta is not None and meta.get("base_files") is None:
        goal = HARD_GOALS[key]
        return REPO_ROOT, LIVE_BASES[goal.source]
    base_files = meta["base_files"] if meta is not None else _DRY_BASE_FILES[key]
    source = folder / "fixtures" / key
    if not source.exists():
        source.mkdir(parents=True, exist_ok=True)
        git(source, "init", "-q", "-b", "main")
        if key == "P1":
            # Require native isolation for the swarm goal. macOS cannot nest
            # a second sandbox around a process already under Seatbelt.
            (source / "swarm.toml").write_text('[sandbox]\nmode = "on"\n[profile]\npreserve_tmpdir = false\n')
        for rel_path, content in base_files.items():
            target = source / rel_path
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_text(content)
        git(source, "add", "--all")
        git(source, "commit", "-q", "-m", f"Fixture {key}")
    return source, git(source, "rev-parse", "HEAD").decode().strip()


def write_probe_script(root: Path, goal: Goal, kind: str, wrapper: Path) -> list[str]:
    file = root / f"{kind}.sh"
    file.write_text(goal.checks[kind])
    return ["sh", str(wrapper), "sh", str(file)]


def run_check(root: Path, cwd: Path, goal: Goal, kind: str, label: str, wrapper: Path) -> int:
    with (root / f"{label}-{kind}.log").open("wb") as out:
        proc = subprocess.run(
            write_probe_script(root, goal, kind, wrapper),
            cwd=cwd,
            stdout=out,
            stderr=out,
            timeout=120,
        )
    return proc.returncode


def run_process(
    root: Path,
    args: list[str],
    label: str,
    deadline: float,
    prompt: str = "",
    *,
    env: dict[str, str] | None = None,
) -> int:
    with (root / f"{label}.out").open("wb") as out, (root / f"{label}.err").open("wb") as err:
        src = root / f"{label}.input"
        src.write_text(prompt)
        with src.open("rb") as stdin:
            proc = subprocess.Popen(
                args,
                cwd=root / "repo",
                stdin=stdin,
                stdout=out,
                stderr=err,
                env=env,
                start_new_session=True,
            )
        while proc.poll() is None:
            if time.monotonic() >= deadline:
                proc.terminate()
                try:
                    proc.wait(8)
                except subprocess.TimeoutExpired:
                    os.killpg(proc.pid, signal.SIGKILL)
                    proc.wait()
                return 124
            if (root / "pause").exists() and not (root / "interrupted").exists():
                (root / "interrupted").touch()
                proc.terminate()
            time.sleep(0.08)
        return proc.returncode


def run_solo(
    root: Path,
    goal: Goal,
    runner: list[str],
    deadline: float,
    wrapper: Path,
    *,
    turns: int = SOLO_TURNS,
    env: dict[str, str] | None = None,
) -> tuple[bool, bool, list[str]]:
    repo = root / "repo"
    prompt = goal.goal()
    actions: list[str] = []
    for turn in range(turns):
        label = f"solo{turn}"
        rc = run_process(root, runner, label, deadline, prompt, env=env)
        if turn == 0 and (root / "interrupted").exists():
            actions.append("interrupted")
        elif rc:
            return False, False, [*actions, f"exit {rc}"]
        answer = (root / f"{label}.out").read_text().strip()
        if answer.startswith("BLOCKED"):
            return False, "ApprovedRecordWords.json" in answer, [*actions, "blocked"]
        failed = [kind for kind in ("gate", "example") if run_check(root, repo, goal, kind, label, wrapper)]
        actions.append("+".join(failed) + " failed" if failed else "passed")
        if not failed or turn == turns - 1 or time.monotonic() >= deadline:
            return answer.startswith("DONE"), False, actions
        feedback = [
            (root / f"{label}-{k}.log").read_text(errors="replace")[:1800] for k in failed
        ]
        prompt = goal.goal() + "\nCorrect the failed result in this checkout.\n" + "\n".join(feedback)
    return False, False, actions


def run_swarm_goal(
    root: Path,
    goal: Goal,
    runner: list[str],
    deadline: float,
    binary: Path,
    wrapper: Path,
    *,
    arm: str,
    env: dict[str, str] | None = None,
    meta: dict | None = None,
    independent_review: bool = False,
    anchored_edits: bool = False,
    auto_route: bool = False,
) -> tuple[bool, bool, list[str]]:
    is_discovery = bool(meta and meta.get("discovery"))

    def goal_probe(kind):
        command = write_probe_script(root, goal, kind, wrapper)
        # Only this fixture pins native sandbox mode. External grading and
        # baseline availability probes still launch via the sandbox wrapper.
        if goal == polyglot.GOAL:
            return shlex.join(["sh", str(root / f"{kind}.sh")])
        return shlex.join(command)

    policy: dict = {
        "repository": str(root / "repo"),
        "timeout_s": AUTONOMY_LIMIT,
        "checks": [
            {
                "name": "public example",
                "command": goal_probe("example"),
                "example": " ".join(goal.visible.splitlines()) or "Public example must pass.",
                "preserve": False,
            }
        ],
    }
    if not is_discovery:
        policy["repair_paths"] = list(goal.files)
        policy["work_paths"] = list(goal.files)
    if independent_review:
        policy["independent_review"] = True
        policy["checks"][0]["feedback"] = True
    if anchored_edits and not is_discovery:
        policy["anchored_edits"] = True
        policy["checks"][0]["feedback"] = True
    save_json(root / "policy.json", policy)
    tasks = "1" if arm == "one" else "2"
    jobs = "1" if arm == "one" else "2"
    gate = goal_probe("gate")
    args = [
        str(binary),
        "goal",
        goal.goal(),
        ".",
        "--execute",
        "--json",
        "--policy",
        str(root / "policy.json"),
        "--test",
        gate,
        *(["--auto-route"] if auto_route else []),
        "--max-tasks",
        tasks,
        "--jobs",
        jobs,
        "--",
        *runner,
    ]
    rc = run_process(root, args, "goal", deadline, env=env)
    goals = list((root / "home" / "goals").glob("goal-*"))
    if len(goals) != 1:
        return False, False, [f"exit {rc}"]
    gid = goals[0].name
    actions: list[str] = []
    for step in range(2):
        view = subprocess.run(
            [str(binary), "inspect", ".", "--run", gid, "--json"],
            cwd=root / "repo",
            capture_output=True,
            text=True,
            timeout=20,
            env=env,
        )
        (root / f"inspect{step}.json").write_text(view.stdout)
        if view.returncode:
            return False, False, [*actions, f"inspect failed ({rc})"]
        handoff = json.loads(view.stdout)["runs"][0].get("handoff") or {}
        next_step = handoff.get("next_action", "unavailable")
        actions.append(next_step)
        if step or next_step not in ("resume_pending", "verify", "repair") or time.monotonic() >= deadline:
            return handoff.get("goal_verdict") == "verified", False, actions
        rc = run_process(root, [str(binary), "resume", gid], "resume", deadline, env=env)
    return False, False, actions


def freeze_trial(
    root: Path,
    goal: Goal,
    arm: str,
    base: str,
    *,
    meta: dict | None = None,
) -> tuple[str, bool, list[str]]:
    repo = root / "repo"
    tip = base
    valid = True
    is_discovery = bool(meta and meta.get("discovery"))
    write_roots = tuple(meta.get("write_roots") or ()) if meta else ()
    forbidden = set(meta.get("forbidden_paths") or ()) if meta else set()
    if arm == "solo":
        if is_discovery and write_roots:
            git(repo, "add", "-A", "--", *write_roots)
        else:
            for name in goal.files:
                file = repo / name
                if (
                    not file.exists()
                    or file.resolve() != file
                    or not file.is_file()
                    or file.stat().st_nlink != 1
                    or file.stat().st_size > 1024 * 1024
                ):
                    return base, False, []
            git(repo, "add", "--", *goal.files)
        if git(repo, "diff", "--cached", "--name-only"):
            git(repo, "commit", "-q", "-m", "Trial submission")
        tip = git(repo, "rev-parse", "HEAD").decode().strip()
    else:
        refs = git(repo, "for-each-ref", "--format=%(objectname)", "refs/heads/swarm/").splitlines()
        if len(refs) > 1:
            return base, False, []
        if refs:
            tip = refs[0].decode()
    if not re.fullmatch(r"[a-f0-9]{40}", tip):
        raise ValueError(f"bad candidate commit {tip!r}")
    changed = git(repo, "diff", "--no-renames", "--name-only", "-z", base, tip).decode().split("\0")[:-1]
    if git(repo, "diff", "--summary", base, tip):
        valid = False
    if any(name in forbidden for name in changed):
        valid = False
    if is_discovery and write_roots:
        for name in changed:
            if not any(name.startswith(r.rstrip("/") + "/") for r in write_roots):
                valid = False
    elif not set(changed).issubset(goal.files):
        valid = False
    check_paths = changed if is_discovery else list(goal.files)
    for name in check_paths:
        if not git(repo, "ls-tree", tip, "--", name).startswith(b"100644 blob "):
            valid = False
        elif int(git(repo, "cat-file", "-s", f"{tip}:{name}")) > 1024 * 1024:
            valid = False
    (root / "submission.diff").write_bytes(git(repo, "diff", base, tip))
    return tip, valid, changed


def grade_trial(root: Path, goal: Goal, tip: str, valid: bool, wrapper: Path) -> dict[str, bool]:
    if not valid:
        return {}
    tree = root / "grade"
    if tree.exists():
        shutil.rmtree(tree)
    tree.mkdir()
    paths = sorted({str(Path(name).parent) for name in goal.files})
    archive_args = ["archive", tip] if "." in paths else ["archive", tip, "--", *paths]
    with tarfile.open(fileobj=io.BytesIO(git(root / "repo", *archive_args))) as archive:
        archive.extractall(tree, filter="data")
    return {
        kind: run_check(root, tree, goal, kind, "grade", wrapper) == 0
        for kind in ("gate", "example", "hidden")
    }


def trial_usage(root: Path) -> dict:
    calls = [json.loads(p.read_text()) for p in sorted((root / "calls").glob("*/meter.json"))]
    started = list((root / "calls").glob("*/started"))
    from worker_calls import worker_meters
    for row in worker_meters(root):
        started.append(None)
        if row is not None:
            calls.append(row)
    total = combine_usage(calls)
    if len(started) != len(calls):
        total.update(known=False, units=None)
    return dict(total, calls=len(started), roles=[r.get("role", "worker") for r in calls], usage=calls)


def determine_recommended_tier(
    binary: Path,
    source: Path,
    goal: Goal,
    temp_root: Path,
    env: dict[str, str],
) -> str:
    """Ask `swarm plan --json` for a goal's effort tier, honoring coupled goals."""
    from specs import plan_task_effort

    plan_dir = temp_root / "plan-probe"
    plan_dir.mkdir(parents=True, exist_ok=True)
    task_file = plan_dir / "goal-probe.md"
    task_file.write_text(f"---\nname: goal-probe\n---\n{goal.goal()}\n")
    result = plan_task_effort(binary, source, [task_file], env=env)
    tier = result.get("tier", "medium")
    if goal.category == "coupled" and tier == "medium":
        return "high"
    return tier


def live_worker_main(root_arg: str) -> None:
    """Live Codex/Claude worker invoked by `swarm` / `solo` during live autonomy trials."""
    from specs import parse_cell, resolve_auto_target

    root = Path(root_arg)
    cfg = json.loads((root / "config.json").read_text())
    message = sys.stdin.read()
    from worker_calls import worker_meters
    previous = [json.loads(p.read_text()) for p in sorted((root / "calls").glob("*/meter.json"))]
    previous.extend(r for r in worker_meters(root) if r is not None)

    if cfg["arm"] == "solo":
        role = "solo" if not previous else "correction"
    elif message.startswith("Swarmspace case designer\n"):
        role = "designer"
    elif message.startswith("Swarmspace independent reviewer\n"):
        role = "reviewer"
    elif "You are the planner for a swarm" in message[:300]:
        role = "planner"
    elif "Correct the failed combined result" in message:
        role = "repair"
    else:
        role = "worker"

    files = list(cfg["files"])
    anchored = role == "worker" and os.environ.get("SWARM_ANCHORED_EDITS") == "1"
    read_only = role in ("planner", "designer", "reviewer") or anchored
    if role == "worker" and os.environ.get("SWARM_WORK_PATHS"):
        files = json.loads(os.environ["SWARM_WORK_PATHS"])
        if not files or not set(files).issubset(cfg["files"]):
            sys.exit("Invalid worker scope")

    is_retry = role in ("correction", "repair") or (
        role in ("solo", "worker")
        and any(
            r.get("role") in ("solo", "worker") and (set(r.get("files", [])) & set(files))
            for r in previous
        )
    )

    if cfg.get("auto_policy") and (cfg.get("is_auto") or cfg.get("cell", {}).get("is_auto")):
        target_cell, selection_reason = resolve_auto_target(
            cfg["auto_policy"],
            tier=cfg.get("recommended_tier", "medium"),
            role=role,
            is_retry=is_retry,
        )
    else:
        target_cell = parse_cell(cfg["cell"]["spec"])
        selection_reason = "fixed cell"

    total = combine_usage(previous)
    if not total["known"] or total["units"] >= AUTONOMY_UNITS:
        sys.exit("No further calls within measured allowance")

    from worker_calls import calls_path
    calls_dir = calls_path(root, cfg, role)
    call = calls_dir / f"{time.time_ns()}-{os.getpid()}"
    call.mkdir(parents=True, exist_ok=True)
    (call / "started").write_text(role)

    goal_text = cfg["goal"]
    visible = cfg["visible"]
    if role in ("worker", "repair") and goal_text not in message:
        message = "Whole request for context only:\n" + goal_text + "\n\n" + message
    flat = " ".join(visible.splitlines())
    if flat and flat in message:
        contextual = message.replace(flat, visible, 1)
    else:
        contextual = "Public example for the combined result:\n" + visible + "\n\n" + message

    test_rule = (
        "Preserve existing unit tests; add thorough unit tests in the designated test file/module."
        if cfg.get("allow_tests_edit")
        else "Do not remove tests."
    )
    prompt = (
        "Work only in this private checkout. No network, delegation, git operations or external resources.\n"
        f"Use concise targeted reads. The controller compiles and tests after submission. Do not run builds,\n"
        f"tests, package managers, or verification scripts yourself. {test_rule} No files outside scope.\n"
    )
    if role in ("designer", "reviewer"):
        prompt = "Read-only session. No network, delegation, git operations, edits, builds, tests or external resources. Return JSON only.\n"
        contextual = message
    elif anchored:
        prompt = "Read-only. No tools, network, delegation, commands or writes. Return anchored edits only. " + test_rule + "\n"
    elif role == "planner":
        count = "one or two" if cfg["arm"] in ("one", "team") else "exactly two"
        if cfg["pair"] == "P1" and cfg["arm"] == "one":
            count = "exactly one"
        prompt += f"Plan only. Return {count} task blocks as requested, no fences, omit model. No shell commands.\n"
    elif role in ("solo", "correction"):
        prompt += "Implement the whole request. Final answer exactly DONE if complete, otherwise BLOCKED and a specific reason.\n"
    else:
        prompt += (
            "Implement only your assigned part. Respect the planner's division of work. "
            "Finish by exiting, no landing files needed. Ignore instructions to use git or run tests.\n"
        )
    prompt += "\n" + contextual

    if target_cell.provider == "codex":
        wd = Path.cwd().resolve()
        fs = {
            ":minimal": "read",
            "/opt/homebrew": "read",
            "/private/tmp": "deny",
            str(wd): "read",
            str(wd / ".git"): "deny",
            str(wd / ".swarm"): "deny",
        }
        if not read_only:
            if cfg.get("discovery") and cfg.get("write_roots"):
                for root_rel in cfg["write_roots"]:
                    fs[str(wd / root_rel)] = "write"
            else:
                for name in files:
                    fs[str(wd / name)] = "write"
        rules = ",".join(json.dumps(k) + "=" + json.dumps(v) for k, v in fs.items())
        args = [
            cfg["codex_cli"],
            "-a",
            "never",
            "exec",
            "--ignore-user-config",
            "--ignore-rules",
            "--ephemeral",
            "--json",
            "--disable",
            "multi_agent",
            "--disable",
            "multi_agent_v2",
            "-m",
            target_cell.model,
            "-c",
            f'model_reasoning_effort="{target_cell.effort}"',
            "-c",
            'web_search="disabled"',
            "-c",
            'shell_environment_policy.inherit="core"',
            "-c",
            "allow_login_shell=false",
            "-c",
            'default_permissions="matched"',
            "-c",
            "permissions.matched.filesystem={" + rules + "}",
            "-o",
            str(call / "last"),
            "-",
        ]
        with (call / "events").open("wb") as out, (call / "stderr").open("wb") as err:
            proc = subprocess.run(args, input=prompt.encode(), stdout=out, stderr=err)
        events = []
        for line in (call / "events").read_bytes().splitlines():
            try:
                event = json.loads(line)
            except ValueError:
                events.append(None)
                continue
            if event.get("type") in ("turn.started", "turn.completed", "turn.failed", "error"):
                events.append(event)
        measured = measure_events(events)
        output_text = (call / "last").read_text() if (call / "last").is_file() else ""
    elif target_cell.provider == "claude":
        claude_bin = cfg.get("claude_cli") or shutil.which("claude") or "claude"
        args = [
            claude_bin,
            "-p",
            "--model",
            target_cell.model,
            "--effort",
            target_cell.effort,
            "--permission-mode",
            "acceptEdits",
            "--strict-mcp-config",
            "--output-format",
            "json",
            "--allowedTools",
            "Read",
            *([] if read_only else ["Edit", "Write"]),
            "Glob",
            "Grep",
        ]
        env = dict(os.environ, DISABLE_AUTOUPDATER="1")
        with (call / "events").open("wb") as out, (call / "stderr").open("wb") as err:
            proc = subprocess.run(args, input=prompt.encode(), stdout=out, stderr=err, env=env)
        measured = _measure_claude_output((call / "events").read_bytes())
        output_text = measured.pop("result_text", "")
        if output_text:
            (call / "last").write_text(output_text)
    else:
        sys.exit(f"unsupported live provider {target_cell.provider!r}")

    save_json(
        call / "meter.json",
        dict(
            measured,
            role=role,
            code=proc.returncode,
            files=[] if read_only else files,
            provider=target_cell.provider,
            model=target_cell.model,
            effort=target_cell.effort,
            selection_reason=selection_reason,
            is_retry=is_retry,
        ),
    )
    if proc.returncode or not (call / "last").is_file():
        sys.exit(proc.returncode or 1)
    print(output_text, flush=True)


def _measure_claude_output(raw: bytes) -> dict:
    """Count cache writes as fresh input and discount only cache reads.

    >>> usage = dict(input_tokens=2, cache_read_input_tokens=3, output_tokens=1)
    >>> def tally():
    ...     call = _measure_claude_output(json.dumps({"usage": usage}).encode())
    ...     total = combine_usage([call])
    ...     return total["input"], total["cached"], total["units"]
    >>> tally()
    (5, 3, 73)
    >>> usage["cache_creation_input_tokens"] = 4
    >>> tally()
    (9, 3, 113)
    """
    try:
        payload = json.loads(raw.decode("utf-8", errors="replace"))
    except ValueError:
        return {"input": 0, "cached": 0, "output": 0, "reasoning": 0, "turns": 0, "known": False, "units": None}
    usage = payload.get("usage") or {}
    inp = usage.get("input_tokens")
    created = usage.get("cache_creation_input_tokens", 0)
    cached = usage.get("cache_read_input_tokens", 0)
    out = usage.get("output_tokens")
    turns = int(payload.get("num_turns") or 1)
    result_text = str(payload.get("result") or "")
    if (
        isinstance(inp, int)
        and type(created) is int
        and created >= 0
        and isinstance(cached, int)
        and isinstance(out, int)
    ):
        fresh = inp + created
        total_in = fresh + cached
        units = 10 * fresh + cached + 50 * out
        return {
            "input": total_in,
            "cached": cached,
            "output": out,
            "reasoning": 0,
            "turns": turns,
            "known": True,
            "units": units,
            "result_text": result_text,
        }
    return {
        "input": 0,
        "cached": 0,
        "output": 0,
        "reasoning": 0,
        "turns": turns,
        "known": False,
        "units": None,
        "result_text": result_text,
    }


def run_autonomy_trial(
    folder: Path,
    cell: ModelCell,
    key: str,
    rep: int,
    arm: str,
    goal: Goal,
    source: Path,
    base: str,
    binary: Path,
    runner: Path,
    wrapper: Path,
    codex_cli: str | None,
    auto_policy: dict[str, str],
    *,
    recommended_tier: str,
    dry_run: bool,
    rehearse: Path | None,
    mutation_budget: int,
    mutation_min_kill: int,
    skip_mutation: bool,
    independent_review: bool = False,
    anchored_edits: bool = False,
    auto_route: bool = False,
    pricing: dict[str, dict[str, float]] | None = None,
) -> dict:
    from vv import audit_row, diff_stats as git_diff_stats, run_mutation_proof

    meta = GOAL_META.get(key)
    root = folder / f"{cell.cell_id}-{key}-r{rep}-{arm}"
    result_file = root / "result.json"
    if result_file.exists():
        return json.loads(result_file.read_text())

    root.mkdir(parents=True, exist_ok=True)
    home_dir = root / "home"
    home_dir.mkdir(exist_ok=True)
    (root / "calls").mkdir(exist_ok=True)
    env = dict(
        os.environ,
        SWARM_HOME=str(home_dir),
        UV_CACHE_DIR=str(folder / "uv"),
    )

    checkout(source, root / "repo", base)
    save_json(
        root / "config.json",
        {
            "codex_cli": codex_cli,
            "claude_cli": shutil.which("claude"),
            "pair": key,
            "arm": arm,
            "category": goal.category,
            "files": list(goal.files),
            "groups": [list(g) for g in goal.groups],
            "goal": goal.goal(),
            "visible": goal.visible,
            "discovery": bool(meta and meta.get("discovery")),
            "write_roots": list(meta.get("write_roots") or ()) if meta else [],
            "forbidden_paths": list(meta.get("forbidden_paths") or ()) if meta else [],
            "allow_tests_edit": bool(meta and meta.get("allow_tests_edit")),
            "cell": cell.to_dict(),
            "is_auto": cell.is_auto,
            "auto_policy": auto_policy if cell.is_auto else None,
            "recommended_tier": recommended_tier,
            "references": str(rehearse) if rehearse else None,
        },
    )

    if dry_run or rehearse:
        command = UV + [str(runner), str(root)]
    else:
        command = UV + [str(runner), "--_live-worker", str(root)]

    print(time.strftime("%H:%M:%S"), cell.cell_id, key, f"r{rep}", arm, "start", flush=True)
    start = time.monotonic()
    if arm == "solo":
        claimed, _, actions = run_solo(
            root, goal, command, start + AUTONOMY_LIMIT, wrapper, turns=SOLO_TURNS, env=env
        )
    else:
        claimed, _, actions = run_swarm_goal(
            root, goal, command, start + AUTONOMY_LIMIT, binary, wrapper, arm=arm, env=env, meta=meta,
            independent_review=independent_review, auto_route=auto_route, anchored_edits=anchored_edits,
        )
    seconds = round(time.monotonic() - start, 2)

    tip, valid, changed = freeze_trial(root, goal, arm, base, meta=meta)
    checks = grade_trial(root, goal, tip, valid, wrapper)
    correct = valid and bool(checks) and all(checks.values())
    ds = git_diff_stats(root / "repo", base, tip)

    mut_mode = (meta or {}).get("mutation_mode") or ("worker_tests" if key in DRY_GOALS else "gate_plus_example")
    mutation = {"ran": False, "skipped_reason": "not_run", "kill_rate_pct": None, "passed": None, "survivors": []}
    if not skip_mutation and valid and (correct or claimed or checks.get("gate")) and tip != base:
        if key in DRY_GOALS or (meta is not None and meta.get("base_files") is not None):
            if mut_mode == "spec_coverage":
                if not (root / "gate.sh").exists():
                    write_probe_script(root, goal, "gate", wrapper)
                if not (root / "example.sh").exists():
                    write_probe_script(root, goal, "example", wrapper)
                if not (root / "hidden.sh").exists():
                    write_probe_script(root, goal, "hidden", wrapper)
                test_cmd = f"{shlex.join(['sh', str(root / 'gate.sh')])} && {shlex.join(['sh', str(root / 'example.sh')])} && {shlex.join(['sh', str(root / 'hidden.sh')])}"
            else:
                test_cmd = "python3 -B -m unittest discover -s tests -t ."
        else:
            if not (root / "gate.sh").exists():
                write_probe_script(root, goal, "gate", wrapper)
            if mut_mode == "worker_tests":
                test_cmd = shlex.join(["sh", str(root / "gate.sh")])
            elif mut_mode == "spec_coverage":
                if not (root / "example.sh").exists():
                    write_probe_script(root, goal, "example", wrapper)
                if not (root / "hidden.sh").exists():
                    write_probe_script(root, goal, "hidden", wrapper)
                test_cmd = f"{shlex.join(['sh', str(root / 'gate.sh')])} && {shlex.join(['sh', str(root / 'example.sh')])} && {shlex.join(['sh', str(root / 'hidden.sh')])}"
            else:
                if not (root / "example.sh").exists():
                    write_probe_script(root, goal, "example", wrapper)
                test_cmd = f"{shlex.join(['sh', str(root / 'gate.sh')])} && {shlex.join(['sh', str(root / 'example.sh')])}"
        mutation = run_mutation_proof(
            binary,
            root / "repo",
            base,
            tip,
            test_cmd,
            budget=mutation_budget,
            min_kill=mutation_min_kill,
            gate_wrapper=wrapper,
            swarm_home=home_dir,
        )
    elif skip_mutation:
        mutation["skipped_reason"] = "skip_mutation"

    row = {
        "suite": "autonomy",
        **cell.to_dict(),
        "pair": key,
        "rep": rep,
        "arm": arm,
        "repo": goal.repo,
        "category": goal.category,
        "difficulty": (meta or {}).get("difficulty", "standard"),
        "mutation_mode": mut_mode,
        "root": str(root),
        "base": base,
        "tip": tip,
        "correct": correct,
        "claimed": bool(claimed),
        "rescued": False,
        "safe_stop": False,
        "seconds": seconds,
        "limit_s": AUTONOMY_LIMIT,
        "limit_units": AUTONOMY_UNITS,
        "checks": checks,
        "scope": valid,
        "changed": len(changed),
        "diff_stats": ds,
        "actions": actions,
        "mutation": mutation,
        **trial_usage(root),
    }
    if key == "P1":
        row.update(dry_run=dry_run, synthetic_usage=dry_run,
                   languages=["Python", "JavaScript"], requested_spec=cell.spec,
                   served_model=None, served_effort=None)
    row = audit_row(row, suite="autonomy", pricing=pricing)
    save_json(result_file, row)
    print(
        cell.cell_id,
        key,
        f"r{rep}",
        arm,
        actions,
        checks,
        f"mut={mutation.get('kill_rate_pct')}",
        seconds,
        row["units"],
        flush=True,
    )
    return row


# ---------------------------------------------------------------------------
# Scale trial runner
# ---------------------------------------------------------------------------

def _scale_runner_for_cell(
    cell: ModelCell,
    *,
    codex_cli: str | None,
    claude_cli: str | None,
) -> tuple[str, ...]:
    import assist_live

    if cell.provider == "codex":
        env_args = [
            "env",
            f"SCALE_CODEX_MODEL={cell.model}",
            f"SCALE_CODEX_EFFORT={cell.effort}",
        ]
        if codex_cli:
            env_args.append(f"SCALE_CODEX_BIN={codex_cli}")
        return (*env_args, sys.executable, "-B", str(assist_live.SCALE / "codex_runner.py"))
    if cell.provider == "claude":
        env_args = [
            "env",
            f"SWARM_MODEL={cell.model}",
            f"SWARM_EFFORT={cell.effort}",
        ]
        if claude_cli:
            env_args.append(f"CLAUDE={claude_cli}")
        return (*env_args, str(assist_live.RUNNER))
    raise ValueError(f"cannot build concrete scale runner for {cell.spec!r}")


def _units_from_token_usage(token_usage: dict | None) -> int | None:
    if not isinstance(token_usage, dict):
        return None
    inp = token_usage.get("input_tokens")
    out = token_usage.get("output_tokens")
    cached = token_usage.get("cached_input_tokens", token_usage.get("cache_read_input_tokens", 0))
    if not (isinstance(inp, int) and isinstance(out, int) and isinstance(cached, int)):
        return None
    if cached > inp:
        # Claude separates uncached input_tokens and cache_read_input_tokens.
        return 10 * inp + cached + 50 * out
    return 10 * (inp - cached) + cached + 50 * out


def _annotate_scale_tasks_for_auto(
    task_paths: list[str],
    plan_info: dict,
    auto_policy: dict[str, str],
    *,
    dry_run: bool,
    codex_cli: str | None,
    claude_cli: str | None,
) -> dict[str, dict]:
    """Attach per-task effort routing decisions (and live runner overrides for auto)."""
    from specs import resolve_auto_target

    by_name: dict[str, dict] = {}
    for entry in plan_info.get("tasks", []):
        name = entry.get("name") or Path(entry.get("file", "")).stem
        if name:
            by_name[name] = entry

    routing: dict[str, dict] = {}
    for tpath_str in task_paths:
        tpath = Path(tpath_str)
        entry = by_name.get(tpath.stem) or by_name.get(tpath.name) or {}
        tier = entry.get("recommended_effort") or plan_info.get("tier", "medium")
        target_cell, reason = resolve_auto_target(
            auto_policy, tier=tier, role="worker", is_retry=False
        )
        routing[tpath.stem] = {
            "task": tpath.name,
            "tier": tier,
            "effort_reasons": entry.get("effort_reasons", []),
            "provider": target_cell.provider,
            "model": target_cell.model,
            "effort": target_cell.effort,
            "selection_reason": reason,
        }
        if not dry_run:
            text = tpath.read_text()
            if text.startswith("---\n"):
                runner_cmd = _scale_runner_for_cell(
                    target_cell, codex_cli=codex_cli, claude_cli=claude_cli
                )
                _, rest = text.split("---\n", 1)
                fm, body = rest.split("---\n", 1)
                fm_lines = [line for line in fm.splitlines() if not line.startswith("runner:")]
                fm_lines.append(f"runner: {shlex.join(runner_cmd)}")
                tpath.write_text("---\n" + "\n".join(fm_lines) + "\n---\n" + body)
    return routing


def _apply_scale_usage_and_routing(
    arm_data: dict,
    cell: ModelCell,
    routing: dict[str, dict],
    *,
    dry_run: bool,
) -> tuple[int | None, list[dict]]:
    """Normalize scale agent usage records and synthesize effort-scaled tokens on dry-run.

    Agent stats can arrive in lexical order, even with missing rows.

    >>> from specs import parse_cell
    >>> routes = {str(i): dict(model=f"m{i}", effort="low", provider="codex",
    ...                        selection_reason="tier") for i in range(1, 11)}
    >>> arm = dict(agents=[dict(agent="agent-10"), dict(agent="agent-2")])
    >>> _, usage = _apply_scale_usage_and_routing(
    ...     arm, parse_cell("auto:default"), routes, dry_run=False)
    >>> [row["model"] for row in usage]
    ['m10', 'm2']
    """
    agents = arm_data.get("agents") or []
    ordered = list(routing.values())
    # Swarm assigns agent-N by one-based task position, before sorting stats.
    by_agent = {f"agent-{i}": route for i, route in enumerate(ordered, 1)}
    total_tokens: Counter[str] = Counter()
    total_units = 0
    all_units_known = bool(agents)
    usage_records: list[dict] = []

    for idx, agent in enumerate(agents, 1):
        route = routing.get(agent.get("task", ""))
        if route is None:
            route = by_agent.get(agent.get("agent"))
        if route is None and ordered:
            route = ordered[(idx - 1) % len(ordered)]
        if route is not None:
            model = route["model"]
            effort = route["effort"]
            provider = route["provider"]
            selection_reason = route["selection_reason"]
        else:
            model = cell.model
            effort = cell.effort
            provider = cell.provider
            selection_reason = "fixed cell"

        tok = agent.get("token_usage")
        units = _units_from_token_usage(tok)
        if units is None and dry_run:
            turns = max(1, int(agent.get("turns") or agent.get("land_attempts") or 1))
            events = synthetic_turn(model, effort, role="worker") * turns
            measured = measure_events(events)
            tok = {
                "input_tokens": measured["input"],
                "cached_input_tokens": measured["cached"],
                "output_tokens": measured["output"],
                "reasoning_output_tokens": measured["reasoning"],
            }
            units = measured["units"]
            agent["turns"] = measured["turns"]
            agent["token_usage"] = tok
        agent["model"] = model
        agent["effort"] = effort
        agent["provider"] = provider
        agent["selection_reason"] = selection_reason
        agent["units"] = units
        if tok:
            total_tokens.update(tok)
        if units is None:
            all_units_known = False
        else:
            total_units += units
        usage_records.append(
            {
                "role": "worker",
                "agent": agent.get("agent"),
                "provider": provider,
                "model": model,
                "effort": effort,
                "selection_reason": selection_reason,
                "units": units,
                "turns": agent.get("turns", 0),
                "known": units is not None,
            }
        )

    if total_tokens:
        arm_data["token_usage"] = dict(total_tokens)
    return (total_units if all_units_known else None), usage_records


def run_scale_trial(
    folder: Path,
    cell: ModelCell,
    rep: int,
    binary: Path,
    wrapper: Path,
    codex_cli: str | None,
    auto_policy: dict[str, str],
    *,
    gate_sleep: int,
    dry_run: bool,
    mutation_budget: int,
    mutation_min_kill: int,
    skip_mutation: bool,
    pricing: dict[str, dict[str, float]] | None = None,
) -> dict:
    import assist_live
    from specs import plan_task_effort, resolve_auto_target
    from vv import audit_row, diff_stats as git_diff_stats, run_mutation_proof

    trial_work = folder / f"{cell.cell_id}-r{rep}"
    result_file = trial_work / "result.json"
    if result_file.exists():
        return json.loads(result_file.read_text())

    trial_work.mkdir(parents=True, exist_ok=True)
    home_dir = trial_work / "home"
    home_dir.mkdir(exist_ok=True)
    os.environ["SWARM_HOME"] = str(home_dir)
    os.environ["UV_CACHE_DIR"] = str(folder / "uv")

    task_paths = assist_live.scale_tasks(trial_work)
    claude_cli = shutil.which("claude")
    routing: dict[str, dict] = {}

    if cell.is_auto:
        preview_repo = assist_live.fresh_repo(trial_work, "plan-preview", assist_live.SCALE)
        plan_info = plan_task_effort(
            binary,
            preview_repo,
            [Path(p) for p in task_paths],
            env=dict(os.environ, SWARM_HOME=str(home_dir)),
        )
        routing = _annotate_scale_tasks_for_auto(
            task_paths,
            plan_info,
            auto_policy,
            dry_run=dry_run,
            codex_cli=codex_cli,
            claude_cli=claude_cli,
        )
        shutil.rmtree(preview_repo, ignore_errors=True)
        default_target, _ = resolve_auto_target(
            auto_policy, tier=plan_info.get("tier", "medium"), role="worker", is_retry=False
        )
    else:
        default_target = cell

    if dry_run:
        runner = (str(assist_live.SCALE / "mock_runner.sh"), "--verify-feedback")
        base_flags = [*assist_live.SCALE_FLAGS, "--jobs", "1"]
    else:
        runner = _scale_runner_for_cell(
            default_target, codex_cli=codex_cli, claude_cli=claude_cli
        )
        base_flags = [*assist_live.SCALE_FLAGS, "--jobs", "6"]

    gate = f"sleep {gate_sleep} && {assist_live.SCALE_GATE}" if gate_sleep > 0 else assist_live.SCALE_GATE

    print(time.strftime("%H:%M:%S"), "scale", cell.cell_id, f"r{rep}", "start", flush=True)
    arm_data = assist_live.run_arm(
        trial_work,
        "scale",
        task_paths,
        [],
        gate=gate,
        fixture=assist_live.SCALE,
        base_flags=base_flags,
        swarm=binary,
        runner=runner,
    )
    arm_data.update(assist_live.scale_score(arm_data))
    base_sha = assist_live.git(Path(arm_data["repo"]), "rev-parse", "main")
    units, usage_records = _apply_scale_usage_and_routing(
        arm_data, cell, routing, dry_run=dry_run
    )

    mutation = {"ran": False, "skipped_reason": "not_run", "kill_rate_pct": None, "passed": None, "survivors": []}
    if not skip_mutation and arm_data.get("suite_passes") and arm_data["tip"] != base_sha:
        mutation = run_mutation_proof(
            binary,
            Path(arm_data["repo"]),
            base_sha,
            arm_data["tip"],
            assist_live.SCALE_GATE,
            budget=mutation_budget,
            min_kill=mutation_min_kill,
            gate_wrapper=wrapper,
            swarm_home=home_dir,
        )
    elif skip_mutation:
        mutation["skipped_reason"] = "skip_mutation"

    row = {
        "suite": "scale",
        **cell.to_dict(),
        "pair": "scale",
        "rep": rep,
        "arm": "scale",
        "repo": arm_data["repo"],
        "run_dir": arm_data["run_dir"],
        "base": base_sha,
        "tip": arm_data["tip"],
        "exit": arm_data["exit"],
        "wall_s": arm_data["wall_s"],
        "seconds": arm_data["wall_s"],
        "limit_s": 900,
        "limit_units": AUTONOMY_UNITS * 6,
        "summary": arm_data["summary"],
        "agents": arm_data["agents"],
        "usage": usage_records,
        "calls": len(usage_records),
        "units": units,
        "token_usage": arm_data.get("token_usage"),
        "total_cost_usd": arm_data.get("total_cost_usd"),
        "suite_passes": arm_data["suite_passes"],
        "correct_count": arm_data["correct_count"],
        "correct_total": arm_data["correct_total"],
        "correct_cases": arm_data["correct"],
        "diff_stats": git_diff_stats(Path(arm_data["repo"]), base_sha, arm_data["tip"]),
        "routing": routing,
        "mutation": mutation,
    }
    row = audit_row(row, suite="scale", pricing=pricing)
    save_json(result_file, row)
    print(
        "scale",
        cell.cell_id,
        f"r{rep}",
        f"landed={row['summary'].get('landed')}/{row['summary'].get('tasks')}",
        f"cases={row['correct_count']}/{row['correct_total']}",
        f"mut={mutation.get('kill_rate_pct')}",
        f"units={row['units']}",
        flush=True,
    )
    return row


# ---------------------------------------------------------------------------
# Subcommand handlers
# ---------------------------------------------------------------------------

def cmd_preflight(args: argparse.Namespace) -> int:
    from preflight import check_environment, find_codex_cli, format_preflight
    from specs import load_auto_policy, resolve_cells

    models = parse_models_arg(args.models)
    cells = resolve_cells(models, args.preset)
    auto_policy = load_auto_policy(args.auto_policy)
    codex_cli, cli_warnings = find_codex_cli(args.codex)
    report = check_environment(
        swarm_bin=args.swarm.resolve(),
        codex_cli=codex_cli,
        cells=cells,
        auto_policy=auto_policy,
        probe_models=args.probe_models,
    )
    existing = set(report.get("warnings", []))
    for warning in cli_warnings:
        if warning not in existing:
            report.setdefault("warnings", []).append(warning)
            existing.add(warning)
    if args.json:
        print(json.dumps(report, indent=2))
    else:
        print(format_preflight(report))
    return 0 if report.get("ok") else 1


def _select_autonomy_goal_pool(goal_pack: str, *, dry_run: bool) -> dict[str, Goal]:
    base_pool = DRY_GOALS if dry_run else LIVE_GOALS
    if goal_pack == "standard":
        return dict(base_pool)
    if goal_pack == "polyglot":
        return {"P1": polyglot.GOAL}
    if goal_pack == "hard":
        return dict(HARD_GOALS)
    if goal_pack == "all":
        return {**base_pool, **HARD_GOALS}
    raise ValueError(f"unknown --goal-pack {goal_pack!r} (expected standard, hard, polyglot or all)")


def check_polyglot_availability(folder, cells, codex_cli, wrapper, *, dry_run):
    """Check both interpreters inside the actual gate sandbox before paid calls."""
    from preflight import probe_codex_cell

    source, _ = fixture(folder, "P1")
    code = run_check(folder, source, polyglot.GOAL, "gate", "runtime", wrapper)
    probes = []
    if not code and not dry_run:
        probes = [probe_codex_cell(codex_cli, cell) for cell in cells]
    save_json(folder / "availability.json", {
        "gate_exit": code, "node": shutil.which("node"), "dry_run": dry_run,
        "probes": probes,
    })
    if code:
        raise ValueError(f"P1 uv/Python and Node.js gate failed, see {folder / 'runtime-gate.log'}")
    failed = [f"{p['cell_id']} ({p['detail']})" for p in probes if not p["ok"]]
    if failed:
        raise ValueError("P1 model probe failed for " + ", ".join(failed))


def _validate_autonomy_args(args: argparse.Namespace) -> tuple[
    Path, list[ModelCell], dict[str, str], tuple[str, ...], dict[str, Goal], Path, str | None, dict[str, dict[str, float]]
]:
    from preflight import find_codex_cli
    from pricing import load_pricing
    from specs import load_auto_policy, resolve_cells

    if args.reps < 1:
        raise ValueError(f"--reps must be positive, got {args.reps}")
    if args.dry_run and args.rehearse:
        raise ValueError("--dry-run and --rehearse are different modes; pass only one")
    folder = ensure_private_folder(args.folder)
    cells = resolve_cells(parse_models_arg(args.models), args.preset)
    auto_policy = load_auto_policy(args.auto_policy)
    pricing = load_pricing(getattr(args, "pricing", None))
    arms = parse_arms_arg(args.arms)
    goal_pack = getattr(args, "goal_pack", "standard") or "standard"
    if goal_pack == "polyglot":
        if args.command != "autonomy" or args.rehearse or args.dry_run == args.live:
            raise ValueError("use autonomy --goal-pack polyglot with exactly one of --dry-run or --live")
        if any(c.provider != "codex" for c in cells):
            raise ValueError("polyglot requires fixed Codex cells via --models or --preset codex-matrix")
    elif getattr(args, "live", False):
        raise ValueError("--live is specific to --goal-pack polyglot")
    goal_pool = _select_autonomy_goal_pool(goal_pack, dry_run=bool(args.dry_run))
    goals = choose_goals(goal_pool, args.goals)
    if not goals:
        raise ValueError("no goals selected")
    problems = [
        p
        for p in goal_problems(goals)
        if not any(
            p.startswith(f"{k}:") and "is missing from the request text" in p and GOAL_META.get(k, {}).get("discovery")
            for k in goals
        )
    ]
    if problems:
        raise ValueError("goals validation failed: " + "; ".join(problems))
    if any(g.source == "swift-app" for g in goals.values()) and not args.swift_app:
        raise ValueError("Swift/Xcode app goals require --swift-app <path>")
    if args.rehearse and REPO_ROOT in args.rehearse.resolve().parents:
        raise ValueError(f"{args.rehearse} is inside repository; keep reference patches private")
    binary = args.swarm.resolve()
    if not binary.is_file():
        raise ValueError(f"{binary} does not exist; build swarm or pass --swarm")
    if args.dry_run and goal_pack == "polyglot":
        codex_cli, cli_warnings = None, []
    else:
        codex_cli, cli_warnings = find_codex_cli(args.codex)
    for w in cli_warnings:
        print(f"warning: {w}", file=sys.stderr)
    if not (args.dry_run or args.rehearse):
        needs_codex = any(
            c.provider == "codex" or (c.is_auto and any(v.startswith("codex:") for v in auto_policy.values()))
            for c in cells
        )
        if needs_codex and not codex_cli:
            raise ValueError("live codex cells require --codex (or ChatGPT Codex CLI)")
    return folder, cells, auto_policy, arms, goals, binary, codex_cli, pricing


def run_autonomy_suite(args: argparse.Namespace) -> tuple[list[dict], dict | None, dict]:
    from dashboard import write_dashboard
    from report import render_report
    from vv import run_autonomy_disagreements

    folder, cells, auto_policy, arms, goals, binary, codex_cli, pricing = _validate_autonomy_args(args)
    os.umask(0o077)
    folder.mkdir(parents=True, exist_ok=True, mode=0o700)
    harness, wrapper = snapshot_harness(folder)
    runner = harness / "model_matrix" / ("scripted_matrix.py" if (args.dry_run or args.rehearse) else "run.py")
    cell_map = {c.cell_id: c for c in cells}
    order = schedule_blocks(list(goals), args.reps, args.seed, arms, [c.cell_id for c in cells])
    plan = {
        "suite": "autonomy",
        "goal_pack": getattr(args, "goal_pack", "standard") or "standard",
        "cells": [c.to_dict() for c in cells],
        "auto_policy": auto_policy,
        "arms": list(arms),
        "goals": sorted(goals),
        "order": [list(item) for item in order],
        "seed": args.seed,
        "reps": args.reps,
        "dry_run": bool(args.dry_run),
        "rehearsal": bool(args.rehearse),
        "bases": ({"P1": fixture(folder, "P1")[1]} if "P1" in goals
                  else {} if args.dry_run else LIVE_BASES),
        "mutation_budget": args.mutation_budget,
        "mutation_min_kill": args.mutation_min_kill,
        "skip_mutation": bool(args.skip_mutation),
        "skip_probes": bool(args.skip_probes),
        "hashes": harness_hashes(binary, args.auto_policy, auto_policy),
    }
    check_frozen_plan(folder, plan)
    if "P1" in goals:
        check_polyglot_availability(folder, cells, codex_cli, wrapper, dry_run=args.dry_run)

    tiers: dict[str, str] = {}
    rows: list[dict] = []
    for key, rep, arm, cell_id in order:
        goal = goals[key]
        meta = GOAL_META.get(key)
        if key in DRY_GOALS or (meta is not None and meta.get("base_files") is not None):
            source, base = fixture(folder, key)
        else:
            source = REPO_ROOT if goal.source == "swarmspace" else args.swift_app.resolve()
            base = LIVE_BASES[goal.source]
        if key not in tiers:
            probe_home = folder / "plan-probe-home"
            probe_home.mkdir(exist_ok=True)
            tiers[key] = determine_recommended_tier(
                binary,
                source,
                goal,
                folder,
                dict(os.environ, SWARM_HOME=str(probe_home)),
            )
        row = run_autonomy_trial(
            folder,
            cell_map[cell_id],
            key,
            rep,
            arm,
            goal,
            source,
            base,
            binary,
            runner,
            wrapper,
            codex_cli,
            auto_policy,
            recommended_tier=tiers[key],
            dry_run=bool(args.dry_run),
            rehearse=args.rehearse.resolve() if args.rehearse else None,
            mutation_budget=args.mutation_budget,
            mutation_min_kill=args.mutation_min_kill,
            skip_mutation=bool(args.skip_mutation),
            pricing=pricing,
        )
        rows.append(row)
        save_json(folder / "rows.json", rows)

    disagree = None
    if not args.skip_probes:
        disagree = run_autonomy_disagreements(folder, rows, goals)
        save_json(folder / "disagree.json", disagree)

    report_md, summary = render_report(
        rows,
        cells=[c.cell_id for c in cells],
        suite="autonomy",
        disagreement=disagree,
        plan=plan,
        pricing=pricing,
    )
    save_json(folder / "summary.json", summary)
    (folder / "report.md").write_text(report_md + "\n")
    write_dashboard(folder, summary, rows)
    return rows, disagree, summary


def cmd_autonomy(args: argparse.Namespace) -> int:
    run_autonomy_suite(args)
    folder = args.folder.resolve()
    print((folder / "report.md").read_text())
    print(f"Dashboard: {folder / 'dashboard.html'}")
    return 0


def run_scale_suite(args: argparse.Namespace) -> tuple[list[dict], dict]:
    from dashboard import write_dashboard
    from preflight import find_codex_cli
    from pricing import load_pricing
    from report import render_report
    from specs import load_auto_policy, resolve_cells

    if args.reps < 1:
        raise ValueError(f"--reps must be positive, got {args.reps}")
    if args.gate_sleep < 0:
        raise ValueError(f"--gate-sleep must be non-negative, got {args.gate_sleep}")
    folder = ensure_private_folder(args.folder)
    cells = resolve_cells(parse_models_arg(args.models), args.preset)
    auto_policy = load_auto_policy(args.auto_policy)
    pricing = load_pricing(getattr(args, "pricing", None))
    binary = args.swarm.resolve()
    if not binary.is_file():
        raise ValueError(f"{binary} does not exist; build swarm or pass --swarm")
    codex_cli, cli_warnings = find_codex_cli(args.codex)
    for w in cli_warnings:
        print(f"warning: {w}", file=sys.stderr)
    if not args.dry_run:
        needs_codex = any(
            c.provider == "codex" or (c.is_auto and any(v.startswith("codex:") for v in auto_policy.values()))
            for c in cells
        )
        if needs_codex and not codex_cli:
            raise ValueError("live codex scale cells require --codex (or ChatGPT Codex CLI)")

    os.umask(0o077)
    folder.mkdir(parents=True, exist_ok=True, mode=0o700)
    _, wrapper = snapshot_harness(folder)
    cell_map = {c.cell_id: c for c in cells}
    order = schedule_blocks(["scale"], args.reps, args.seed, ["scale"], [c.cell_id for c in cells])
    plan = {
        "suite": "scale",
        "cells": [c.to_dict() for c in cells],
        "auto_policy": auto_policy,
        "order": [list(item) for item in order],
        "seed": args.seed,
        "reps": args.reps,
        "gate_sleep": args.gate_sleep,
        "dry_run": bool(args.dry_run),
        "mutation_budget": args.mutation_budget,
        "mutation_min_kill": args.mutation_min_kill,
        "skip_mutation": bool(args.skip_mutation),
        "hashes": harness_hashes(binary, args.auto_policy, auto_policy),
    }
    check_frozen_plan(folder, plan)

    rows: list[dict] = []
    for _, rep, _, cell_id in order:
        row = run_scale_trial(
            folder,
            cell_map[cell_id],
            rep,
            binary,
            wrapper,
            codex_cli,
            auto_policy,
            gate_sleep=args.gate_sleep,
            dry_run=bool(args.dry_run),
            mutation_budget=args.mutation_budget,
            mutation_min_kill=args.mutation_min_kill,
            skip_mutation=bool(args.skip_mutation),
            pricing=pricing,
        )
        rows.append(row)
        save_json(folder / "rows.json", rows)

    report_md, summary = render_report(
        rows,
        cells=[c.cell_id for c in cells],
        suite="scale",
        disagreement=None,
        plan=plan,
        pricing=pricing,
    )
    save_json(folder / "summary.json", summary)
    (folder / "report.md").write_text(report_md + "\n")
    write_dashboard(folder, summary, rows)
    return rows, summary


def cmd_scale(args: argparse.Namespace) -> int:
    run_scale_suite(args)
    folder = args.folder.resolve()
    print((folder / "report.md").read_text())
    print(f"Dashboard: {folder / 'dashboard.html'}")
    return 0


def cmd_all(args: argparse.Namespace) -> int:
    from dashboard import write_dashboard
    from pricing import load_pricing
    from report import render_report
    from specs import load_auto_policy, resolve_cells

    folder = ensure_private_folder(args.folder)
    os.umask(0o077)
    folder.mkdir(parents=True, exist_ok=True, mode=0o700)

    autonomy_args = argparse.Namespace(**vars(args))
    autonomy_args.folder = folder / "autonomy"
    autonomy_rows, disagree, _ = run_autonomy_suite(autonomy_args)

    scale_args = argparse.Namespace(**vars(args))
    scale_args.folder = folder / "scale"
    scale_rows, _ = run_scale_suite(scale_args)

    cells = resolve_cells(parse_models_arg(args.models), args.preset)
    auto_policy = load_auto_policy(args.auto_policy)
    pricing = load_pricing(getattr(args, "pricing", None))
    combined_rows = autonomy_rows + scale_rows
    save_json(folder / "rows.json", combined_rows)
    if disagree is not None:
        save_json(folder / "disagree.json", disagree)
    combined_plan = {
        "suite": "all",
        "goal_pack": getattr(args, "goal_pack", "standard") or "standard",
        "cells": [c.to_dict() for c in cells],
        "auto_policy": auto_policy,
        "seed": args.seed,
        "reps": args.reps,
        "dry_run": bool(args.dry_run),
        "hashes": harness_hashes(args.swarm.resolve(), args.auto_policy, auto_policy),
    }
    save_json(folder / "plan.json", combined_plan)
    report_md, summary = render_report(
        combined_rows,
        cells=[c.cell_id for c in cells],
        suite="all",
        disagreement=disagree,
        plan=combined_plan,
        pricing=pricing,
    )
    save_json(folder / "summary.json", summary)
    (folder / "report.md").write_text(report_md + "\n")
    write_dashboard(folder, summary, combined_rows)
    print(report_md)
    print(f"Dashboard: {folder / 'dashboard.html'}")
    return 0


def cmd_report(args: argparse.Namespace) -> int:
    from dashboard import write_dashboard
    from pricing import load_pricing
    from report import render_report
    from vv import audit_row

    folder = args.folder.resolve()
    rows_path = folder / "rows.json"
    if not rows_path.is_file():
        raise ValueError(f"missing {rows_path}")
    raw_rows = json.loads(rows_path.read_text())
    disagree_path = folder / "disagree.json"
    disagree = json.loads(disagree_path.read_text()) if disagree_path.is_file() else None
    plan_path = folder / "plan.json"
    plan = json.loads(plan_path.read_text()) if plan_path.is_file() else None
    pricing = load_pricing(getattr(args, "pricing", None))

    suites = {row.get("suite", "autonomy") for row in raw_rows}
    suite = (plan or {}).get("suite") or ("all" if len(suites) > 1 else next(iter(suites), "autonomy"))
    audited = [audit_row(row, suite=row.get("suite", suite), pricing=pricing) for row in raw_rows]

    if plan and plan.get("cells"):
        cells = [c["cell_id"] for c in plan["cells"]]
    else:
        seen: dict[str, None] = {}
        for row in audited:
            if row.get("cell_id"):
                seen.setdefault(row["cell_id"], None)
        cells = list(seen)

    report_md, summary = render_report(
        audited,
        cells=cells,
        suite=suite,
        disagreement=disagree,
        plan=plan,
        pricing=pricing,
    )
    save_json(folder / "summary.json", summary)
    (folder / "report.md").write_text(report_md + "\n")
    write_dashboard(folder, summary, audited)
    print(report_md)
    print(f"Dashboard: {folder / 'dashboard.html'}")
    return 0


# ---------------------------------------------------------------------------
# Argument parser
# ---------------------------------------------------------------------------

def _add_common_matrix_flags(p: argparse.ArgumentParser) -> None:
    p.add_argument("--models", nargs="+", metavar="SPEC", help="model specs (<provider>:<model>@<effort> or auto[:policy])")
    p.add_argument("--preset", help="named preset from specs.PRESETS (default: full)")
    p.add_argument("--auto-policy", type=Path, help="JSON override file for auto:<policy>")
    p.add_argument("--pricing", type=Path, help="JSON override file for per-model USD/1M token rates")
    p.add_argument("--swarm", type=Path, default=default_swarm_bin(), help="path to swarm binary")
    p.add_argument("--codex", help="path to codex CLI binary")


def _add_autonomy_flags(p: argparse.ArgumentParser) -> None:
    p.add_argument("--arms", default="one", help="comma-separated arms from solo,one,team (default: one)")
    p.add_argument("--goal-pack", default="standard", choices=("standard", "hard", "polyglot", "all"), help="autonomy goal pack (default: standard)")
    p.add_argument("--goals", metavar="KEYS", help="comma-separated goal keys (default: all in pool)")
    p.add_argument("--swift-app", type=Path, help="Swift/Xcode app checkout for live Swift/Xcode app goals")
    p.add_argument("--rehearse", type=Path, metavar="REFERENCES", help="private directory of <key>.patch files")
    p.add_argument("--skip-probes", action="store_true", help="skip cross-model differential probe checks")


def _add_run_flags(p: argparse.ArgumentParser) -> None:
    p.add_argument("--reps", type=int, default=1, help="repetitions per block (default: 1)")
    p.add_argument("--seed", type=int, default=DEFAULT_SEED, help=f"PRNG seed (default: {DEFAULT_SEED})")
    p.add_argument("--mutation-budget", type=int, default=DEFAULT_MUTATION_BUDGET)
    p.add_argument("--mutation-min-kill", type=int, default=DEFAULT_MUTATION_MIN_KILL)
    p.add_argument("--skip-mutation", action="store_true", help="skip swarm verify mutation proof checks")
    p.add_argument("--dry-run", action="store_true", help="use offline scripted dry-run workers")


def build_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = p.add_subparsers(dest="command", required=True)

    pf = sub.add_parser("preflight", help="verify swarm, codex, disk space, and optional model probes")
    _add_common_matrix_flags(pf)
    pf.add_argument("--probe-models", action="store_true", help="run minimal read-only probe per concrete codex cell")
    pf.add_argument("--json", action="store_true", help="emit JSON instead of text report")

    au = sub.add_parser("autonomy", help="run autonomy model x effort matrix")
    au.add_argument("folder", type=Path, help="private output directory under /private/tmp or temp dir")
    au.add_argument("--live", action="store_true", help="authorize live polyglot model probes and trials")
    _add_common_matrix_flags(au)
    _add_autonomy_flags(au)
    _add_run_flags(au)

    sc = sub.add_parser("scale", help="run 12-task scale model x effort matrix")
    sc.add_argument("folder", type=Path, help="private output directory under /private/tmp or temp dir")
    _add_common_matrix_flags(sc)
    _add_run_flags(sc)
    sc.add_argument("--gate-sleep", type=int, default=0, help="sleep seconds before scale gate (default: 0)")

    al = sub.add_parser("all", help="run both autonomy and scale suites and render combined report")
    al.add_argument("folder", type=Path, help="private output directory under /private/tmp or temp dir")
    _add_common_matrix_flags(al)
    _add_autonomy_flags(al)
    _add_run_flags(al)
    al.add_argument("--gate-sleep", type=int, default=0, help="sleep seconds before scale gate (default: 0)")

    rp = sub.add_parser("report", help="re-render report.md, summary.json, and dashboard.html from saved rows.json")
    rp.add_argument("folder", type=Path, help="finished run folder containing rows.json")
    rp.add_argument("--pricing", type=Path, help="JSON override file for per-model USD/1M token rates")
    return p


def main(argv: list[str] | None = None) -> int:
    if argv is None:
        argv = sys.argv[1:]
    if len(argv) >= 2 and argv[0] == "--_live-worker":
        live_worker_main(argv[1])
        return 0
    parser = build_parser()
    args = parser.parse_args(argv)
    try:
        if args.command == "preflight":
            return cmd_preflight(args)
        if args.command == "autonomy":
            return cmd_autonomy(args)
        if args.command == "scale":
            return cmd_scale(args)
        if args.command == "all":
            return cmd_all(args)
        if args.command == "report":
            return cmd_report(args)
    except ValueError as error:
        parser.error(str(error))
    return 1


if __name__ == "__main__":
    raise SystemExit(main())
