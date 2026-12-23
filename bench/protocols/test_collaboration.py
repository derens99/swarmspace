"""Offline regressions for the collaboration benchmark and its report."""
import json
import subprocess
import tempfile
import unittest
from pathlib import Path

from bench.protocols import collaboration as bench


class ScoreTests(unittest.TestCase):
    def test_all_fixture_oracles_accept_combined_results(self):
        fixtures = {
            "independent": ({"tag": "L"}, {"tag": "R"}, {}),
            "discovery": ({"key": "stable_code"}, {"key": "stable_code"}, {}),
            "schema": ({"account_id": 7}, {"field": "account_id", "type": "integer"}, {}),
            "prerequisite": ({"key": "stable_code"}, {"ready": True},
                             {"lookup": {"stable_code": "ready"}}),
            "conflicting-proposals": ({"owner": "left"}, {"owner": "right"},
                                      {"optional": {"owner": "left"}}),
            "unanswered": ({"fallback": "unknown"}, {"support": "unknown"}, {}),
            "interrupted-resume": ({"key": "stable_code"}, {"confirmed": "stable_code"}, {}),
        }
        self.assertEqual(set(fixtures), set(bench.CASES))
        for case, (left, right, extra) in fixtures.items():
            with self.subTest(case=case):
                self.assertTrue(all(bench.score(case, {"left": left, "right": right, **extra}).values()))
                self.assertFalse(all(bench.score(case, {"left": left, **extra}).values()))

    def test_held_out_checks_fail_behind_green_project_gate(self):
        bad = {
            "schema": {"left": {"account_id": 7}, "right": {"field": "id", "type": "string"}},
            "prerequisite": {"left": {"key": "stable_code"}, "right": {"ready": True}},
            "conflicting-proposals": {"left": {"owner": "left"}, "right": {"owner": "right"},
                                      "optional": {"owner": "right"}},
            "unanswered": {"left": {"fallback": "supported"}, "right": {"support": "unknown"}},
        }
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            gate = root / "gate.py"
            gate.write_text(bench.GATE)
            for case, files in bad.items():
                with self.subTest(case=case):
                    for path in root.glob("*.json"):
                        path.unlink()
                    for name, contents in files.items():
                        bench.write_json(root / f"{name}.json", contents)
                    result = subprocess.run([*bench.UV, str(gate)], cwd=root, capture_output=True)
                    self.assertEqual(result.returncode, 0)
                    self.assertFalse(all(bench.score(case, files).values()))

    def test_correctness_reads_combined_git_commit_and_rejects_symlink(self):
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp)
            bench._fixture(repo)
            bench.write_json(repo / "left.json", {"tag": "L"})
            bench.write_json(repo / "right.json", {"tag": "R"})
            self.assertEqual(bench.git(repo, "add", ".").returncode, 0)
            self.assertEqual(bench.git(repo, "commit", "-qm", "joint").returncode, 0)
            tip = bench.git(repo, "rev-parse", "HEAD").stdout.decode().strip()
            (repo / "right.json").unlink()
            (repo / "right.json").symlink_to('{"tag":"R"}')
            self.assertEqual(bench.git(repo, "add", ".").returncode, 0)
            self.assertEqual(bench.git(repo, "commit", "-qm", "replace").returncode, 0)
            replacement = bench.git(repo, "rev-parse", "HEAD").stdout.decode().strip()
            self.assertTrue(all(bench.score("independent", bench.verified_files(repo, repo / "run", tip)).values()))
            self.assertFalse(all(bench.score("independent",
                                            bench.verified_files(repo, repo / "run", replacement)).values()))


class ReportTests(unittest.TestCase):
    def test_unknown_cost_and_reported_zero(self):
        self.assertIsNone(bench.complete_sum([None, 0]))
        self.assertEqual(bench.complete_sum([0, 0]), 0)
        self.assertEqual(bench.usage_event(b'{"total_cost_usd":0,"text":"secret"}'), {"reported_cost_usd": 0})
        self.assertEqual(bench.usage_event(b'{"cost_usd":"0","token":"secret"}'), {})
        self.assertEqual(bench.usage_event(b'{"usage":{"input_tokens":5,"output_tokens":2}}'), {"tokens": 7})

    def test_paired_deltas_missing_costs_and_failure_counts(self):
        def row(case, rep, arm, seconds, cost, correct=True, success=True):
            return {"case": case, "rep": rep, "arm": arm, "correct": correct, "success": success,
                    "queue_success": success,
                    "metrics": {"elapsed_s": seconds, "reported_cost_usd": cost}}

        rows = [
            row("schema", 2, "adaptive", 10, 0),
            row("schema", 1, "off", 8, 0, correct=False, success=False),
            row("discovery", 1, "adaptive", 16, 0),
            row("schema", 3, "adaptive", 99, 1, success=False),
            row("schema", 1, "adaptive", 7, 0.25),
            row("schema", 2, "off", 13, None),
        ]
        result = bench.compare(rows)
        schema = result["schema"]["adaptive"]
        self.assertEqual((schema["n"], schema["paired_n"], schema["failures"]), (3, 2, 1))
        self.assertEqual(schema["delta_vs_off"]["elapsed_s"],
                         {"n": 2, "missing": 0, "mean": -2, "variance": 2})
        self.assertEqual(schema["delta_vs_off"]["reported_cost_usd"],
                         {"n": 1, "missing": 1, "mean": 0.25, "variance": None})
        self.assertEqual(result["schema"]["off"]["incorrect"], 1)
        self.assertEqual(result["discovery"]["adaptive"]["paired_n"], 0)
        with self.assertRaises(ValueError):
            bench.compare(rows + rows[:1])

    def test_stage_exports_no_message_or_reason_text(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            bench.write_json(root / "summary.json", {
                "publication": {"status": "published", "reason": "private publication"},
                "collaboration": {"event_count": 1, "events": [
                    {"kind": "question", "body": "private question", "reason": "private decision"},
                ]},
            })
            stage, _ = bench.read_stage(root, {"exit": 0})
            self.assertEqual(stage["events"]["question"], 1)
            self.assertNotIn("private", json.dumps(stage))
            bench.write_json(root / "summary.json", {
                "collaboration": {"event_count": 65, "events": [{"kind": "question"}]},
            })
            stage, _ = bench.read_stage(root, {"exit": 0})
            self.assertIsNone(stage["events"]["question"])


if __name__ == "__main__":
    unittest.main()
