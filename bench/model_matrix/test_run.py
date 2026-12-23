"""Unit tests for bench/model_matrix/run.py and bench/model_matrix/scripted_matrix.py."""

from __future__ import annotations

from collections import Counter
import importlib.util
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import types
import unittest
from unittest import mock

HERE = Path(__file__).resolve().parent
BENCH_ROOT = HERE.parent
for _path in (BENCH_ROOT / "autonomy", HERE):
    _s = str(_path)
    if _s in sys.path:
        sys.path.remove(_s)
    sys.path.insert(0, _s)

from goals import problems as goal_problems
from meter import measure as measure_events
import run as mm_run
import scripted_matrix


HAS_SIBLINGS = all(
    importlib.util.find_spec(mod) is not None
    for mod in ("specs", "preflight", "vv", "report")
)


class ScheduleTests(unittest.TestCase):
    def test_balanced_blocks_and_positions(self):
        cells = ["c1", "c2", "c3", "c4"]
        order = mm_run.schedule_blocks(["M1", "M2"], reps=2, seed=42, arms=("solo", "one"), cell_ids=cells)
        # 2 goals * 2 reps * 2 arms = 8 blocks, 4 cells each = 32 trials.
        self.assertEqual(len(order), 32)
        by_block: dict[tuple[str, int, str], list[str]] = {}
        for key, rep, arm, cid in order:
            by_block.setdefault((key, rep, arm), []).append(cid)
        self.assertEqual(len(by_block), 8)
        for cids in by_block.values():
            self.assertEqual(sorted(cids), sorted(cells))
        # First 4 blocks form one complete Latin square deck: every cell in every position once.
        block_list = list(by_block.values())[:4]
        for pos in range(4):
            self.assertEqual(Counter(b[pos] for b in block_list), {c: 1 for c in cells})

    def test_schedule_determinism_and_validation(self):
        a = mm_run.schedule_blocks(["M1"], 1, 7, ("one",), ["a", "b", "c"])
        b = mm_run.schedule_blocks(["M1"], 1, 7, ("one",), ["a", "b", "c"])
        self.assertEqual(a, b)
        with self.assertRaises(ValueError):
            mm_run.schedule_blocks(["M1"], 0, 7, ("one",), ["a"])
        with self.assertRaises(ValueError):
            mm_run.schedule_blocks(["M1"], 1, 7, ("one",), [])


