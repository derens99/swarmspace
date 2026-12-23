"""Verify the archived Luna 6 High comparison independently of the live runner."""
import json
from collections import Counter
from pathlib import Path
import unittest

from cases import CASES, LIMIT, MODEL, REVS, UNITS
from experiments.compare import ORDER
from experiments.parser import literal, matrix, reviewed
from meter import combine

ARCHIVE = Path(__file__).resolve().parents[2] / "results/2026-12-15/scoped-goals"


def read(name):
    return json.loads((ARCHIVE/name).read_text())


class ScopedExperimentTest(unittest.TestCase):
    def test_matched_attempts_and_usage(self):
        plan = read("plan.json")
        rows = read("comparison.json")
        self.assertEqual((plan["model"], plan["effort"]), (MODEL, "high"))
        self.assertEqual(REVS, plan["bases"])
        self.assertEqual([tuple(pair) for pair in plan["order"]], ORDER)
        self.assertEqual([(row["pair"], row["arm"]) for row in rows], ORDER)
        self.assertNotEqual(plan["hashes"]["legacy"], plan["hashes"]["scoped"])
        for row in rows:
            case = CASES[row["pair"]]
            self.assertEqual(row["base"], REVS[case.repo])
            self.assertEqual((row["limit_s"],row["limit_units"]), (LIMIT,UNITS))
            self.assertEqual(row["calls"],len(row["usage"]))
            for key, value in combine(row["usage"]).items():
                self.assertEqual(row[key],value)
            self.assertEqual(row["correct"],row["scope"] and all(row["checks"].values()))
            self.assertEqual(row["completed"],row["correct"] and row["known"]
                             and row["units"] <= UNITS and row["seconds"] <= LIMIT
                             and not (row["rescued"] or row["safe_stop"]))
            if row["arm"] == "scoped":
                self.assertEqual(sorted(sum(row["assignments"],[])),sorted(case.files))
                if len(case.files) == 1:
                    self.assertNotIn("planner",row["roles"])
            if row["replay"]:
                self.assertTrue(row["interrupted"])
                self.assertEqual(row["arm"], "scoped")

    def test_existing_suites_cover_every_candidate(self):
        audit = read("audit.json")
        self.assertCountEqual([(row["pair"],row["arm"]) for row in audit], ORDER)
        attempts = {(r["pair"], r["arm"]): r for r in read("comparison.json")}
        for row in audit:
            self.assertEqual(row["calls"], attempts[row["pair"], row["arm"]]["usage"])
            self.assertTrue(row["suite_passed"])
            self.assertEqual(row["missing"],0)
            self.assertGreaterEqual(row["passing"],row["base_tests"])

    def test_extra_examples_are_data_and_separate_from_the_score(self):
        self.assertEqual(len(reviewed()), 15)
        self.assertEqual(read("missed.json"), {"legacy": [], "scoped": [7]})
        self.assertEqual(reviewed()[6]["items"][0], "  keep spaces  ")
        cases = list(matrix())
        self.assertEqual(Counter(g for _, _, g in cases), {"literal": 96, "quoted": 64})
        self.assertEqual(len({s for s, _, _ in cases}), len(cases))
        self.assertEqual(literal('"\n🦀'), r'"\u{22}\u{a}\u{1f980}"')
        original = next(r for r in read("comparison.json")
                        if r["pair"] == "S2" and r["arm"] == "scoped")
        self.assertTrue(original["claimed"])
        self.assertFalse(original["completed"])
        correction = read("correction.json")
        self.assertEqual(correction["base"], original["tip"])
        self.assertEqual(correction["remaining"], [])
        self.assertFalse(correction["checks"]["hidden"])
        diagnostic = read("diagnostic.json")
        self.assertEqual(diagnostic["base"], original["base"])
        self.assertEqual(diagnostic["binary_sha256"], read("plan.json")["hashes"]["scoped"])
        self.assertEqual(diagnostic["attempts"][0]["exit_code"], read("first-attempt.json")["exit_code"])
        self.assertEqual(diagnostic["attempts"][-1]["exit_code"], 0)
        self.assertEqual(read("groups.json")["failures"]["fresh"], {})
        self.assertFalse(diagnostic["checks"]["hidden"])
        for label, record in [("fresh", diagnostic), ("correction", correction)]:
            audit = read("additional-audit.json")[label]
            self.assertEqual(audit["tip"], record["tip"])
            self.assertTrue(audit["suite_passed"])
        failures = read("regressions.json")
        self.assertEqual(failures["legacy"], [])
        self.assertEqual(failures["scoped"], ["quoted-spaces", "literal-brackets"])
        self.assertEqual(failures["correction"], ["literal-brackets"])
        self.assertEqual(failures["fresh"], ["empty-quotes"])

    def test_automatic_projection_matches_manual_filter(self):
        original, manual, automatic = read("ownership.json")
        self.assertEqual(original["outcomes"],["accepted","conflict"])
        self.assertEqual(automatic["outcomes"],["accepted","accepted"])
        self.assertEqual(automatic,dict(manual,mode="queue"))
        self.assertTrue(all(automatic["checks"].values()))
