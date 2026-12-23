"""Check how the disagreement tool compares candidates, without running any."""
import unittest

from experiments.disagree import CRASH, NO_BUILD, compare, render, summarize
from goals import LIVE


def out(*values):
    return {index: (f"probe {index}", value) for index, value in enumerate(values)}


class DisagreeTest(unittest.TestCase):
    def test_every_live_goal_has_probes(self):
        for key, goal in LIVE.items():
            self.assertIn("probe", goal.probes, key)
            self.assertNotIn("assert", goal.probes.split("fn main()")[-1] if goal.source == "swarmspace" else "", key)
            self.assertNotIn("\t\\(", goal.probes, key)  # Swift rejects a raw tab in a string literal

    def test_identical_candidates_never_split(self):
        splits, odd = compare({"a": out("1", "2"), "b": out("1", "2"), "c": out("1", "2")})
        self.assertEqual((splits, odd), ([], {"a": 0, "b": 0, "c": 0}))

    def test_the_minority_is_counted_as_odd(self):
        splits, odd = compare({"a": out("1", "x"), "b": out("1", "x"), "c": out("1", "y")})
        self.assertEqual(odd, {"a": 0, "b": 0, "c": 1})
        self.assertEqual([(index, label) for index, label, _ in splits], [(1, "probe 1")])
        self.assertEqual(splits[0][2], {"x": ["a", "b"], "y": ["c"]})

    def test_no_majority_counts_against_everyone(self):
        _, odd = compare({"a": out("x"), "b": out("y")})
        self.assertEqual(odd, {"a": 1, "b": 1})
        _, odd = compare({"a": out("x"), "b": out("y"), "c": out("z")})
        self.assertEqual(odd, {"a": 1, "b": 1, "c": 1})

    def test_crashes_missing_probes_and_failed_builds_are_answers(self):
        splits, odd = compare({"a": out("1", "2"), "b": out("1", "2"), "c": {0: ("probe 0", "1")}, "d": None})
        self.assertEqual(odd, {"a": 0, "b": 0, "c": 1, "d": 2})
        self.assertEqual(splits[0][2], {"1": ["a", "b", "c"], NO_BUILD: ["d"]})
        self.assertEqual(splits[1][2], {"2": ["a", "b"], CRASH: ["c"], NO_BUILD: ["d"]})

    def test_report_counts_candidates_and_goals(self):
        results = {
            "G1": summarize({"a": out("1", "x"), "b": out("1", "x"), "c": out("1", "y")},
                            {"a": True, "b": True, "c": False}),
            "G2": summarize({"a": out("1"), "b": out("1")}, {"a": True, "b": False}),
            "G3": summarize({"a": out("1"), "b": out("2"), "c": None}, {"a": True, "b": True, "c": True}),
        }
        text = render(results)
        self.assertIn("| Disagrees on at least one probe | 1 | 3 |", text)
        self.assertIn("| Agrees on every probe | 1 | 3 |", text)
        self.assertIn("Goals with a failing candidate: 2. Of those, goals where some probe split: 1.", text)
        self.assertIn("Goals where every candidate passes but a probe still split: 1 (G3).", text)
        self.assertIn("1 of 2 probes split.", text)
        self.assertIn("The probes do not build in: c.", text)


if __name__ == "__main__":
    unittest.main()
