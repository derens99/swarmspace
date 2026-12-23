"""Unit tests for pricing.py, failure taxonomy/diff_stats in vv.py,
hard_goals.py, report.py (CI/p90/oracle-gap), and dashboard.py.
"""

from __future__ import annotations

import json
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import unittest

HERE = Path(__file__).resolve().parent
BENCH_ROOT = HERE.parent
for _path in (BENCH_ROOT / "autonomy", HERE):
    _s = str(_path)
    if _s in sys.path:
        sys.path.remove(_s)
    sys.path.insert(0, _s)

import dashboard
import hard_goals
import pricing
import report
import run as mm_run
import vv


class PricingTests(unittest.TestCase):
    def test_default_and_override_pricing(self) -> None:
        table = pricing.load_pricing()
        self.assertIn("gpt-6-luna", table)
        self.assertIn("gpt-6.2-sol", table)
        self.assertIn("gpt-6.1-terra", table)
        self.assertIn("gpt-6.1-tera", table)
        self.assertEqual(table["gpt-6.1-terra"], table["gpt-6.1-tera"])

        with tempfile.TemporaryDirectory(dir=tempfile.gettempdir()) as tmp:
            pfile = Path(tmp) / "pricing.json"
            pfile.write_text(
                json.dumps(
                    {
                        "gpt-6-luna": {"input_per_m": 0.2, "cached_per_m": 0.02, "output_per_m": 1.0},
                        "custom-model": {"input_per_m": 2.0, "cached_per_m": 0.5, "output_per_m": 8.0},
                    }
                )
            )
            merged = pricing.load_pricing(pfile)
            self.assertEqual(merged["gpt-6-luna"]["input_per_m"], 0.2)
            self.assertIn("custom-model", merged)
            self.assertIsNotNone(pricing.lookup_rate("custom-model-v2", merged))

            bad = Path(tmp) / "bad.json"
            bad.write_text(json.dumps({"gpt-6-luna": {"input_per_m": -1, "cached_per_m": 0, "output_per_m": 1}}))
            with self.assertRaises(ValueError):
                pricing.load_pricing(bad)

    def test_mixed_model_auto_row_cost(self) -> None:
        row = {
            "cell_id": "auto-default",
            "family": "auto",
            "usage": [
                {"model": "gpt-6-luna", "input": 1000, "cached": 200, "output": 100},
                {"model": "gpt-6.2-sol", "input": 1000, "cached": 200, "output": 100},
            ],
        }
        # luna: (800*0.1 + 200*0.01 + 100*0.5)/1e6 = 0.000132
        # sol:  (800*1.25 + 200*0.125 + 100*10.0)/1e6 = 0.002025
        cost = pricing.estimate_row_cost_usd(row, pricing.DEFAULT_PRICING)
        self.assertAlmostEqual(cost, 0.002157, places=6)

    def test_terra_and_legacy_tera_pricing(self) -> None:
        # (800*0.50 + 200*0.05 + 100*3.00)/1e6 = 0.00071
        terra_row = {
            "family": "gpt-6.1-terra",
            "usage": [{"model": "gpt-6.1-terra", "input": 1000, "cached": 200, "output": 100}],
        }
        legacy_row = {
            "family": "gpt-6.1-tera",
            "usage": [{"model": "gpt-6.1-tera", "input": 1000, "cached": 200, "output": 100}],
        }
        self.assertEqual(
            pricing.lookup_rate("gpt-6.1-terra"),
            pricing.lookup_rate("gpt-6.1-tera"),
        )
        self.assertAlmostEqual(pricing.estimate_row_cost_usd(terra_row), 0.00071, places=6)
        self.assertAlmostEqual(pricing.estimate_row_cost_usd(legacy_row), 0.00071, places=6)


