"""Offline regressions for the coupled Python / JavaScript benchmark."""

import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
import run
import polyglot
import preflight
import scripted_matrix
import specs
import vv


MODELS = ["codex:gpt-6-luna@high", "codex:gpt-6.2-sol@high", "codex:gpt-6.1-tera@high"]


class PolyglotTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.enterContext(patch.dict(os.environ, SWARM_HOME=str(self.root / "home")))
        self.cells = specs.resolve_cells(MODELS)

    def args(self, *flags):
        return run.build_parser().parse_args([
            "autonomy", str(self.root), "--goal-pack", "polyglot",
            "--models", *MODELS, "--reps", "3", "--swarm", sys.executable, *flags,
        ])

    def test_explicit_mode_and_balanced_schedule(self):
        for flags in [(), ("--live", "--dry-run")]:
            with self.assertRaisesRegex(ValueError, "--live"):
                run._validate_autonomy_args(self.args(*flags))
        with patch("preflight.find_codex_cli") as find:
            _, cells, _, arms, goals, *_ = run._validate_autonomy_args(self.args("--dry-run"))
            find.assert_not_called()
        self.assertEqual(goals, run._select_autonomy_goal_pool("polyglot", dry_run=False))
        self.assertEqual(run.goal_problems(goals), [])
        ids = [cell.cell_id for cell in cells]
        order = run.schedule_blocks(list(goals), 3, 42, arms, ids)
        self.assertEqual(len(order), 9)
        for position in range(3):
            self.assertCountEqual([r[-1] for r in order[position::3]], ids)

    def test_fail_closed_before_trials(self):
        self.assertFalse(preflight._extract_probe_detail("", "", 0)[0])
        with patch("run.fixture", return_value=(self.root, "base")), \
             patch("run.run_check", return_value=1) as gate, \
             patch("preflight.probe_codex_cell") as probe:
            def check(dry):
                run.check_polyglot_availability(self.root, self.cells, "codex", None, dry_run=dry)

            with self.assertRaisesRegex(ValueError, "Node.js"):
                check(False)
            gate.return_value = 0
            check(True)
            probe.assert_not_called()
            probe.side_effect = [
                {"cell_id": c.cell_id, "ok": i != 1, "detail": "refused" if i == 1 else "OK"}
                for i, c in enumerate(self.cells)
            ]
            with self.assertRaisesRegex(ValueError, "refused"):
                check(False)
            self.assertEqual([call.args[1] for call in probe.call_args_list], self.cells)
            record = json.loads((self.root / "availability.json").read_text())
            self.assertEqual(len(record["probes"]), 3)

    def test_private_worker_meters_survive_tmp_cleanup(self):
        from worker_calls import calls_path
        tmp = self.root / "home/goals/goal-123-45/run/agent-1/tmp"
        tmp.mkdir(parents=True)
        with patch.dict(os.environ, TMPDIR=str(tmp)):
            calls = calls_path(self.root, {"pair": "P1"}, "worker")
        call = calls / "1-2"
        call.mkdir(parents=True)
        meter = call / "meter.json"
        record = scripted_matrix.measure(scripted_matrix.synthetic_turn(
            "gpt-6-luna", "high", role="worker"))
        record.update(role="worker", files=["normalize.py", "balances.js"])
        meter.write_text(json.dumps(record))
        tmp.rmdir()
        usage = run.trial_usage(self.root)
        self.assertEqual(usage["calls"], 1)
        self.assertEqual(usage["units"], record["units"])
        meter.rename(self.root / "original")
        meter.symlink_to(self.root / "original")
        self.assertFalse(run.trial_usage(self.root)["known"])

    def test_private_worker_meters_reject_host_temp(self):
        from worker_calls import calls_path
        with patch.dict(os.environ, TMPDIR=str(self.root)):
            with self.assertRaises(ValueError):
                calls_path(self.root, {"pair": "P1"}, "worker")

    def test_insufficient_probes_are_visible(self):
        result = vv.run_autonomy_disagreements(self.root, [], {"P1": polyglot.GOAL})
        self.assertEqual(result["goals"]["P1"]["status"], "insufficient_candidates")

    def test_scripted_claim_is_separate_from_hidden_grade(self):
        checks = {"gate": True, "example": True, "hidden": False}
        with patch("run.checkout"), patch("run.run_swarm_goal", return_value=(True, False, [])), \
             patch("run.freeze_trial", return_value=("tip", True, list(polyglot.BASE))), \
             patch("run.grade_trial", return_value=checks), patch("vv.diff_stats", return_value={}):
            row = run.run_autonomy_trial(
                self.root, self.cells[0], "P1", 1, "one", polyglot.GOAL,
                source=self.root, base="base", binary=self.root, runner=self.root,
                wrapper=self.root, codex_cli=None, auto_policy={}, recommended_tier="high",
                dry_run=True, rehearse=None, mutation_budget=0, mutation_min_kill=80,
                skip_mutation=True,
            )
        self.assertTrue(row["false_claim"])
        self.assertFalse(row["passed"])
        self.assertTrue(row["synthetic_usage"])
        self.assertEqual(row["requested_spec"], MODELS[0])
        self.assertIsNone(row["served_model"])
        self.assertIsNone(row["served_effort"])

    @unittest.skipUnless(shutil.which("node"), "P1 execution requires Node.js on PATH")
    def test_pipeline_and_public_passing_mutants(self):
        goal = polyglot.GOAL

        def install(files):
            for name, content in files.items():
                (self.root / name).write_text(content)

        def check(kind, ok=True):
            result = subprocess.run(["sh", "-c", goal.checks[kind]], cwd=self.root,
                                    capture_output=True, text=True, timeout=30)
            self.assertEqual(result.returncode == 0, ok, result.stderr)
            if not ok:
                self.assertIn("expected", result.stderr)

        install(polyglot.BASE)
        check("gate")
        check("example", False)
        for group in goal.groups:
            files = scripted_matrix.dry_files_for_attempt(
                "P1", "gpt-6-luna", "high", first=True, files=list(group))
            self.assertEqual(set(files), set(group))
            install(files)
        for kind in goal.checks:
            check(kind)
        probes = subprocess.check_output(["sh", "-c", goal.probes, "probe", "1"],
                                         cwd=self.root, text=True, timeout=30)
        self.assertEqual([line.split("\t")[0] for line in probes.splitlines()], ["1", "2", "#"])
        self.assertTrue(probes.endswith("#\t3\n"))

        # Independently break duplicate handling and recovery after a trough.
        for mutant in [
            {"normalize.py": polyglot.SOLUTION["normalize.py"].replace(
                "latest.pop(event_id, None)", "pass")},
            {"balances.js": polyglot.SOLUTION["balances.js"].replace(
                "Math.min(low, next)", "Math.min(0, next)")},
        ]:
            install(polyglot.SOLUTION | mutant)
            check("gate")
            check("example")
            check("hidden", False)
