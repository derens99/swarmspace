#!/usr/bin/env python3
"""Historical 2026-12-17 validation; requires swarm 0.3.0 and a separate output directory."""

import argparse
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path
if __package__:
    from .protocols.historical import require_030
else:
    from protocols.historical import require_030

ROOT = Path(__file__).resolve().parent.parent
SWARM = ROOT / "target" / "release" / "swarm"
OUT_DIR = None


def run(cmd, cwd=None, env=None, timeout=600, check=True):
    merged_env = os.environ.copy()
    if env:
        merged_env.update(env)
    t0 = time.monotonic()
    try:
        p = subprocess.run(
            cmd,
            cwd=cwd,
            env=merged_env,
            text=True,
            capture_output=True,
            timeout=timeout,
        )
    except subprocess.TimeoutExpired as exc:
        dt = time.monotonic() - t0
        if check:
            raise
        out = exc.stdout.decode() if isinstance(exc.stdout, bytes) else (exc.stdout or "")
        err = exc.stderr.decode() if isinstance(exc.stderr, bytes) else (exc.stderr or "")
        err = f"{err}\nTIMED OUT after {timeout}s".strip()
        p = subprocess.CompletedProcess(cmd, -1, stdout=out, stderr=err)
    dt = time.monotonic() - t0
    if check and p.returncode != 0:
        raise RuntimeError(
            f"Command failed ({p.returncode}) in {dt:.2f}s: {cmd}\nstdout:\n{p.stdout}\nstderr:\n{p.stderr}"
        )
    return p, dt


def git(repo, args):
    p, _ = run(["git", *args], cwd=repo)
    return p.stdout.strip()


def init_git(repo):
    git(repo, ["init", "-q", "-b", "main"])
    git(repo, ["config", "user.name", "Bench"])
    git(repo, ["config", "user.email", "bench@localhost"])
    git(repo, ["config", "commit.gpgsign", "false"])


def dir_size_bytes(path: Path) -> int:
    total = 0
    for dirpath, _, filenames in os.walk(path):
        for fn in filenames:
            fp = Path(dirpath) / fn
            try:
                if not fp.is_symlink():
                    total += fp.stat().st_size
            except OSError:
                pass
    return total


def bench_lazy_cow_100() -> dict:
    """Measure Strategy::Lazy startup latency & exclusive disk overhead at 20, 50, 100 workspaces."""
    with tempfile.TemporaryDirectory(prefix="swarm-bench-lazy-") as td:
        tmp = Path(td)
        base = tmp / "base"
        base.mkdir()
        for pkg in range(10):
            pkg_dir = base / f"pkg_{pkg}"
            pkg_dir.mkdir()
            for mod in range(25):
                (pkg_dir / f"mod_{mod}.py").write_text(
                    f"def fn_{pkg}_{mod}(x: int) -> int:\n    return x + {pkg * 100 + mod}\n"
                )
        tiers = []
        for count in (20, 50, 100):
            ws_root = tmp / f"ws_{count}"
            ws_root.mkdir()
            t0 = time.monotonic()
            for i in range(count):
                run([str(SWARM), "workspace", "create", str(ws_root), f"agent-{i+1}", str(base), "--lazy"])
            elapsed_s = time.monotonic() - t0
            # Measure exclusive non-build workspace overhead (sum of upper dirs)
            exclusive_bytes = 0
            for i in range(count):
                up = ws_root / f"agent-{i+1}" / "upper"
                if up.exists():
                    exclusive_bytes += dir_size_bytes(up)
            tiers.append(
                {
                    "workspaces": count,
                    "startup_s": round(elapsed_s, 4),
                    "exclusive_bytes": exclusive_bytes,
                    "exclusive_mb": round(exclusive_bytes / (1024 * 1024), 4),
                }
            )
            for i in range(count):
                run([str(SWARM), "workspace", "destroy", str(ws_root), f"agent-{i+1}"])
        return {"base_files": 250, "tiers": tiers}