class TaxonomyAndDiffTests(unittest.TestCase):
    def test_classify_failure_classes(self) -> None:
        self.assertEqual(vv.classify_failure({"passed": True}, suite="autonomy"), "passed")
        self.assertEqual(vv.classify_failure({"passed": False, "false_claim": True}, suite="autonomy"), "false_claim")
        self.assertEqual(vv.classify_failure({"passed": False, "scope": False}, suite="autonomy"), "scope_drift")
        self.assertEqual(
            vv.classify_failure({"passed": False, "scope": True, "seconds": 400, "limit_s": 360, "units": 100}, suite="autonomy"),
            "timeout_or_budget",
        )
        self.assertEqual(
            vv.classify_failure({"passed": False, "scope": True, "seconds": 10, "limit_s": 360, "units": None}, suite="autonomy"),
            "unmetered_or_crash",
        )
        self.assertEqual(
            vv.classify_failure(
                {"passed": False, "scope": True, "seconds": 10, "units": 100, "checks": {"gate": False, "example": False, "hidden": False}},
                suite="autonomy",
            ),
            "gate_regression",
        )
        self.assertEqual(
            vv.classify_failure(
                {"passed": False, "scope": True, "seconds": 10, "units": 100, "checks": {"gate": True, "example": False, "hidden": False}},
                suite="autonomy",
            ),
            "example_failed",
        )
        self.assertEqual(
            vv.classify_failure(
                {"passed": False, "scope": True, "seconds": 10, "units": 100, "checks": {"gate": True, "example": True, "hidden": False}},
                suite="autonomy",
            ),
            "missed_hidden_edge",
        )
        self.assertEqual(
            vv.classify_failure({"passed": False, "units": 100, "suite_passes": True, "correct_count": 12, "correct_total": 14}, suite="scale"),
            "missed_hidden_edge",
        )

    def test_diff_stats_and_audit_row_fields(self) -> None:
        with tempfile.TemporaryDirectory(dir=tempfile.gettempdir()) as tmp:
            repo = Path(tmp) / "r"
            repo.mkdir()
            mm_run.git(repo, "init", "-q", "-b", "main")
            (repo / "a.py").write_text("x = 1\n")
            mm_run.git(repo, "add", "a.py")
            mm_run.git(repo, "commit", "-q", "-m", "base")
            base = mm_run.git(repo, "rev-parse", "HEAD").decode().strip()
            (repo / "a.py").write_text("x = 1\ny = 2\nz = 3\n")
            mm_run.git(repo, "add", "a.py")
            mm_run.git(repo, "commit", "-q", "-m", "head")
            head = mm_run.git(repo, "rev-parse", "HEAD").decode().strip()

            ds = vv.diff_stats(repo, base, head)
            self.assertEqual(ds, {"files_changed": 1, "lines_added": 2, "lines_removed": 0})

        audited = vv.audit_row(
            {
                "cell_id": "codex-gpt-6-luna-high",
                "family": "gpt-6-luna",
                "effort": "high",
                "correct": True,
                "claimed": True,
                "rescued": False,
                "seconds": 12.0,
                "limit_s": 360,
                "units": 25000,
                "limit_units": 2500000,
                "usage": [{"model": "gpt-6-luna", "input": 1000, "cached": 200, "output": 100}],
                "actions": ["review_branch"],
            },
            suite="autonomy",
        )
        self.assertEqual(audited["failure_class"], "passed")
        self.assertTrue(audited["first_pass"])
        self.assertFalse(audited["repair_recovered"])
        self.assertGreater(audited["cost_usd"], 0.0)


class HardGoalsTests(unittest.TestCase):
    def test_python_hard_goals_gate_passes_example_fails_at_base(self) -> None:
        with tempfile.TemporaryDirectory(dir=tempfile.gettempdir()) as tmp:
            root = Path(tmp)
            for key in ("H3", "H4"):
                repo, _ = mm_run.fixture(root, key)
                goal = hard_goals.HARD_GOALS[key]
                gate = subprocess.run(["sh", "-c", goal.checks["gate"]], cwd=repo, capture_output=True)
                self.assertEqual(gate.returncode, 0, msg=f"{key} base gate failed: {gate.stderr.decode()}")
                ex = subprocess.run(["sh", "-c", goal.checks["example"]], cwd=repo, capture_output=True)
                self.assertNotEqual(ex.returncode, 0, msg=f"{key} example unexpectedly passed at base")

    def test_discovery_goal_hides_exact_filenames(self) -> None:
        prompt = hard_goals.HARD_GOALS["H1"].goal()
        self.assertNotIn("dag.rs", prompt)
        self.assertNotIn("run_results.rs", prompt)
        self.assertIn("crates/swarm-queue/src", prompt)


