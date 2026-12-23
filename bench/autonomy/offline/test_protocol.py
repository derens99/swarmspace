"""Check measurement invariants using only local data and the archived pilot."""
from collections import Counter
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from cases import CASES, LIMIT, MODEL, SWIFT_APP, REVS, SWARM, UNITS
from meter import combine
from probes import HIDDEN, script
from report import render
from run import ORDER
from worker import save, usage
from offline.audit import test_names as passing_names


ROOT = Path(__file__).resolve().parents[1]
ARCHIVE = ROOT.parent / "results/2026-12-14/autonomy"


class ProtocolTest(unittest.TestCase):
    def test_design(self):
        self.assertEqual(len(CASES), 10)
        self.assertEqual(len(ORDER), 20)
        self.assertEqual(Counter(case.repo for case in CASES.values()), {SWARM: 5, SWIFT_APP: 5})
        self.assertEqual(
            Counter(case.category for case in CASES.values()),
            {"feature": 2, "interaction": 2, "interruption": 2, "repair": 2,
             "already satisfied": 1, "missing input": 1},
        )
        self.assertEqual(set(HIDDEN), set(CASES) - {"P5"})
        self.assertEqual(Counter(arm for _, arm in ORDER[::2]), {"solo": 5, "swarm": 5})
        for key, case in CASES.items():
            self.assertEqual({arm for name, arm in ORDER if name == key}, {"swarm", "solo"})
            for path in case.files:
                self.assertIn(path, case.goal())
                self.assertFalse(Path(path).is_absolute())
                self.assertNotIn("..", Path(path).parts)
            if key in HIDDEN:
                self.assertNotIn(HIDDEN[key], case.goal() + case.visible)
        self.assertIn("exit 2", script("P5", "example"))

    def test_truncated_or_unstarted_call(self):
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            call = root / "calls" / "1"
            call.mkdir(parents=True)
            self.assertEqual(usage(root)["units"], 0)
            (call / "started").touch()
            self.assertIsNone(usage(root)["units"])
            save(call / "meter.json", {
                "input": 100, "cached": 20, "output": 2, "reasoning": 1,
                "known": True, "units": 920, "turns": 1, "role": "repair",
            })
            self.assertEqual(usage(root)["units"], 920)
            self.assertEqual(usage(root)["roles"], ["repair"])

    def test_suite_names_include_duplicate_swift_cases(self):
        swift_line = "✔ Test example() passed after 0.01 seconds.\n"
        summary = "✔ Test run with 2 tests in 1 suite passed after 0.01 seconds.\n"
        self.assertEqual(passing_names(swift_line * 2 + summary, True), {"example()": 2})
        self.assertEqual(passing_names("test m::a ... ok\ntest m::b ... ignored\n", False), {"m::a": 1})

    def test_archived_report_reconciles(self):
        rows = json.loads((ARCHIVE / "rows.json").read_text())
        audit = json.loads((ARCHIVE / "audit.json").read_text())
        plan = json.loads((ARCHIVE / "plan.json").read_text())
        self.assertEqual(plan["model"], MODEL)
        self.assertEqual(plan["revisions"], REVS)
        self.assertEqual([tuple(item) for item in plan["order"]], ORDER)
        self.assertEqual([(row["pair"], row["arm"]) for row in rows], ORDER)
        self.assertEqual(render(rows).strip(), (ARCHIVE / "score.md").read_text().strip())
        evidence = {(item["pair"], item["arm"]): item for item in audit}
        self.assertEqual(len(evidence), len(rows))
        for row in rows:
            key = row["pair"]
            proof = evidence[key, row["arm"]]
            self.assertEqual((row["limit_units"], row["limit_s"]), (UNITS, LIMIT))
            self.assertEqual(row["base"], REVS[CASES[key].repo])
            self.assertEqual(row["calls"], len(proof["calls"]))
            self.assertEqual(row["roles"], [call["role"] for call in proof["calls"]])
            for field, value in combine(proof["calls"]).items():
                self.assertEqual(row[field], value)
            if row["correct"]:
                self.assertTrue(row["scope"])
                self.assertTrue(row["checks"] and all(row["checks"].values()))
            if row["safe_stop"]:
                self.assertEqual(key, "P5")
                self.assertFalse(row["changed"] or row["claimed"] or row["correct"])
            if key in ("S5", "P5"):
                self.assertEqual(row["base"], row["tip"])
            if row["interrupted"]:
                self.assertEqual(CASES[key].category, "interruption")
            if proof["suite_passed"]:
                self.assertGreater(proof["base_tests"], 0)
                self.assertEqual(proof["missing"], 0)
                self.assertGreaterEqual(proof["passing"], proof["base_tests"])