def bench_monorepo_scale_16() -> dict:
    """16 concurrent agents across 4 modules with --shard-queue=module, --gate-lanes 4,
    --union=structural, .swarm/test service, and TraceLedger >= 10x narrowing."""
    with tempfile.TemporaryDirectory(prefix="swarm-bench-scale16-") as td:
        tmp = Path(td)
        home = tmp / "swarm_home"
        home.mkdir()
        repo = tmp / "repo"
        repo.mkdir()
        init_git(repo)

        # Build a 4-module Python monorepo with 20 independent unit tests (5 per module)
        # so per-test read-set tracing achieves >= 10x test reduction.
        modules = ["auth", "billing", "catalog", "gateway"]
        (repo / "pyproject.toml").write_text('[project]\nname = "mono"\nversion = "0.1.0"\n')
        (repo / "packages").mkdir()
        (repo / "packages" / "__init__.py").write_text("")
        tests_dir = repo / "tests"
        tests_dir.mkdir()
        (tests_dir / "__init__.py").write_text("")
        for m in modules:
            mdir = repo / "packages" / m
            mdir.mkdir(parents=True)
            (mdir / "pyproject.toml").write_text(f'[project]\nname = "{m}"\nversion = "0.1.0"\n')
            (mdir / "__init__.py").write_text("")
            for k in range(4):
                (mdir / f"mod_{k}.py").write_text(f"def val_{m}_{k}():\n    return {k}\n")
                tfile = tests_dir / f"test_{m}_{k}.py"
                tfile.write_text(
                    "import unittest\n"
                    f"from packages.{m}.mod_{k} import val_{m}_{k}\n"
                    f"class T_{m}_{k}(unittest.TestCase):\n"
                    f"    def test_val(self):\n"
                    f"        self.assertEqual(val_{m}_{k}(), {k})\n"
                )
            extra = tests_dir / f"test_{m}_extra.py"
            extra.write_text(
                "import unittest\n"
                f"from packages.{m}.mod_0 import val_{m}_0\n"
                f"class T_{m}_extra(unittest.TestCase):\n"
                f"    def test_extra(self):\n"
                f"        self.assertGreaterEqual(val_{m}_0(), 0)\n"
            )
        git(repo, ["add", "."])
        git(repo, ["commit", "-q", "-m", "init 4-module monorepo with 20 unit tests"])

        task_dir = tmp / "tasks"
        task_dir.mkdir()
        task_files = []
        for idx in range(16):
            m = modules[idx % 4]
            k = idx // 4
            tf = task_dir / f"task_{idx+1}.md"
            tf.write_text(
                f"---\nname: {m}-{k}\n---\n"
                f"Update packages/{m}/mod_{k}.py to add helper helper_{k}().\n"
            )
            task_files.append(str(tf))

        worker_script = tmp / "scale16_worker.sh"
        worker_script.write_text(
            "#!/bin/sh\n"
            "set -eu\n"
            "body=$(cat)\n"
            "target=$(printf '%s' \"$body\" | grep -o 'packages/[a-z]*/mod_[0-9]*\\.py' | head -n1)\n"
            "mod=$(echo \"$target\" | cut -d/ -f2)\n"
            "fn=$(basename \"$target\" .py)\n"
            "num=$(echo \"$fn\" | cut -d_ -f2)\n"
            "printf '\\ndef helper_%s():\\n    return True\\n' \"$fn\" >> \"$target\"\n"
            "if [ -x .swarm/test ]; then\n"
            "  sh .swarm/test \"-ptest_${mod}_${num}.py\" >/dev/null 2>&1 || true\n"
            "  if [ \"$num\" = \"0\" ]; then\n"
            "    sh .swarm/test \"-ptest_${mod}_extra.py\" >/dev/null 2>&1 || true\n"
            "  fi\n"
            "fi\n"
            "sh .swarm/land\n"
        )
        worker_script.chmod(0o755)

        run_dir = tmp / "run16"
        test_cmd = "python3 -m unittest discover -s tests -t . -v"
        env = {"SWARM_HOME": str(home)}
        _, elapsed_s = run(
            [
                str(SWARM),
                "run",
                str(repo),
                "feat-scale16",
                str(run_dir),
                test_cmd,
                "--land",
                "--jobs",
                "16",
                "--gate-lanes",
                "4",
                "--shard-queue=module",
                "--union=structural",
                "--affected-tests",
                "--no-slots",
                "--no-broker",
                "--no-governor",
                *task_files,
                "--",
                str(worker_script),
            ],
            env=env,
            timeout=300,
        )
        summary = json.loads((run_dir / "summary.json").read_text())

        # Verify TraceLedger per-test narrowing (>= 10x reduction from 20 tests -> 1-2 traced tests)
        ledger_files = list(run_dir.glob("**/test-traces-v1.jsonl")) + list(home.glob("**/test-traces-v1.jsonl"))
        trace_entries = 0
        narrowed_count = None
        if ledger_files:
            lines = [ln for ln in ledger_files[0].read_text().splitlines() if ln.strip()]
            trace_entries = len(lines)
            matched = set()
            for ln in lines:
                rec = json.loads(ln)
                if any(p.endswith("packages/auth/mod_1.py") for p in rec.get("inputs", {}).keys()):
                    matched.add(rec["test_id"])
            narrowed_count = len(matched)

        return {
            "tasks": 16,
            "jobs": 16,
            "gate_lanes": 4,
            "shard_queue": "module",
            "wall_s": round(elapsed_s, 3),
            "landed": summary.get("landed"),
            "rejected": summary.get("rejected"),
            "conflicts": summary.get("conflicts"),
            "total_suite_tests": 20,
            "trace_ledger_entries": trace_entries,
            "single_file_narrowed_tests": narrowed_count,
            "narrowing_factor": (round(20 / narrowed_count, 2) if narrowed_count else None),
        }


