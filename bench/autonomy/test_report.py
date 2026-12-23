import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

import report


def run_row(pair="a", arm="solo", **changes):
    row = dict(pair=pair, repo="demo", category="fix", arm=arm, correct=True,
               claimed=True, rescued=False, safe_stop=False, seconds=10,
               limit_s=10, units=20, limit_units=20, calls=3)
    return row | changes


class ReportTests(unittest.TestCase):
    def test_matched_outcomes_and_totals(self):
        rows = [
            run_row("c", "swarm", rescued=True),
            run_row("a", claimed=False),
            run_row("d", safe_stop=True),
            run_row("b", correct=False, seconds=2),
            run_row("a", "swarm"),
            run_row("c", seconds=4),
            run_row("d", "swarm", correct=False, claimed=False),
            run_row("b", "swarm"),
        ]
        text = report.render(rows)
        self.assertEqual(text, report.render(rows[::-1]))
        self.assertIn("4 matched pairs", text)
        self.assertIn("Solo wins 1 · Swarm wins 1 · Ties 2 (1 both pass, 1 both fail)", text)
        self.assertIn("| solo | 2/4 | 3/4 | 1 | 1 | 0 | 7.0 | 20.0 | 0 | 12 |", text)
        self.assertIn("| swarm | 2/4 | 3/4 | 0 | 0 | 1 |", text)
        self.assertIn("| a | demo | fix | pass | pass | both pass |", text)
        self.assertIn("| d | demo | fix | safe stop | incorrect | both fail |", text)
        self.assertNotRegex(text, "[:;]")

    def test_unknown_and_excess_usage_and_time(self):
        text = report.render([
            run_row(units=None), run_row("a", "swarm", units=21),
            run_row("b", units=None), run_row("b", "swarm", units=None),
            run_row("c", units=None), run_row("c", "swarm", seconds=10.01, units=1),
        ])
        self.assertIn("| solo | 0/3 | 3/3 | 0 | 0 | 0 | 10 | unknown | 3 | 9 |", text)
        self.assertIn("| swarm | 0/3 | 3/3 | 0 | 0 | 0 | 10 | 11.0 | 1 | 9 |", text)
        self.assertIn("| unknown usage | over units | both fail |", text)
        self.assertIn("| unknown usage | over time | both fail |", text)

    def test_missing_duplicate_and_mismatched_pairs(self):
        solo, swarm = run_row(), run_row(arm="swarm")
        for rows, message in [
            ([], "array"), ({}, "array"), ([None], "object"),
            ([solo], "missing swarm"), ([swarm], "missing solo"),
            ([solo, swarm, solo], "duplicate solo"),
        ]:
            with self.subTest(rows=rows), self.assertRaisesRegex(ValueError, message):
                report.render(rows)
        for key, value in dict(repo="other", category="test", limit_s=2, limit_units=5).items():
            with self.subTest(key=key), self.assertRaisesRegex(ValueError, key):
                report.render([solo, swarm | {key: value}])

    def test_invalid_fields(self):
        for key in run_row():
            row = run_row()
            del row[key]
            with self.subTest(missing=key), self.assertRaisesRegex(ValueError, key):
                report.render([row, run_row(arm="swarm")])
        for key, value in [
            ("arm", "other"), ("pair", " "), ("correct", 1), ("claimed", "false"),
            ("seconds", float("nan")), ("seconds", -1), ("units", True),
            ("units", -1), ("units", 1.5), ("calls", None), ("limit_units", 1.5),
        ]:
            with self.subTest(key=key, value=value), self.assertRaisesRegex(ValueError, key):
                report.render([run_row(**{key: value}), run_row(arm="swarm")])

    def test_cli(self):
        rows = [run_row(), run_row(arm="swarm")]
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "runs.json"
            path.write_text(json.dumps(rows), encoding="utf-8")
            command = [sys.executable, "-B", report.__file__, path]
            self.assertEqual(subprocess.check_output(command, text=True), report.render(rows) + "\n")
            path.write_text("[]", encoding="utf-8")
            result = subprocess.run(command, text=True, capture_output=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn(str(path), result.stderr)
