"""Unit tests for bench/model_matrix/vv.py and bench/model_matrix/report.py."""

from __future__ import annotations

import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent))

import report
import vv


class TestMutationProof(unittest.TestCase):
    def test_empty_diff_skips_cleanly(self) -> None:
        res = vv.run_mutation_proof(Path("/bin/echo"), Path("/tmp"), "abc", "abc", "pytest")
        self.assertFalse(res["ran"])
        self.assertEqual(res["skipped_reason"], "empty_diff")
        self.assertIsNone(res["kill_rate_pct"])
        self.assertIsNone(res["passed"])
        self.assertEqual(res["survivors"], [])

        res_no_head = vv.run_mutation_proof(Path("/bin/echo"), Path("/tmp"), "abc", "", "pytest")
        self.assertFalse(res_no_head["ran"])
        self.assertEqual(res_no_head["skipped_reason"], "empty_diff")

    def test_exit_1_with_nested_spec_survivors_in_verify_result(self) -> None:
        payload = {
            "base": "aaa",
            "head": "bbb",
            "test_passed": True,
            "test_elapsed_ms": 42,
            "test_output_tail": "",
            "mutation": {
                "base": "aaa",
                "head": "bbb",
                "total_generated": 4,
                "tested": 4,
                "killed": 2,
                "survived": 2,
                "timed_out": 0,
                "uncompiled": 0,
                "errors": 0,
                "kill_rate_pct": 50,
                "outcomes": [
                    {
                        "spec": {
                            "id": "m1",
                            "file": "src/clamp.py",
                            "line": 12,
                            "col": 8,
                            "kind": "boundary_flip",
                            "before": "<=",
                            "after": "<",
                            "original_line": "if x <= 0:",
                            "mutated_line": "if x < 0:",
                            "priority": 95,
                        },
                        "status": "survived",
                        "elapsed_ms": 15,
                        "killing_tests": [],
                        "detail": "",
                    },
                    {
                        "spec": {
                            "id": "m2",
                            "file": "src/clamp.py",
                            "line": 20,
                            "col": 4,
                            "kind": "arithmetic_flip",
                            "before": "+",
                            "after": "-",
                            "original_line": "return a + b",
                            "mutated_line": "return a - b",
                            "priority": 65,
                        },
                        "status": "killed",
                        "elapsed_ms": 10,
                        "killing_tests": ["test_add"],
                        "detail": "",
                    },
                    {
                        "file": "src/flat.py",
                        "line": 5,
                        "before": "==",
                        "after": "!=",
                        "status": "survived",
                    },
                ],
            },
            "passed": False,
        }
        seen_env: dict[str, str] = {}

        def fake_run(cmd, env=None, capture_output=True, text=True, timeout=None):
            seen_env.update(env or {})
            return subprocess.CompletedProcess(
                cmd, returncode=1, stdout=json.dumps(payload), stderr=""
            )

        with patch("vv.subprocess.run", side_effect=fake_run):
            res = vv.run_mutation_proof(
                Path("/usr/local/bin/swarm"),
                Path("/tmp/repo"),
                "aaa",
                "bbb",
                "python3 -m unittest",
                budget=8,
                min_kill=80,
                timeout_s=30,
                gate_wrapper=Path("/tmp/wrap.sh"),
            )

        self.assertTrue(res["ran"])
        self.assertEqual(res["returncode"], 1)
        self.assertEqual(res["kill_rate_pct"], 50)
        self.assertFalse(res["passed"])
        self.assertEqual(res["killed"], 2)
        self.assertEqual(res["survived"], 2)
        self.assertEqual(res["total_generated"], 4)
        self.assertEqual(
            res["survivors"],
            ["src/clamp.py:12: <= -> <", "src/flat.py:5: == -> !="],
        )
        self.assertIn("SWARM_HOME", seen_env)
        self.assertNotEqual(seen_env["SWARM_HOME"], str(Path.home() / ".swarm"))

    def test_baseline_failure_and_invalid_json_handled_cleanly(self) -> None:
        baseline_fail = {
            "base": "a",
            "head": "b",
            "test_passed": False,
            "test_elapsed_ms": 12,
            "test_output_tail": "AssertionError: failed",
            "mutation": None,
            "passed": False,
        }
        with patch(
            "vv.subprocess.run",
            return_value=subprocess.CompletedProcess(
                ["swarm"], 1, stdout=json.dumps(baseline_fail), stderr=""
            ),
        ):
            res = vv.run_mutation_proof(Path("swarm"), Path("repo"), "a", "b", "pytest")
        self.assertFalse(res["ran"])
        self.assertEqual(res["skipped_reason"], "baseline_tests_failed")
        self.assertFalse(res["passed"])

        with patch(
            "vv.subprocess.run",
            return_value=subprocess.CompletedProcess(
                ["swarm"], 2, stdout="not json", stderr="boom"
            ),
        ):
            res_bad = vv.run_mutation_proof(Path("swarm"), Path("repo"), "a", "b", "pytest")
        self.assertFalse(res_bad["ran"])
        self.assertEqual(res_bad["skipped_reason"], "invalid_json")
        self.assertIn("boom", res_bad["error"])

        empty_err = {"total_generated": 0, "errors": 1, "kill_rate_pct": 100, "outcomes": []}
        with patch(
            "vv.subprocess.run",
            return_value=subprocess.CompletedProcess(
                ["swarm"], 1, stdout=json.dumps(empty_err), stderr="git error"
            ),
        ):
            res_zero = vv.run_mutation_proof(Path("swarm"), Path("repo"), "a", "b", "pytest")
        self.assertFalse(res_zero["ran"])
        self.assertEqual(res_zero["skipped_reason"], "no_mutants_error")