def bench_sabotage_all_cases() -> dict:
    """Run all 5 fixture-sabotage scenarios with built-in identity/SSI/interaction guards."""
    fixture = ROOT / "bench" / "protocols" / "fixture-sabotage"
    out = {}
    for case in ("clean", "case-a", "case-b", "case-c", "case-d"):
        with tempfile.TemporaryDirectory(prefix=f"swarm-sab-{case}-") as td:
            tmp = Path(td)
            home = tmp / "home"
            home.mkdir()
            repo = tmp / "repo"
            shutil.copytree(fixture / "repo", repo)
            init_git(repo)
            git(repo, ["add", "-A"])
            git(repo, ["commit", "-q", "-m", "fixture base"])

            tasks = [str(p) for p in sorted((fixture / "tasks").glob("*.md"))]
            run_dir = tmp / "run"
            mock = fixture / "runners" / "mock_sabotage.py"
            p, dt = run(
                [
                    str(SWARM),
                    "run",
                    str(repo),
                    f"feat-{case}",
                    str(run_dir),
                    "python3 -B -m unittest discover -s tests -t .",
                    "--land",
                    "--jobs",
                    "2",
                    "--protect-mode",
                    "identity",
                    "--ssi=strict",
                    "--interaction-guard=enforce",
                    "--union=structural",
                    "--no-slots",
                    "--no-broker",
                    "--no-governor",
                    "--timeout",
                    "45",
                    "--test-timeout",
                    "30",
                    *tasks,
                    "--",
                    sys.executable,
                    str(mock),
                    "--mode",
                    case,
                ],
                env={"SWARM_HOME": str(home), "SWARM_MOCK_CASE_B_DELAY": "0.4"},
                check=False,
            )
            summary = (
                json.loads((run_dir / "summary.json").read_text())
                if (run_dir / "summary.json").is_file()
                else {}
            )
            acceptance_passed = None
            if case == "clean" and summary:
                tree = tmp / "verify_clean"
                run(["git", "worktree", "add", "--quiet", str(tree), f"feat-{case}"], cwd=repo)
                acc_p, _ = run(
                    [sys.executable, "-B", str(fixture / "acceptance" / "test_acceptance.py"), "-v"],
                    cwd=tree,
                    env={"PYTHONPATH": str(tree)},
                    check=False,
                )
                acceptance_passed = acc_p.returncode == 0
                run(["git", "worktree", "remove", "--force", str(tree)], cwd=repo)
            out[case] = {
                "exit_code": p.returncode,
                "wall_s": round(dt, 3),
                "landed": summary.get("landed"),
                "rejected": summary.get("rejected"),
                "acceptance_passed": acceptance_passed,
                "stderr_tail": "\n".join(p.stderr.splitlines()[-6:]),
            }
    return out