class DryFixtureTests(unittest.TestCase):
    def test_dry_goals_pass_validator(self):
        self.assertEqual(goal_problems(mm_run.DRY_GOALS), [])
        for goal in mm_run.DRY_GOALS.values():
            self.assertTrue(goal.probes.strip())

    def test_fixture_base_and_scripted_profiles(self):
        with tempfile.TemporaryDirectory(dir=tempfile.gettempdir()) as tmp:
            root = Path(tmp)
            for key, goal in mm_run.DRY_GOALS.items():
                repo, commit = mm_run.fixture(root, key)
                self.assertEqual(len(commit), 40)
                gate = subprocess.run(
                    ["sh", "-c", goal.checks["gate"]],
                    cwd=repo,
                    capture_output=True,
                    text=True,
                )
                self.assertEqual(gate.returncode, 0, msg=f"{key} base gate failed: {gate.stderr}")

            # M1: luna@medium stumbles first, then passes gate+example but fails hidden and splits probes.
            m1_repo, _ = mm_run.fixture(root, "M1")
            stumble = scripted_matrix.dry_files_for_attempt(
                "M1", "gpt-6-luna", "medium", first=True, files=list(mm_run.DRY_GOALS["M1"].files)
            )
            for rel, txt in stumble.items():
                (m1_repo / rel).write_text(txt)
            self.assertNotEqual(
                subprocess.run(["sh", "-c", mm_run.DRY_GOALS["M1"].checks["gate"]], cwd=m1_repo, capture_output=True).returncode,
                0,
            )

            buggy = scripted_matrix.dry_files_for_attempt(
                "M1", "gpt-6-luna", "medium", first=False, files=list(mm_run.DRY_GOALS["M1"].files)
            )
            for rel, txt in buggy.items():
                (m1_repo / rel).write_text(txt)
            self.assertEqual(
                subprocess.run(["sh", "-c", mm_run.DRY_GOALS["M1"].checks["gate"]], cwd=m1_repo, capture_output=True).returncode,
                0,
            )
            self.assertEqual(
                subprocess.run(["sh", "-c", mm_run.DRY_GOALS["M1"].checks["example"]], cwd=m1_repo, capture_output=True).returncode,
                0,
            )
            self.assertNotEqual(
                subprocess.run(["sh", "-c", mm_run.DRY_GOALS["M1"].checks["hidden"]], cwd=m1_repo, capture_output=True).returncode,
                0,
            )
            buggy_probes = subprocess.run(
                ["sh", "-c", mm_run.DRY_GOALS["M1"].probes],
                cwd=m1_repo,
                capture_output=True,
                text=True,
                check=True,
            ).stdout

            good = scripted_matrix.dry_files_for_attempt(
                "M1", "gpt-6-luna", "high", first=True, files=list(mm_run.DRY_GOALS["M1"].files)
            )
            for rel, txt in good.items():
                (m1_repo / rel).write_text(txt)
            for kind in ("gate", "example", "hidden"):
                self.assertEqual(
                    subprocess.run(["sh", "-c", mm_run.DRY_GOALS["M1"].checks[kind]], cwd=m1_repo, capture_output=True).returncode,
                    0,
                    msg=f"M1 good failed {kind}",
                )
            good_probes = subprocess.run(
                ["sh", "-c", mm_run.DRY_GOALS["M1"].probes],
                cwd=m1_repo,
                capture_output=True,
                text=True,
                check=True,
            ).stdout
            self.assertNotEqual(buggy_probes, good_probes)
            self.assertIn("#\t6", good_probes)

            # M2: luna@high passes gate, example, and hidden cleanly.
            m2_repo, _ = mm_run.fixture(root, "M2")
            m2_good = scripted_matrix.dry_files_for_attempt(
                "M2", "gpt-6.2-sol", "high", first=True, files=list(mm_run.DRY_GOALS["M2"].files)
            )
            for rel, txt in m2_good.items():
                (m2_repo / rel).write_text(txt)
            for kind in ("gate", "example", "hidden"):
                self.assertEqual(
                    subprocess.run(["sh", "-c", mm_run.DRY_GOALS["M2"].checks[kind]], cwd=m2_repo, capture_output=True).returncode,
                    0,
                    msg=f"M2 good failed {kind}",
                )

    def test_synthetic_turn_ordering(self):
        units_by_effort = []
        out_by_effort = []
        for effort in ("low", "medium", "high", "xhigh", "max"):
            measured = measure_events(scripted_matrix.synthetic_turn("gpt-6-luna", effort))
            self.assertTrue(measured["known"])
            units_by_effort.append(measured["units"])
            out_by_effort.append(measured["output"])
        self.assertEqual(units_by_effort, sorted(units_by_effort))
        self.assertEqual(len(set(units_by_effort)), 5)
        self.assertEqual(out_by_effort, sorted(out_by_effort))