class TestDifferentialCompare(unittest.TestCase):
    def test_compare_parses_divergences_on_exit_1(self) -> None:
        report_json = {
            "ref_a": "main",
            "ref_b": "cand",
            "probes_run": 3,
            "agreements": 2,
            "disagreements": [
                {
                    "input": "-1",
                    "ref_a_exit": 0,
                    "ref_b_exit": 0,
                    "ref_a_output": "0",
                    "ref_b_output": "-1",
                    "reason": "stdout divergence",
                }
            ],
        }
        seen_cmd: list[str] = []
        seen_home: list[str] = []

        def fake_run(cmd, env=None, capture_output=True, text=True, timeout=None):
            seen_cmd.extend(cmd)
            seen_home.append((env or {}).get("SWARM_HOME", ""))
            return subprocess.CompletedProcess(
                cmd, returncode=1, stdout=json.dumps(report_json), stderr=""
            )

        with patch("vv.subprocess.run", side_effect=fake_run):
            res = vv.run_differential_compare(
                Path("swarm"),
                Path("/tmp/repo"),
                "main",
                "cand",
                "python3 probe.py",
                ["0", "-1", "5"],
            )

        self.assertTrue(res["ran"])
        self.assertTrue(res["diverged"])
        self.assertEqual(res["probes_run"], 3)
        self.assertEqual(res["agreements"], 2)
        self.assertEqual(len(res["disagreements"]), 1)
        self.assertIn("--compare", seen_cmd)
        self.assertEqual(seen_cmd.count("--input"), 3)
        self.assertTrue(seen_home[0])