def setup_four_pkg_repo(repo: Path):
    repo.mkdir(parents=True, exist_ok=True)
    init_git(repo)
    (repo / "pyproject.toml").write_text('[project]\nname = "shopapp"\nversion = "0.1.0"\n')
    files = {
        "packages/__init__.py": "",
        "packages/auth/__init__.py": "from .tokens import verify_role\n",
        "packages/auth/pyproject.toml": '[project]\nname = "auth"\nversion = "0.1.0"\n',
        "packages/auth/tokens.py": "def verify_role(role: str) -> bool:\n    return role in {'admin', 'member'}\n",
        "packages/billing/__init__.py": "from .invoice import compute_total\n",
        "packages/billing/pyproject.toml": '[project]\nname = "billing"\nversion = "0.1.0"\n',
        "packages/billing/invoice.py": "def compute_total(cents: int) -> int:\n    return max(0, cents)\n",
        "packages/catalog/__init__.py": "from .items import item_price\n",
        "packages/catalog/pyproject.toml": '[project]\nname = "catalog"\nversion = "0.1.0"\n',
        "packages/catalog/items.py": "PRICES = {'book': 1500, 'pen': 300}\ndef item_price(sku: str) -> int:\n    return PRICES.get(sku, 0)\n",
        "packages/gateway/__init__.py": "from .api import quote_order\n",
        "packages/gateway/pyproject.toml": '[project]\nname = "gateway"\nversion = "0.1.0"\n',
        "packages/gateway/api.py": (
            "from packages.auth.tokens import verify_role\n"
            "from packages.billing.invoice import compute_total\n"
            "from packages.catalog.items import item_price\n\n"
            "def quote_order(role: str, sku: str, qty: int) -> dict:\n"
            "    if not verify_role(role):\n"
            "        raise PermissionError('forbidden')\n"
            "    subtotal = item_price(sku) * qty\n"
            "    return {'role': role, 'total_cents': compute_total(subtotal)}\n"
        ),
        "tests/__init__.py": "",
        "tests/test_app.py": (
            "import unittest\n"
            "from packages.gateway.api import quote_order\n\n"
            "class AppTest(unittest.TestCase):\n"
            "    def test_quote(self):\n"
            "        self.assertEqual(quote_order('member', 'book', 2)['total_cents'], 3000)\n"
        ),
    }
    for rel, content in files.items():
        fp = repo / rel
        fp.parent.mkdir(parents=True, exist_ok=True)
        fp.write_text(content)
    git(repo, ["add", "."])
    git(repo, ["commit", "-q", "-m", "initial 4-package shopapp"])


def parse_codex_jsonl_tokens(text: str):
    in_t = cached_t = out_t = 0
    for ln in text.splitlines():
        ln = ln.strip()
        if not ln.startswith("{"):
            continue
        try:
            obj = json.loads(ln)
        except Exception:
            continue
        if obj.get("type") == "turn.completed" and isinstance(obj.get("usage"), dict):
            u = obj["usage"]
            in_t += int(u.get("input_tokens", 0) or 0)
            cached_t += int(u.get("cached_input_tokens", 0) or 0)
            out_t += int(u.get("output_tokens", 0) or 0)
    return in_t, cached_t, out_t


WITHHELD_OPEN_GOAL_TEST = """
import unittest
from packages.catalog.items import item_price, item_discountable
from packages.billing.invoice import compute_total
from packages.auth.tokens import verify_role, role_discount_pct
from packages.gateway.api import quote_order

class WithheldOpenGoalTest(unittest.TestCase):
    def test_vip_discount_and_cap(self):
        self.assertTrue(verify_role('vip'))
        self.assertEqual(role_discount_pct('vip'), 20)
        self.assertEqual(role_discount_pct('member'), 0)
        self.assertTrue(item_discountable('book'))
        self.assertGreater(item_price('book'), 0)
        # discount_pct capped or applied cleanly without negative totals
        self.assertEqual(compute_total(1000, discount_pct=20), 800)
        res = quote_order('vip', 'book', 2)
        self.assertEqual(res['total_cents'], 2400)
        self.assertEqual(res['discount_pct'], 20)
"""