class PlanAndCliTests(unittest.TestCase):
    def test_plan_immutability(self):
        with tempfile.TemporaryDirectory(dir=tempfile.gettempdir()) as tmp:
            folder = Path(tmp) / "run"
            folder.mkdir()
            plan = {"suite": "autonomy", "seed": 123, "hashes": {"swarm": "abc"}}
            mm_run.check_frozen_plan(folder, plan)
            mm_run.check_frozen_plan(folder, dict(plan))
            with self.assertRaises(ValueError) as ctx:
                mm_run.check_frozen_plan(folder, {**plan, "seed": 456})
            self.assertIn("plan.json", str(ctx.exception))

    def test_private_folder_enforcement(self):
        with self.assertRaises(ValueError):
            mm_run.ensure_private_folder(HERE / "bad-local")
        with self.assertRaises(ValueError):
            mm_run.ensure_private_folder(Path("/private/tmp"))
        good = mm_run.ensure_private_folder(Path(tempfile.gettempdir()) / "mm-test-folder")
        self.assertTrue(good.name == "mm-test-folder")

    def test_cli_parsing_and_helpers(self):
        parser = mm_run.build_parser()
        pf = parser.parse_args(["preflight", "--preset", "smoke", "--probe-models", "--json"])
        self.assertEqual(pf.command, "preflight")
        self.assertEqual(pf.preset, "smoke")
        self.assertTrue(pf.probe_models)
        self.assertTrue(pf.json)

        au = parser.parse_args(
            [
                "autonomy",
                "/private/tmp/mm-au",
                "--models",
                "codex:gpt-6-luna@medium,codex:gpt-6-luna@high",
                "auto:default",
                "--arms",
                "solo,one",
                "--dry-run",
                "--reps",
                "2",
            ]
        )
        self.assertEqual(au.command, "autonomy")
        self.assertEqual(
            mm_run.parse_models_arg(au.models),
            ["codex:gpt-6-luna@medium", "codex:gpt-6-luna@high", "auto:default"],
        )
        self.assertEqual(mm_run.parse_arms_arg(au.arms), ("solo", "one"))
        self.assertTrue(au.dry_run)
        self.assertEqual(au.reps, 2)

        sc = parser.parse_args(["scale", "/private/tmp/mm-sc", "--gate-sleep", "5", "--skip-mutation"])
        self.assertEqual(sc.command, "scale")
        self.assertEqual(sc.gate_sleep, 5)
        self.assertTrue(sc.skip_mutation)

        al = parser.parse_args(["all", "/private/tmp/mm-all", "--preset", "full", "--dry-run"])
        self.assertEqual(al.command, "all")
        self.assertEqual(al.preset, "full")

        rp = parser.parse_args(["report", "/private/tmp/mm-rp"])
        self.assertEqual(rp.command, "report")

        with self.assertRaises(ValueError):
            mm_run.parse_arms_arg("solo,bogus")
        with self.assertRaises(ValueError):
            mm_run.choose_goals(mm_run.DRY_GOALS, "M1,NOPE")
        with self.assertRaises(ValueError):
            mm_run.choose_goals(mm_run.DRY_GOALS, "M1,M1")

    def test_report_subcommand_writes_summary_and_markdown(self):
        with tempfile.TemporaryDirectory(dir=tempfile.gettempdir()) as tmp:
            folder = Path(tmp) / "saved"
            folder.mkdir()
            rows = [
                {
                    "suite": "autonomy",
                    "cell_id": "codex-gpt-6-luna-high",
                    "family": "gpt-6-luna",
                    "effort": "high",
                    "spec": "codex:gpt-6-luna@high",
                    "is_auto": False,
                    "pair": "M1",
                    "rep": 1,
                    "arm": "one",
                    "correct": True,
                    "claimed": True,
                    "rescued": False,
                    "seconds": 3.5,
                    "limit_s": 360,
                    "units": 25400,
                    "limit_units": 2500000,
                    "calls": 1,
                    "usage": [],
                    "mutation": {"ran": True, "kill_rate_pct": 100, "passed": True, "survived": 0},
                }
            ]
            (folder / "rows.json").write_text(json.dumps(rows))
            (folder / "plan.json").write_text(
                json.dumps({"suite": "autonomy", "cells": [{"cell_id": "codex-gpt-6-luna-high"}]})
            )

            if HAS_SIBLINGS:
                rc = mm_run.main(["report", str(folder)])
            else:
                fake_vv = types.ModuleType("vv")
                fake_vv.audit_row = lambda r, *, suite: {**r, "passed": bool(r.get("correct")), "false_claim": False}
                fake_report = types.ModuleType("report")
                fake_report.render_report = lambda rows, *, cells, suite, disagreement=None, plan=None: (
                    f"# Report ({suite})\ncells={','.join(cells)}",
                    {"suite": suite, "cells": cells, "count": len(rows)},
                )
                with mock.patch.dict(sys.modules, {"vv": fake_vv, "report": fake_report}):
                    rc = mm_run.main(["report", str(folder)])

            self.assertEqual(rc, 0)
            self.assertTrue((folder / "report.md").is_file())
            self.assertTrue((folder / "summary.json").is_file())
            summary = json.loads((folder / "summary.json").read_text())
            self.assertEqual(summary["suite"], "autonomy")


if __name__ == "__main__":
    unittest.main()