class TestAutonomyDisagreements(unittest.TestCase):
    def test_disagreement_aggregation_and_git_archive_export(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            # Row 1 has pre-exported grade/ dir; Row 2 exercises git archive export fallback.
            r1_root = tmp_path / "r1"
            (r1_root / "grade").mkdir(parents=True)
            (r1_root / "grade" / "val.txt").write_text("good\n")

            r2_root = tmp_path / "r2"
            repo2 = r2_root / "repo"
            repo2.mkdir(parents=True)
            git_env = vv._sanitized_git_env()
            subprocess.run(["git", "-C", str(repo2), "init", "-q", "-b", "main"], env=git_env, check=True)
            subprocess.run(["git", "-C", str(repo2), "config", "user.name", "T"], env=git_env, check=True)
            subprocess.run(["git", "-C", str(repo2), "config", "user.email", "t@t"], env=git_env, check=True)
            (repo2 / "val.txt").write_text("bad\n")
            subprocess.run(["git", "-C", str(repo2), "add", "."], env=git_env, check=True)
            subprocess.run(["git", "-C", str(repo2), "commit", "-q", "-m", "init"], env=git_env, check=True)
            tip2 = subprocess.run(
                ["git", "-C", str(repo2), "rev-parse", "HEAD"],
                env=git_env,
                capture_output=True,
                text=True,
                check=True,
            ).stdout.strip()

            r3_root = tmp_path / "r3"
            (r3_root / "grade").mkdir(parents=True)
            (r3_root / "grade" / "val.txt").write_text("good\n")

            rows = [
                {
                    "cell_id": "codex-gpt-6-luna-high",
                    "pair": "M1",
                    "rep": 1,
                    "arm": "one",
                    "scope": True,
                    "checks": {"example": True, "hidden": True},
                    "correct": True,
                    "root": str(r1_root),
                },
                {
                    "cell_id": "codex-gpt-6-luna-medium",
                    "pair": "M1",
                    "rep": 1,
                    "arm": "one",
                    "scope": True,
                    "checks": {"example": True, "hidden": False},
                    "correct": False,
                    "root": str(r2_root),
                    "tip": tip2,
                },
                {
                    "cell_id": "codex-gpt-6.2-sol-high",
                    "pair": "M1",
                    "rep": 1,
                    "arm": "one",
                    "scope": True,
                    "checks": {"example": True, "hidden": True},
                    "correct": True,
                    "root": str(r3_root),
                },
                {
                    "cell_id": "codex-gpt-6-luna-medium",
                    "pair": "M1",
                    "rep": 2,
                    "arm": "one",
                    "scope": True,
                    "checks": {"example": False},
                    "correct": False,
                    "root": str(r2_root),
                },
            ]
            goals = {"M1": SimpleNamespace(probes="echo dummy")}

            def fake_run_probes(goal, tree, scratch):
                v = (Path(tree) / "val.txt").read_text().strip()
                return {0: ("normal", "ok"), 1: ("negative", "0" if v == "good" else "-5")}

            _, real_compare = vv._import_disagree()
            with patch("vv._import_disagree", return_value=(fake_run_probes, real_compare)):
                res = vv.run_autonomy_disagreements(tmp_path, rows, goals)

            self.assertEqual(
                res["table"],
                {
                    "disagreed_failed": 1,
                    "disagreed_passed": 0,
                    "agreed_failed": 0,
                    "agreed_passed": 2,
                },
            )
            self.assertEqual(res["by_cell"]["codex-gpt-6-luna-medium"]["odd_probes"], 1)
            self.assertEqual(res["by_cell"]["codex-gpt-6-luna-high"]["odd_probes"], 0)
            self.assertEqual(res["goals"]["M1"]["candidates"], 3)
            self.assertEqual(len(res["goals"]["M1"]["split_probes"]), 1)
            self.assertEqual(res["goals"]["M1"]["split_probes"][0]["label"], "negative")


class TestAuditRow(unittest.TestCase):
    def test_autonomy_audit_row(self) -> None:
        base = {
            "correct": True,
            "claimed": True,
            "rescued": False,
            "seconds": 12.5,
            "limit_s": 360,
            "units": 1000,
            "limit_units": 2_500_000,
            "mutation": {"kill_rate_pct": 100, "passed": True, "survived": 0},
        }
        res = vv.audit_row(base, suite="autonomy")
        self.assertNotIn("passed", base)
        self.assertTrue(res["raw_correct"])
        self.assertTrue(res["passed"])
        self.assertFalse(res["false_claim"])
        self.assertEqual(res["mutation_kill_pct"], 100)
        self.assertTrue(res["mutation_passed"])
        self.assertEqual(res["mutation_survived"], 0)

        false_claim_row = vv.audit_row(
            {"correct": False, "claimed": True, "rescued": False, "seconds": 10, "units": 500},
            suite="autonomy",
        )
        self.assertFalse(false_claim_row["raw_correct"])
        self.assertFalse(false_claim_row["passed"])
        self.assertTrue(false_claim_row["false_claim"])

        over_budget = vv.audit_row(
            {"correct": True, "claimed": True, "rescued": False, "seconds": 10, "units": 3_000_000},
            suite="autonomy",
        )
        self.assertTrue(over_budget["raw_correct"])
        self.assertFalse(over_budget["passed"])

    def test_scale_audit_row(self) -> None:
        ok = vv.audit_row(
            {
                "suite_passes": True,
                "correct_count": 12,
                "correct_total": 12,
                "summary": {"landed": 12, "tasks": 12},
                "exit": 0,
                "units": 50000,
                "mutation": {"kill_rate_pct": 85, "passed": True, "survived": 1},
            },
            suite="scale",
        )
        self.assertTrue(ok["raw_correct"])
        self.assertTrue(ok["claimed"])
        self.assertTrue(ok["passed"])
        self.assertFalse(ok["false_claim"])
        self.assertEqual(ok["mutation_kill_pct"], 85)
        self.assertEqual(ok["mutation_survived"], 1)

        fc = vv.audit_row(
            {
                "suite_passes": False,
                "correct_count": 10,
                "correct_total": 12,
                "summary": {"landed": 12, "tasks": 12},
                "exit": 0,
                "units": 50000,
            },
            suite="scale",
        )
        self.assertFalse(fc["raw_correct"])
        self.assertTrue(fc["claimed"])
        self.assertFalse(fc["passed"])
        self.assertTrue(fc["false_claim"])

        empty_summary = vv.audit_row(
            {
                "suite_passes": True,
                "correct_count": 12,
                "correct_total": 12,
                "summary": {},
                "exit": 0,
                "units": 50000,
            },
            suite="scale",
        )
        self.assertFalse(empty_summary["claimed"])
        self.assertFalse(empty_summary["passed"])


class TestParetoPairwiseAndReport(unittest.TestCase):
    def test_pareto_frontier_dominance_and_none_units(self) -> None:
        stats = [
            {"cell_id": "fast-cheap-good", "solve_rate": 1.0, "median_units": 1000, "median_seconds": 5.0},
            {"cell_id": "dominated", "solve_rate": 0.5, "median_units": 2000, "median_seconds": 10.0},
            {"cell_id": "slower-but-cheaper", "solve_rate": 1.0, "median_units": 500, "median_seconds": 9.0},
            {"cell_id": "unmetered", "solve_rate": 1.0, "median_units": None, "median_seconds": 1.0},
        ]
        frontier = report.pareto_frontier(stats)
        self.assertIn("fast-cheap-good", frontier)
        self.assertIn("slower-but-cheaper", frontier)
        self.assertNotIn("dominated", frontier)
        self.assertIn("unmetered", frontier)

    def test_pairwise_comparisons(self) -> None:
        rows = [
            # Block 1: both pass, a faster & fewer units
            {"suite": "autonomy", "pair": "M1", "rep": 1, "arm": "one", "cell_id": "a", "passed": True, "seconds": 10.0, "units": 1000},
            {"suite": "autonomy", "pair": "M1", "rep": 1, "arm": "one", "cell_id": "b", "passed": True, "seconds": 20.0, "units": 2000},
            # Block 2: a wins
            {"suite": "autonomy", "pair": "M2", "rep": 1, "arm": "one", "cell_id": "a", "passed": True, "seconds": 15.0, "units": 1500},
            {"suite": "autonomy", "pair": "M2", "rep": 1, "arm": "one", "cell_id": "b", "passed": False, "seconds": 15.0, "units": 1500},
            # Block 3: a wins
            {"suite": "autonomy", "pair": "M1", "rep": 2, "arm": "one", "cell_id": "a", "passed": True, "seconds": 12.0, "units": 1200},
            {"suite": "autonomy", "pair": "M1", "rep": 2, "arm": "one", "cell_id": "b", "passed": False, "seconds": 12.0, "units": 1200},
        ]
        comps = report.pairwise_comparisons(rows, [("a", "b")])
        self.assertEqual(len(comps), 1)
        c = comps[0]
        self.assertEqual(c["blocks"], 3)
        self.assertEqual(c["a_only"], 2)
        self.assertEqual(c["b_only"], 0)
        self.assertEqual(c["ties"], 1)
        self.assertEqual(c["both_passed"], 1)
        self.assertAlmostEqual(c["p_value"], report.sign_test(2, 0))
        self.assertAlmostEqual(c["time_ratio"], 0.5)
        self.assertAlmostEqual(c["units_ratio"], 0.5)

    def test_render_report_all_sections(self) -> None:
        cells = [
            "codex-gpt-6-luna-medium",
            "codex-gpt-6-luna-high",
            "codex-gpt-6-luna-xhigh",
            "auto-default",
        ]
        raw_rows = [
            {
                "suite": "autonomy",
                "pair": "M1",
                "rep": 1,
                "arm": "one",
                "cell_id": "codex-gpt-6-luna-medium",
                "provider": "codex",
                "family": "gpt-6-luna",
                "effort": "medium",
                "correct": False,
                "claimed": True,
                "rescued": False,
                "seconds": 4.0,
                "limit_s": 360,
                "units": 200_000,
                "limit_units": 2_500_000,
                "calls": 1,
                "mutation": {
                    "kill_rate_pct": 50,
                    "passed": False,
                    "survived": 1,
                    "survivors": ["clamp.py:10: <= -> <"],
                },
            },
            {
                "suite": "autonomy",
                "pair": "M1",
                "rep": 1,
                "arm": "one",
                "cell_id": "codex-gpt-6-luna-high",
                "provider": "codex",
                "family": "gpt-6-luna",
                "effort": "high",
                "correct": True,
                "claimed": True,
                "rescued": False,
                "seconds": 6.0,
                "limit_s": 360,
                "units": 500_000,
                "limit_units": 2_500_000,
                "calls": 1,
                "mutation": {"kill_rate_pct": 100, "passed": True, "survived": 0, "survivors": []},
            },
            {
                "suite": "autonomy",
                "pair": "M1",
                "rep": 1,
                "arm": "one",
                "cell_id": "codex-gpt-6-luna-xhigh",
                "provider": "codex",
                "family": "gpt-6-luna",
                "effort": "xhigh",
                "correct": True,
                "claimed": True,
                "rescued": False,
                "seconds": 9.0,
                "limit_s": 360,
                "units": 1_000_000,
                "limit_units": 2_500_000,
                "calls": 1,
                "mutation": {"kill_rate_pct": 100, "passed": True, "survived": 0, "survivors": []},
            },
            {
                "suite": "autonomy",
                "pair": "M1",
                "rep": 1,
                "arm": "one",
                "cell_id": "auto-default",
                "provider": "auto",
                "family": "auto",
                "effort": "auto",
                "is_auto": True,
                "correct": True,
                "claimed": True,
                "rescued": False,
                "seconds": 5.5,
                "limit_s": 360,
                "units": 450_000,
                "limit_units": 2_500_000,
                "calls": 2,
                "usage": [
                    {"model": "gpt-6-luna", "effort": "medium", "selection_reason": "effort tier medium", "role": "worker"},
                    {"model": "gpt-6.2-sol", "effort": "high", "selection_reason": "retry escalation (from medium)", "role": "repair"},
                ],
                "mutation": {"kill_rate_pct": 100, "passed": True, "survived": 0, "survivors": []},
            },
        ]
        audited = [vv.audit_row(r, suite="autonomy") for r in raw_rows]
        disagreement = {
            "table": {
                "disagreed_failed": 1,
                "disagreed_passed": 0,
                "agreed_failed": 0,
                "agreed_passed": 3,
            },
            "by_cell": {
                "codex-gpt-6-luna-medium": {"candidates": 1, "disagreed_candidates": 1, "odd_probes": 2}
            },
            "goals": {
                "M1": {
                    "candidates": 4,
                    "split_probes": [
                        {
                            "index": 1,
                            "label": "negative_input",
                            "answers": {
                                "0": ["codex-gpt-6-luna-high#r1#one", "auto-default#r1#one"],
                                "-5": ["codex-gpt-6-luna-medium#r1#one"],
                            },
                        }
                    ],
                    "odd": {"codex-gpt-6-luna-medium#r1#one": 2},
                }
            },
        }
        plan = {
            "seed": 20261215,
            "reps": 1,
            "dry_run": True,
            "limit_units": 2_500_000,
            "hashes": {"swarm": "deadbeef" * 8},
        }

        md, summary = report.render_report(
            audited,
            cells=cells,
            suite="autonomy",
            disagreement=disagreement,
            plan=plan,
        )

        for heading in (
            "## 1. V&V Model × Effort Scorecard",
            "## 2. Within-Family Effort Ladder",
            "## 3. Auto-Selector vs Fixed Baselines",
            "## 4. Spend-Matched Solve Table",
            "## 5. Cross-Model Differential Probing",
            "## 6. Mutation Proof Survivors",
            "## 7. Provenance & Limits",
        ):
            self.assertIn(heading, md)

        self.assertIn("★", md)
        self.assertIn("clamp.py:10: <= -> <", md)
        self.assertIn("gpt-6.2-sol@high", md)
        self.assertIn("retry escalation (from medium)", md)
        self.assertIn("deadbeef", md)
        self.assertIn("auto-default", summary["pareto_frontier"])
        self.assertNotIn("codex-gpt-6-luna-xhigh", summary["pareto_frontier"])
        self.assertEqual(len(summary["effort_ladder"]), 3)
        self.assertEqual(len(summary["auto_vs_fixed"]), 3)
        self.assertEqual(len(summary["mutation_survivors"]), 1)


if __name__ == "__main__":
    unittest.main()