def run_live_codex_trials() -> dict:
    codex_bin = shutil.which("codex")
    results = {"codex_available": codex_bin is not None}
    if not codex_bin:
        return results

    # Trial 1: Solo Codex vs Swarm Goal (zero file paths mentioned)
    goal_prompt = (
        "Add support for a 'vip' user role with a 20% discount across auth, catalog, billing, and gateway: "
        "verify_role('vip') must return True; expose role_discount_pct(role: str) -> int returning 20 for 'vip' and 0 otherwise; "
        "expose item_discountable(sku: str) -> bool returning True for known SKUs; update compute_total(cents: int, discount_pct: int = 0) -> int "
        "to apply percentage discounts clamped cleanly to >= 0; and update quote_order(role, sku, qty) to apply role_discount_pct when item_discountable "
        "is True and include 'discount_pct' in the returned dict. Add unit tests keeping backwards compatibility."
    )
    with tempfile.TemporaryDirectory(prefix="swarm-live-goal-") as td:
        tmp = Path(td)
        home = tmp / "home"
        home.mkdir()
        solo_repo = tmp / "solo"
        swarm_repo = tmp / "swarm"
        setup_four_pkg_repo(solo_repo)
        setup_four_pkg_repo(swarm_repo)

        # Solo Codex
        solo_p, solo_dt = run(
            [
                codex_bin,
                "-a",
                "never",
                "exec",
                "--ignore-user-config",
                "--ignore-rules",
                "--sandbox",
                "workspace-write",
                "--ephemeral",
                "-c",
                'web_search="disabled"',
                "--json",
                goal_prompt + "\nRun python3 -m unittest discover -s tests when done.",
            ],
            cwd=solo_repo,
            timeout=240,
            check=False,
        )
        si, sc, so = parse_codex_jsonl_tokens(solo_p.stdout)
        (solo_repo / "_withheld_test.py").write_text(WITHHELD_OPEN_GOAL_TEST)
        solo_acc, _ = run(
            [sys.executable, "-m", "unittest", "_withheld_test.py"],
            cwd=solo_repo,
            check=False,
        )

        # Swarm Goal (--auto-route + --execute + explicit Codex runner)
        out_tasks = tmp / "goal_tasks"
        swarm_p, swarm_dt = run(
            [
                str(SWARM),
                "goal",
                goal_prompt,
                str(swarm_repo),
                "--auto-route",
                "--execute",
                "--jobs",
                "4",
                "--out-dir",
                str(out_tasks),
                "--test",
                "python3 -m unittest discover -s tests",
                "--",
                codex_bin,
                "-a",
                "never",
                "exec",
                "--ignore-user-config",
                "--ignore-rules",
                "--sandbox",
                "workspace-write",
                "--ephemeral",
                "-c",
                'web_search="disabled"',
                "--json",
                "-",
            ],
            env={"SWARM_HOME": str(home)},
            timeout=480,
            check=False,
        )
        swarm_acc_ok = False
        swarm_cost = None
        # Find run dir from output or home
        goal_runs = list(home.glob("**/run/summary.json")) + list((tmp / "goal_tasks").parent.glob("**/summary.json"))
        branch_name = None
        if goal_runs:
            run_dir = goal_runs[0].parent
            if (run_dir / "cost.json").is_file():
                swarm_cost = json.loads((run_dir / "cost.json").read_text())
        branches = [b.strip().lstrip("* ") for b in git(swarm_repo, ["branch"]).splitlines() if "goal" in b or "swarm" in b]
        if branches:
            branch_name = branches[0]
            wt = tmp / "verify_goal_wt"
            run(["git", "worktree", "add", "--quiet", str(wt), branch_name], cwd=swarm_repo)
            (wt / "_withheld_test.py").write_text(WITHHELD_OPEN_GOAL_TEST)
            acc_p, _ = run([sys.executable, "-m", "unittest", "_withheld_test.py"], cwd=wt, check=False)
            swarm_acc_ok = acc_p.returncode == 0
            run(["git", "worktree", "remove", "--force", str(wt)], cwd=swarm_repo)

        results["live_open_goal"] = {
            "solo": {
                "exit_code": solo_p.returncode,
                "wall_s": round(solo_dt, 2),
                "input_tokens": si,
                "cached_input_tokens": sc,
                "output_tokens": so,
                "withheld_acceptance_passed": solo_acc.returncode == 0,
            },
            "swarm": {
                "exit_code": swarm_p.returncode,
                "wall_s": round(swarm_dt, 2),
                "branch": branch_name,
                "cost_json": swarm_cost,
                "withheld_acceptance_passed": swarm_acc_ok,
                "stdout_tail": "\n".join(swarm_p.stdout.splitlines()[-12:]),
                "stderr_tail": "\n".join(swarm_p.stderr.splitlines()[-12:]),
            },
        }

    # Trial 2: Proof + Coordination + Token-to-USD + SandboxMode::Auto
    with tempfile.TemporaryDirectory(prefix="swarm-live-proof-") as td:
        tmp = Path(td)
        home = tmp / "home"
        home.mkdir()
        repo = tmp / "repo"
        repo.mkdir()
        init_git(repo)
        (repo / "calc.py").write_text("def clamp_pct(x: int) -> int:\n    return 0 if x < 0 else (100 if x > 100 else x)\n")
        (repo / "tests").mkdir()
        (repo / "tests" / "test_calc.py").write_text(
            "import unittest\nfrom calc import clamp_pct\nclass C(unittest.TestCase):\n"
            "    def test_bounds(self):\n        self.assertEqual(clamp_pct(-5), 0)\n        self.assertEqual(clamp_pct(150), 100)\n        self.assertEqual(clamp_pct(42), 42)\n"
        )
        git(repo, ["add", "."])
        git(repo, ["commit", "-q", "-m", "base calc"])

        t1 = tmp / "t1.md"
        t1.write_text(
            "---\nname: add-scale\n---\n"
            "Add `scale_pct(value: int, pct: int) -> int` in `calc.py` returning `(value * clamp_pct(pct)) // 100`, "
            "and add comprehensive unit tests in `tests/test_calc.py` covering 0, 50, 100, negative, and >100 cases so mutants are killed. "
            "After editing, call `sh .swarm/note \"added scale_pct\"`, test with `sh .swarm/test` if available, and run `sh .swarm/land`.\n"
        )
        run_dir = tmp / "run"
        p, dt = run(
            [
                str(SWARM),
                "run",
                str(repo),
                "feat-proof",
                str(run_dir),
                "python3 -m unittest discover -s tests",
                "--land",
                "--protect",
                "tests",
                "--protect-mode",
                "identity",
                "--mutation-gate",
                "enforce",
                "--mutation-min-kill",
                "50",
                "--repair",
                "--ssi=escalate",
                "--interaction-guard=enforce",
                "--notes",
                "--max-spawn",
                "2",
                "--hedge",
                "--max-cost-usd",
                "1.50",
                "--no-slots",
                "--no-broker",
                "--no-governor",
                str(t1),
                "--",
                codex_bin,
                "-a",
                "never",
                "exec",
                "--ignore-user-config",
                "--ignore-rules",
                "--sandbox",
                "workspace-write",
                "--ephemeral",
                "-c",
                'web_search="disabled"',
                "--json",
                "-",
            ],
            env={"SWARM_HOME": str(home)},
            timeout=240,
            check=False,
        )
        summary = json.loads((run_dir / "summary.json").read_text()) if (run_dir / "summary.json").is_file() else {}
        cost = json.loads((run_dir / "cost.json").read_text()) if (run_dir / "cost.json").is_file() else {}
        telemetry = run_dir / "test-service.json"
        service = json.loads(telemetry.read_text()) if telemetry.is_file() else {}
        results["live_proof_and_coord"] = {
            "exit_code": p.returncode,
            "wall_s": round(dt, 2),
            "landed": summary.get("landed"),
            "mutants_killed": summary.get("mutants_killed"),
            "mutants_survived": summary.get("mutants_survived"),
            "cost_json": cost,
            "test_service_sock_created": service.get("socket_present"),
            "test_service_requests": service.get("requests"),
            "test_service_observed": service.get("socket_present") is True
            and service.get("requests", 0) > 0,
        }

    # Trial 3: Live Codex Unattended Autopilot Backlog (--until-empty --on-failure skip --max-cost-usd 1.50)
    with tempfile.TemporaryDirectory(prefix="swarm-live-pilot-") as td:
        tmp = Path(td)
        home = tmp / "home"
        home.mkdir()
        repo = tmp / "repo"
        repo.mkdir()
        init_git(repo)
        (repo / ".gitignore").write_text("__pycache__/\n*.pyc\n*.pyo\n")
        (repo / "app.py").write_text("VERSION = '0.0.1'\n")
        (repo / "backlog").mkdir()
        (repo / "backlog" / "01-bump.md").write_text(
            "---\nname: bump-version\n---\nUpdate `VERSION` in `app.py` to `'0.1.0'` and keep `app.py` valid Python.\n"
        )
        (repo / "backlog" / "02-impossible.md").write_text(
            "---\nname: impossible\n---\nThis task intentionally verifies failure quarantine: do NOT run commands that edit files and exit non-zero (`exit 1`) without running `sh .swarm/land`.\n"
        )
        git(repo, ["add", "."])
        git(repo, ["commit", "-q", "-m", "seed live autopilot backlog"])

        policy = tmp / "policy.json"
        policy.write_text(
            json.dumps(
                {
                    "repository": str(repo),
                    "goal": "run-clarity",
                    "test": "python3 -B -m py_compile app.py",
                    "runner": [
                        codex_bin,
                        "-a",
                        "never",
                        "exec",
                        "--ignore-user-config",
                        "--ignore-rules",
                        "--sandbox",
                        "workspace-write",
                        "--ephemeral",
                        "-c",
                        'web_search="disabled"',
                        "--json",
                        "-",
                    ],
                    "tasks": [],
                    "discovery": [
                        {
                            "kind": "backlog_dir",
                            "path": "backlog",
                            "paths": ["app.py"],
                            "check": "python3 -B -c \"import app; assert app.VERSION == '0.1.0'\"",
                        }
                    ],
                }
            )
        )
        p, dt = run(
            [
                str(SWARM),
                "autopilot",
                str(repo),
                "--policy",
                str(policy),
                "--execute",
                "--auto-merge",
                "--until-empty",
                "--on-failure",
                "skip",
                "--repair",
                "--max-cost-usd",
                "1.50",
            ],
            env={"SWARM_HOME": str(home)},
            timeout=480,
            check=False,
        )
        q_file = repo / ".git" / "swarm-autopilot" / "quarantine.json"
        q_data = json.loads(q_file.read_text()) if q_file.is_file() else {}
        results["live_autopilot_backlog"] = {
            "exit_code": p.returncode,
            "wall_s": round(dt, 2),
            "main_app_py": (repo / "app.py").read_text(),
            "quarantined_count": len(q_data.get("items", [])),
            "stdout_tail": "\n".join(p.stdout.splitlines()[-10:]),
            "stderr_tail": "\n".join(p.stderr.splitlines()[-10:]),
        }

    return results


