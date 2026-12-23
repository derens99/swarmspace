import json
from pathlib import Path
import unittest

from compare import estimate
from report import complete, validate


class MatchedTrials(unittest.TestCase):
    def setUp(self):
        archive = Path(__file__).resolve().parents[1] / "results/2026-12-14/head-to-head"
        self.runs = json.loads((archive / "runs.json").read_text())

    def test_archive_and_required_pairing(self):
        validate(self.runs)
        with self.assertRaisesRegex(ValueError, "18 trials"):
            validate(self.runs[:-1])
        self.runs[0]["prompts"]["01"] = "edited"
        with self.assertRaisesRegex(ValueError, "prompts"):
            validate(self.runs)

    def test_omitted_retry_cannot_improve_time_or_cost(self):
        run = next(r for r in self.runs if len(r["phases"]) == 2)
        run["phases"].pop()
        with self.assertRaisesRegex(ValueError, "retry missing"):
            validate(self.runs)

    def test_individual_cases_cannot_override_a_failed_combined_check(self):
        phase = next(r["phases"][-1] for r in self.runs if r["size"] == 5 and complete(r["phases"][-1]))
        phase["held_out"]["joint"] = False
        self.assertFalse(complete(phase))
        del phase["held_out"]["joint"]
        with self.assertRaisesRegex(ValueError, "invalid scores"):
            validate(self.runs)

    def test_cached_input_is_a_subset_of_input(self):
        row = dict(input_tokens=2_000_000, cached_input_tokens=1_000_000, output_tokens=1_000_000)
        self.assertEqual(estimate([row]), 0.61)
        with self.assertRaisesRegex(ValueError, "cached"):
            estimate([dict(row, input_tokens=1)])


if __name__ == "__main__":
    unittest.main()