class ReportStatsAndDashboardTests(unittest.TestCase):
    def test_wilson_ci_percentile_and_oracle_gap(self) -> None:
        lo, hi = report.wilson_ci(4, 4)
        self.assertGreater(lo, 0.45)
        self.assertAlmostEqual(hi, 1.0, places=4)
        self.assertAlmostEqual(report.percentile([10.0, 20.0, 30.0, 40.0], 0.90), 37.0, places=4)

        rows = [
            {"suite": "autonomy", "pair": "H1", "rep": 1, "arm": "one", "cell_id": "codex-gpt-6-luna-low", "family": "gpt-6-luna", "effort": "low", "passed": True, "cost_usd": 0.001, "units": 1000, "seconds": 10.0, "calls": 1},
            {"suite": "autonomy", "pair": "H1", "rep": 1, "arm": "one", "cell_id": "codex-gpt-6-luna-high", "family": "gpt-6-luna", "effort": "high", "passed": True, "cost_usd": 0.005, "units": 5000, "seconds": 20.0, "calls": 1},
            {"suite": "autonomy", "pair": "H1", "rep": 1, "arm": "one", "cell_id": "auto-default", "family": "auto", "effort": "auto", "is_auto": True, "passed": True, "cost_usd": 0.001, "units": 1000, "seconds": 11.0, "calls": 1},
            {"suite": "autonomy", "pair": "H2", "rep": 1, "arm": "one", "cell_id": "codex-gpt-6-luna-low", "family": "gpt-6-luna", "effort": "low", "passed": False, "cost_usd": 0.001, "units": 1000, "seconds": 10.0, "calls": 1},
            {"suite": "autonomy", "pair": "H2", "rep": 1, "arm": "one", "cell_id": "codex-gpt-6-luna-high", "family": "gpt-6-luna", "effort": "high", "passed": True, "cost_usd": 0.005, "units": 5000, "seconds": 22.0, "calls": 1},
            {"suite": "autonomy", "pair": "H2", "rep": 1, "arm": "one", "cell_id": "auto-default", "family": "auto", "effort": "auto", "is_auto": True, "passed": True, "cost_usd": 0.003, "units": 3000, "seconds": 15.0, "calls": 2},
        ]
        cells = ["codex-gpt-6-luna-low", "codex-gpt-6-luna-high", "auto-default"]
        md, summary = report.render_report(rows, cells=cells, suite="autonomy")
        self.assertIn("## 8. Oracle-Gap & Routing Regret", md)
        self.assertIn("## 9. Failure Taxonomy & Diff Hygiene", md)
        self.assertIn("## 10. Per-Goal × Cell Matrix", md)

        og = summary["oracle_gap"]
        self.assertEqual(og["oracle_solvable"], 2)
        self.assertEqual(og["always_best_fixed"], "codex-gpt-6-luna-high")
        auto_og = next(c for c in og["cells"] if c["cell_id"] == "auto-default")
        self.assertEqual(auto_og["solved_of_oracle"], 2)
        self.assertEqual(auto_og["oracle_retention_pct"], 100.0)
        self.assertGreater(auto_og["savings_vs_best_pct"], 0.0)

        with tempfile.TemporaryDirectory(dir=tempfile.gettempdir()) as tmp:
            html_path = dashboard.write_dashboard(Path(tmp), summary, rows)
            html_text = html_path.read_text(encoding="utf-8")
            self.assertIn("<svg", html_text)
            self.assertIn("bench-data", html_text)
            self.assertIn("Oracle-Gap", html_text)
            self.assertNotRegex(html_text, re.compile(r"<(?:script|link)[^>]+https?://", re.I))


if __name__ == "__main__":
    unittest.main()