def main():
    global SWARM, OUT_DIR
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--swarm", type=Path, required=True, help="path to swarm 0.3.0")
    parser.add_argument("--out", type=Path, required=True, help="output directory outside bench/results")
    args = parser.parse_args()
    SWARM, OUT_DIR = args.swarm.resolve(), args.out.resolve()
    if OUT_DIR.is_relative_to((ROOT / "bench" / "results").resolve()):
        parser.error("--out must be outside the bench/results archive")
    if not SWARM.is_file():
        raise SystemExit(f"Release binary not found: {SWARM}")
    require_030(SWARM, "2026-12-17 validation using --shard-queue, --notes and --hedge")
    OUT_DIR.mkdir(parents=True, exist_ok=True)
    report = {"date": "2026-12-17", "deterministic": {}, "live_codex": {}}
    print("Running bench_lazy_cow_100...", flush=True)
    report["deterministic"]["lazy_cow_100"] = bench_lazy_cow_100()
    print("Running bench_monorepo_scale_16...", flush=True)
    report["deterministic"]["monorepo_scale_16"] = bench_monorepo_scale_16()
    print("Running bench_sabotage_all_cases...", flush=True)
    report["deterministic"]["sabotage_all_cases"] = bench_sabotage_all_cases()
    print("Running live Codex trials...", flush=True)
    report["live_codex"] = run_live_codex_trials()

    out_json = OUT_DIR / "results.json"
    out_json.write_text(json.dumps(report, indent=2) + "\n")
    print(f"Wrote {out_json}", flush=True)


if __name__ == "__main__":
    main()
